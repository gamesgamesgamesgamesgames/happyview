//! Starting, cancelling and undoing a hand-off.

use std::sync::{Arc, LazyLock};

use dashmap::DashMap;

use crate::AppState;
use crate::error::AppError;
use crate::event_log::{EventLog, Severity};
use crate::spaces::authority::Hosting;
use crate::spaces::handoff::job;
use crate::spaces::handoff::store::{self, Step};
use crate::spaces::handoff::target::Target;
use crate::spaces::types::Space;

/// A hand-off was started.
pub const EVENT_STARTED: &str = "space_handoff.started";
/// A hand-off reached a step.
pub const EVENT_STEP: &str = "space_handoff.step";
/// A hand-off was cancelled before its PLC operation.
pub const EVENT_CANCELLED: &str = "space_handoff.cancelled";
/// A handed-off space was brought back.
pub const EVENT_UNDELEGATED: &str = "space_handoff.undelegated";
/// A hand-off finished.
pub const EVENT_COMPLETED: &str = "space_handoff.completed";

/// One lock per space: the job's switch, a cancel and an undelegate never
/// run at once for the same space.
static LOCKS: LazyLock<DashMap<String, Arc<tokio::sync::Mutex<()>>>> = LazyLock::new(DashMap::new);

pub async fn lock(space_id: &str) -> tokio::sync::OwnedMutexGuard<()> {
    let mutex = LOCKS
        .entry(space_id.to_string())
        .or_insert_with(|| Arc::new(tokio::sync::Mutex::new(())))
        .clone();
    mutex.lock_owned().await
}

pub async fn audit(
    state: &AppState,
    event: &str,
    actor: Option<&str>,
    space: &Space,
    detail: serde_json::Value,
) {
    crate::event_log::log_event(
        &state.db,
        EventLog {
            event_type: event.into(),
            severity: Severity::Warn,
            actor_did: actor.map(str::to_owned),
            subject: Some(space.did.clone()),
            detail,
        },
        state.db_backend,
    )
    .await;
}

/// An operation on the DID whose answer was lost: nothing is decided until
/// the directory's log says how it went.
fn operation_pending() -> AppError {
    AppError::XrpcError {
        status: axum::http::StatusCode::SERVICE_UNAVAILABLE,
        code: "PlcOperationPending",
        message: "an operation on this space's DID hasn't settled yet; try again in a minute"
            .into(),
    }
}

/// What an operator asks for.
#[derive(Debug, Clone, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StartRequest {
    pub target_pds: String,
    pub invite_code: Option<String>,
    pub confirm_did: Option<String>,
    #[serde(default)]
    pub confirm_drop_published_members: bool,
    #[serde(default)]
    pub confirm_new_members_need_spaces_pds: bool,
}

/// A start that passed every check, ready once the reauth token is spent.
#[derive(Debug)]
pub struct Checked {
    pub target: Target,
    pub handle: String,
    pub email: String,
    /// What the operation does with the legacy entries, as the target's
    /// methods decide.
    pub legacy_entries: job::LegacyEntries,
}

/// Count the member repos this instance still hosts in `space`, which must
/// move to their members' PDSes before the space can.
pub async fn hosted_member_repos(state: &AppState, space: &Space) -> Result<i64, AppError> {
    let (count,): (i64,) = crate::db::query_as(&crate::db::adapt_sql(
        "SELECT COUNT(*) FROM happyview_space_repo_state WHERE space_id = ? AND author_did <> ? AND host_mode IN ('polyfill', 'migrating')",
        state.db_backend,
    ))
    .bind(&space.id)
    .bind(&space.authority_did)
    .fetch_one(&state.db)
    .await
    .map_err(|e| AppError::Internal(format!("failed to count hosted repos: {e}")))?;
    Ok(count)
}

fn account_name(did: &str) -> String {
    let id = did.rsplit(':').next().unwrap_or(did);
    let id: String = id
        .chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .take(12)
        .collect();
    format!("space-{}", id.to_ascii_lowercase())
}

/// `local+tag@domain` from the mailbox `local@domain`.
pub fn plus_address(mailbox: &str, tag: &str) -> Result<String, AppError> {
    let (local, domain) = mailbox
        .split_once('@')
        .filter(|(l, d)| !l.is_empty() && !d.is_empty())
        .ok_or_else(|| {
            AppError::ServerMisconfigured(
                "SPACE_HANDOFF_ACCOUNT_MAILBOX isn't an email address".into(),
            )
        })?;
    let local = local.split('+').next().unwrap_or(local);
    Ok(format!("{local}+{tag}@{domain}"))
}

/// Everything a start can check before the reauth token is spent.
pub async fn check_start(
    state: &AppState,
    space: &Space,
    req: &StartRequest,
) -> Result<Checked, AppError> {
    if req.confirm_did.as_deref() != Some(space.did.as_str()) {
        return Err(AppError::BadRequest(
            "confirmDid must be the space's DID".into(),
        ));
    }
    if space.authority_did != space.did {
        return Err(AppError::BadRequest(
            "only a space on a DID of its own can be handed off".into(),
        ));
    }
    // Fails unless this instance created the DID and still holds its key.
    crate::spaces::identity::genesis_keys(state, &space.did).await?;
    match crate::spaces::authority::space_hosting(&state.db, state.db_backend, space).await? {
        Hosting::Hosted => {}
        Hosting::HandingOff => {
            return Err(AppError::Conflict(
                "this space is already being handed off".into(),
            ));
        }
        Hosting::Delegated => {
            return Err(AppError::Conflict(
                "this space is already hosted elsewhere".into(),
            ));
        }
    }
    if let Some(h) = store::latest(state, &space.id).await?
        && (h.state == store::ACTIVE || h.state == store::CANCELLING)
    {
        return Err(AppError::Conflict(
            "this space is already being handed off".into(),
        ));
    }
    let hosted = hosted_member_repos(state, space).await?;
    if hosted > 0 {
        return Err(AppError::Conflict(format!(
            "this instance still hosts {hosted} member repo(s) in the space; they move to their members' PDSes first"
        )));
    }
    // The space's own repo moves empty: it may hold only the records it
    // publishes, which the freeze withdraws.
    let (own,): (i64,) = crate::db::query_as(&crate::db::adapt_sql(
        "SELECT COUNT(*) FROM happyview_space_records WHERE space_id = ? AND author_did = ? AND collection NOT IN (?, ?)",
        state.db_backend,
    ))
    .bind(&space.id)
    .bind(&space.did)
    .bind(crate::spaces::publish::POLICY_COLLECTION)
    .bind(crate::spaces::publish::MEMBER_COLLECTION)
    .fetch_one(&state.db)
    .await
    .map_err(|e| AppError::Internal(format!("failed to count the space's own records: {e}")))?;
    if own > 0 {
        return Err(AppError::Conflict(format!(
            "the space's own repo holds {own} record(s) besides the ones it publishes, which a hand-off can't carry"
        )));
    }
    if !req.confirm_new_members_need_spaces_pds {
        return Err(AppError::BadRequest(
            "confirmNewMembersNeedSpacesPds is required: once moved, a member can only write from a PDS that supports spaces".into(),
        ));
    }
    let publishes_members = matches!(
        crate::spaces::policy::SpacePolicy::of(space),
        Ok(crate::spaces::policy::SpacePolicy::Member(ref m)) if m.publish_members
    );
    if publishes_members && !req.confirm_drop_published_members {
        return Err(AppError::BadRequest(
            "confirmDropPublishedMembers is required: the space's published member list is withdrawn".into(),
        ));
    }
    // The space stays managed from here, under this instance's identity.
    crate::spaces::managing_app::managing_app(state)
        .await
        .map_err(|_| {
            AppError::ServerMisconfigured(
                "this instance needs a service identity to manage a space it hands off".into(),
            )
        })?;
    let mailbox = state
        .config
        .space_handoff_mailbox
        .as_deref()
        .ok_or_else(|| {
            AppError::ServerMisconfigured(
                "SPACE_HANDOFF_ACCOUNT_MAILBOX must be set to hand off a space".into(),
            )
        })?;
    let name = account_name(&space.did);
    let email = plus_address(mailbox, &name)?;
    let target = Target::open(&req.target_pds, &state.config.user_agent).await?;
    if !target.takes_spaces().await? {
        return Err(AppError::BadRequest(
            "the target PDS can't take a space: it has no com.atproto.space.importSpaceMeta".into(),
        ));
    }
    if target.invite_required && req.invite_code.as_deref().is_none_or(str::is_empty) {
        return Err(AppError::BadRequest(
            "the target PDS needs an invite code".into(),
        ));
    }
    let handle = format!("{name}.{}", target.handle_domain);
    let legacy_entries = job::LegacyEntries::for_target(target.serves_legacy_spaces().await?);
    Ok(Checked {
        target,
        handle,
        email,
        legacy_entries,
    })
}

/// Record the hand-off and queue its job. Answers the hand-off's id.
pub async fn start(
    state: &AppState,
    actor: &str,
    space: &Space,
    req: &StartRequest,
    checked: Checked,
) -> Result<String, AppError> {
    let password = crate::spaces::handoff::target::random_password();
    let id = store::insert(
        state,
        &store::NewHandoff {
            space_id: &space.id,
            did: &space.did,
            target_pds: &checked.target.url,
            target_did: &checked.target.did,
            handle: &checked.handle,
            password: &password,
            email: Some(&checked.email),
            invite_code: req.invite_code.as_deref(),
            legacy_entries: checked.legacy_entries.as_str(),
            started_by: actor,
        },
    )
    .await?;
    let input = serde_json::json!({ "handoff_id": id });
    crate::jobs::db::create_job(state, job::JOB_TYPE, &input, actor, false, None, None).await?;
    audit(
        state,
        EVENT_STARTED,
        Some(actor),
        space,
        serde_json::json!({
            "handoff": id,
            "target": checked.target.url,
            "targetDid": checked.target.did,
            "legacyEntries": checked.legacy_entries.as_str(),
        }),
    )
    .await;
    Ok(id)
}

/// How long a request waits for a space's lock, held by a running step,
/// before answering try-again.
pub const LOCK_WAIT: std::time::Duration = std::time::Duration::from_secs(5);

/// The space's lock, if it comes free within [`LOCK_WAIT`]; otherwise a
/// try-again, so a request never spends its reauth token waiting on a step.
pub async fn try_lock(space_id: &str) -> Result<tokio::sync::OwnedMutexGuard<()>, AppError> {
    tokio::time::timeout(LOCK_WAIT, lock(space_id))
        .await
        .map_err(|_| AppError::Unavailable {
            code: "HandoffBusy",
            message: "a step of this space's hand-off is running; try again in a moment".into(),
            retry_after: 5,
        })
}

/// Cancel the active hand-off of `space`, taking the space's lock.
pub async fn cancel(
    state: &AppState,
    actor: &str,
    space: &Space,
    handoff_id: &str,
) -> Result<(), AppError> {
    let guard = lock(&space.id).await;
    cancel_locked(state, actor, space, handoff_id, guard).await
}

/// What a cancel of `handoff` would do, checked before anything is spent.
pub async fn check_cancel(
    state: &AppState,
    space: &Space,
    handoff_id: &str,
) -> Result<store::Handoff, AppError> {
    let Some(handoff) = store::get(state, handoff_id).await? else {
        return Err(AppError::NotFound("hand-off not found".into()));
    };
    if handoff.space_id != space.id {
        return Err(AppError::NotFound("hand-off not found".into()));
    }
    if handoff.state != store::ACTIVE && handoff.state != store::CANCELLING {
        return Err(AppError::Conflict("this hand-off has already ended".into()));
    }
    Ok(handoff)
}

/// Cancel, holding the space's lock. Decided from the DID's operation in
/// effect, never from the job's recorded step: whether the DID points at
/// the target or still here, the space is brought back here, signing only
/// when the DID has moved. The hand-off is marked cancelling first, so the
/// job stops, and a cancel that fails part way is retried from that mark,
/// with nothing switched or activated again.
pub async fn cancel_locked(
    state: &AppState,
    actor: &str,
    space: &Space,
    handoff_id: &str,
    _guard: tokio::sync::OwnedMutexGuard<()>,
) -> Result<(), AppError> {
    let handoff = check_cancel(state, space, handoff_id).await?;
    if crate::spaces::identity::operation_pending(state, &space.did).await? {
        return Err(operation_pending());
    }
    let current = crate::spaces::identity::current_operation(state, &space.did).await?;
    let switched = job::points_at(&current, &handoff.target_pds);
    if !switched && !job::points_at(&current, &state.config.public_url) {
        // The DID points somewhere else now: not the move this hand-off
        // made, so not one a cancel undoes.
        return Err(AppError::Conflict(
            "the space's DID points neither here nor at the hand-off's target; undelegate it instead"
                .into(),
        ));
    }
    store::mark_cancelling(state, &handoff.id).await?;
    // The DID already pointing here signs nothing: this unfreezes.
    undelegate_locked(state, actor, space, Some(&handoff)).await?;
    store::finish(
        state,
        &handoff.id,
        store::CANCELLED,
        switched.then_some("cancelled after the switch"),
    )
    .await?;
    audit(
        state,
        EVENT_CANCELLED,
        Some(actor),
        space,
        serde_json::json!({ "handoff": handoff.id, "afterSwitch": switched }),
    )
    .await;
    Ok(())
}

/// The operation that brings the DID back: rotation keys down to and
/// including HappyView's, HappyView's own keys and endpoint, both names of
/// each, and no handle.
pub fn undelegate_changes(
    current: &serde_json::Value,
    ours: &str,
    signing: &str,
    kem: &str,
    public_url: &str,
) -> Result<crate::spaces::identity::Changes, AppError> {
    let keys: Vec<String> = current["rotationKeys"]
        .as_array()
        .map(|a| {
            a.iter()
                .filter_map(|k| k.as_str().map(str::to_owned))
                .collect()
        })
        .unwrap_or_default();
    let at = keys
        .iter()
        .position(|k| k == ours)
        .ok_or_else(|| AppError::Conflict("HappyView's rotation key is no longer listed".into()))?;
    let mut methods = current["verificationMethods"]
        .as_object()
        .cloned()
        .unwrap_or_default();
    methods.insert("atproto".into(), signing.into());
    methods.insert("atproto_kem".into(), kem.into());
    methods.insert(
        crate::spaces::authority::LEGACY_SIGNING_METHOD.into(),
        signing.into(),
    );
    let mut services = current["services"].as_object().cloned().unwrap_or_default();
    services.insert(
        "atproto_pds".into(),
        serde_json::json!({ "type": "AtprotoPersonalDataServer", "endpoint": public_url }),
    );
    services.insert(
        crate::spaces::authority::LEGACY_HOST_SERVICE.into(),
        serde_json::json!({ "type": "AtprotoSpaceHost", "endpoint": public_url }),
    );
    Ok(crate::spaces::identity::Changes {
        rotation_keys: Some(keys[..=at].to_vec()),
        verification_methods: Some(methods),
        services: Some(services),
        also_known_as: Some(vec![]),
    })
}

/// Bring a handed-off space back to this instance.
/// Whether `space` can be undelegated: it isn't hosted here, and isn't in
/// the middle of a hand-off that hasn't switched (that one is cancelled).
/// A space left handing off with no hand-off running can be, which brings
/// it back here whatever stopped it.
pub async fn check_undelegate(state: &AppState, space: &Space) -> Result<(), AppError> {
    match crate::spaces::authority::space_hosting(&state.db, state.db_backend, space).await? {
        Hosting::Hosted => Err(AppError::Conflict("this space is hosted here".into())),
        Hosting::Delegated => Ok(()),
        Hosting::HandingOff => match store::latest(state, &space.id).await? {
            // A cancel that stopped part way (`cancelling`) is finished by
            // another cancel or by this: either brings the space back.
            Some(h) if h.state == store::ACTIVE => Err(AppError::Conflict(
                "this space is being handed off; cancel the hand-off instead".into(),
            )),
            _ => Ok(()),
        },
    }
}

pub async fn undelegate(state: &AppState, actor: &str, space: &Space) -> Result<(), AppError> {
    let guard = lock(&space.id).await;
    undelegate_with(state, actor, space, guard).await
}

/// [`undelegate`], holding the space's lock.
pub async fn undelegate_with(
    state: &AppState,
    actor: &str,
    space: &Space,
    _guard: tokio::sync::OwnedMutexGuard<()>,
) -> Result<(), AppError> {
    check_undelegate(state, space).await?;
    let handoff = store::latest(state, &space.id).await?;
    undelegate_locked(state, actor, space, handoff.as_ref()).await?;
    if let Some(h) = &handoff {
        store::finish(state, &h.id, store::CANCELLED, Some("undelegated")).await?;
    }
    Ok(())
}

async fn undelegate_locked(
    state: &AppState,
    actor: &str,
    space: &Space,
    handoff: Option<&store::Handoff>,
) -> Result<(), AppError> {
    // The watcher must not alert on our own operation.
    store::stop_watching(state, &space.id).await?;
    if crate::spaces::identity::operation_pending(state, &space.did).await? {
        return Err(operation_pending());
    }
    let public_url = state.config.public_url.trim_end_matches('/').to_string();
    let current = crate::spaces::identity::current_operation(state, &space.did).await?;
    if !job::points_at(&current, &public_url) {
        let (ours, signing, kem) = crate::spaces::identity::genesis_keys(state, &space.did).await?;
        let (Some(signing), Some(kem)) = (signing, kem) else {
            return Err(AppError::Conflict(
                "this space's DID was created without keys this instance can restore".into(),
            ));
        };
        let changes = undelegate_changes(&current, &ours, &signing, &kem, &public_url)?;
        crate::spaces::identity::check_limit(state, &space.did).await?;
        let prepared = crate::spaces::identity::prepare(
            state,
            &space.did,
            &crate::spaces::identity::Edit::Replace(changes),
            crate::spaces::identity::Confirmations {
                relinquish: false,
                warnings: true,
            },
        )
        .await?;
        crate::spaces::identity::commit(state, actor, prepared).await?;
    }
    // Best effort: the account on the old host stops serving the space.
    if let Some(h) = handoff
        && let Err(e) = deactivate_on_target(state, h).await
    {
        tracing::warn!(space = %space.id, error = %e, "couldn't deactivate the space's account on its old host");
    }
    let mut tx = crate::db::begin_write(&state.db, state.db_backend)
        .await
        .map_err(|e| AppError::Internal(format!("failed to start a transaction: {e}")))?;
    crate::db::query(&crate::db::adapt_sql(
        "UPDATE happyview_space_authorities SET hosting = 'hosted', updated_at = ? WHERE did = ?",
        state.db_backend,
    ))
    .bind(crate::db::now_rfc3339())
    .bind(&space.did)
    .execute(&mut *tx)
    .await
    .map_err(|e| AppError::Internal(format!("failed to host a space again: {e}")))?;
    crate::db::query(&crate::db::adapt_sql(
        "DELETE FROM happyview_space_delegations WHERE space_id = ?",
        state.db_backend,
    ))
    .bind(&space.id)
    .execute(&mut *tx)
    .await
    .map_err(|e| AppError::Internal(format!("failed to drop a delegation: {e}")))?;
    tx.commit()
        .await
        .map_err(|e| AppError::Internal(format!("failed to host a space again: {e}")))?;
    crate::spaces::publish::sync(state, &space.id, crate::spaces::publish::Scope::All).await?;
    audit(
        state,
        EVENT_UNDELEGATED,
        Some(actor),
        space,
        serde_json::json!({ "handoff": handoff.map(|h| h.id.clone()) }),
    )
    .await;
    Ok(())
}

async fn deactivate_on_target(state: &AppState, handoff: &store::Handoff) -> Result<(), AppError> {
    let target = Target::open(&handoff.target_pds, &state.config.user_agent).await?;
    let (password, _) = store::secrets(state, &handoff.id).await?;
    let session = target.create_session(&handoff.did, &password).await?;
    target.deactivate(&session).await
}

/// Record that `handoff` reached `step`, as a protected audit event.
pub async fn record_step(
    state: &AppState,
    handoff: &store::Handoff,
    space: &Space,
    step: Step,
) -> Result<(), AppError> {
    store::set_step(state, &handoff.id, step).await?;
    audit(
        state,
        EVENT_STEP,
        None,
        space,
        serde_json::json!({ "handoff": handoff.id, "step": step.as_str() }),
    )
    .await;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plus_addressing_keeps_the_mailbox() {
        assert_eq!(
            plus_address("ops@hv.example", "space-abc").unwrap(),
            "ops+space-abc@hv.example"
        );
        assert_eq!(
            plus_address("ops+x@hv.example", "s").unwrap(),
            "ops+s@hv.example"
        );
        assert!(plus_address("nobody", "s").is_err());
    }

    #[test]
    fn an_account_name_is_a_handle_label() {
        assert_eq!(
            account_name("did:plc:ABCdef1234567890"),
            "space-abcdef123456"
        );
    }

    #[test]
    fn undelegating_restores_our_keys_and_endpoint() {
        let current = serde_json::json!({
            "rotationKeys": ["did:key:zCreator", "did:key:zOurs", "did:key:zTarget"],
            "verificationMethods": { "atproto": "did:key:zNewSign", "atproto_kem": "did:key:zNewKem" },
            "services": { "atproto_pds": { "type": "AtprotoPersonalDataServer", "endpoint": "https://pds.example" } },
            "alsoKnownAs": ["at://space-x.pds.example"],
        });
        let c = undelegate_changes(
            &current,
            "did:key:zOurs",
            "did:key:zSign",
            "did:key:zKem",
            "https://hv.example",
        )
        .unwrap();
        assert_eq!(
            c.rotation_keys.unwrap(),
            vec!["did:key:zCreator", "did:key:zOurs"]
        );
        let m = c.verification_methods.unwrap();
        assert_eq!(m["atproto"], "did:key:zSign");
        assert_eq!(m["atproto_kem"], "did:key:zKem");
        assert_eq!(m["atproto_space"], "did:key:zSign");
        let s = c.services.unwrap();
        assert_eq!(s["atproto_pds"]["endpoint"], "https://hv.example");
        assert_eq!(s["atproto_space_host"]["endpoint"], "https://hv.example");
        assert!(c.also_known_as.unwrap().is_empty());
    }
}
