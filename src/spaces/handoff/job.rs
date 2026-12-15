//! `happyview.handoff-space-did`: move a space to another PDS.
//!
//! Each step is recorded once done, and each is safe to run again: resume
//! reads the target's real state, and the PLC directory's, rather than
//! trusting the recorded step. Before the PLC operation nothing outside this
//! instance points at the target, so a step that fails for good there undoes
//! the freeze. From the PLC operation on, the space has moved: the job only
//! goes forward, retrying, and never rolls back by itself.

use crate::AppState;
use crate::error::AppError;
use crate::jobs::Job;
use crate::jobs::native::NativeOutcome;
use crate::spaces::authority::Hosting;
use crate::spaces::handoff::store::{self, Step};
use crate::spaces::handoff::target::{Session, Target};
use crate::spaces::types::Space;

pub const JOB_TYPE: &str = "happyview.handoff-space-did";

/// The data of the empty repo the authority leaves behind: its published
/// records withdrawn, nothing else in it.
const EMPTY_REPO_DATA: &str = "e5a00aa9991ac8a5ee3109844d84a55583bd20572ad3ffcd42792f3c36b183ad";

/// How the legacy `#atproto_space` and `#atproto_space_host` entries are
/// carried by the hand-off operation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LegacyEntries {
    /// Pointed at the target, as the newer names are.
    Repoint,
    /// Dropped.
    Drop,
}

impl LegacyEntries {
    /// Repointed for a target that still serves the older spaces methods,
    /// whose syncers look the entries up; dropped otherwise.
    pub fn for_target(serves_legacy: bool) -> Self {
        if serves_legacy {
            Self::Repoint
        } else {
            Self::Drop
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Repoint => "repoint",
            Self::Drop => "drop",
        }
    }

    pub fn parse(value: &str) -> Self {
        match value {
            "drop" => Self::Drop,
            _ => Self::Repoint,
        }
    }
}

const RETRY_MS: i64 = 2 * 60 * 1000;

pub fn space_ref(space: &Space) -> String {
    format!("at:space/{}/{}/{}", space.did, space.type_nsid, space.skey)
}

/// Whether an error is worth retrying rather than giving up on: the target
/// or the directory couldn't be reached, or a PLC answer is pending.
fn transient(e: &AppError) -> bool {
    match e {
        AppError::XrpcError { code, .. } => {
            matches!(*code, "TargetUnreachable" | "PlcOperationPending")
        }
        AppError::Internal(_) => true,
        _ => false,
    }
}

fn retry(result: serde_json::Value) -> NativeOutcome {
    NativeOutcome::RetryAt {
        not_before_ms: chrono::Utc::now().timestamp_millis() + RETRY_MS,
        result,
    }
}

pub async fn run(state: &AppState, job: &Job) -> NativeOutcome {
    let Some(id) = job.input.get("handoff_id").and_then(|v| v.as_str()) else {
        return NativeOutcome::Failed("missing handoff_id".into());
    };
    // A space on its creator's own DID moves by its own steps.
    match store::is_user_move(state, id).await {
        Ok(Some(true)) => return super::legacy::run(state, job, id).await,
        Ok(Some(false)) => {}
        Ok(None) => return NativeOutcome::Failed("the hand-off is gone".into()),
        Err(e) => return retry(serde_json::json!({ "error": e.to_string() })),
    }
    match advance(state, id).await {
        Ok(step) => NativeOutcome::Completed(serde_json::json!({ "step": step.as_str() })),
        Err(e) => {
            let message = e.to_string();
            let (step, active) = match store::get(state, id).await {
                Ok(Some(h)) => (Step::parse(&h.step), h.state == store::ACTIVE),
                _ => (Step::Start, true),
            };
            if !active {
                // Cancelled while running; the cancel has already undone it.
                return NativeOutcome::Completed(
                    serde_json::json!({ "step": step.as_str(), "cancelled": true }),
                );
            }
            if transient(&e) || step >= Step::Switched {
                let _ = store::set_error(state, id, &message).await;
                return retry(serde_json::json!({ "step": step.as_str(), "error": message }));
            }
            // Undone only once the directory shows nothing points at the
            // target, and no operation that might is still unsettled.
            match moved_or_pending(state, id).await {
                Ok(false) => {}
                Ok(true) | Err(_) => {
                    let _ = store::set_error(state, id, &message).await;
                    return retry(serde_json::json!({ "step": step.as_str(), "error": message }));
                }
            }
            if let Err(undo) = super::undo_freeze(state, id).await {
                tracing::error!(handoff = id, error = %undo, "failed to undo a hand-off's freeze");
            }
            let _ = store::finish(state, id, store::FAILED, Some(&message)).await;
            NativeOutcome::Failed(message)
        }
    }
}

/// Whether the hand-off's DID already points at its target, or has an
/// operation whose answer was lost.
pub(crate) async fn moved_or_pending(state: &AppState, id: &str) -> Result<bool, AppError> {
    let Some(handoff) = store::get(state, id).await? else {
        return Ok(false);
    };
    if crate::spaces::identity::operation_pending(state, &handoff.did).await? {
        return Ok(true);
    }
    let current = crate::spaces::identity::current_operation(state, &handoff.did).await?;
    Ok(points_at(&current, &handoff.target_pds))
}

impl PartialOrd for Step {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.rank().cmp(&other.rank()))
    }
}

impl Step {
    fn rank(self) -> u8 {
        match self {
            Self::Start => 0,
            Self::Frozen => 1,
            Self::Account => 2,
            Self::Meta => 3,
            Self::Switched => 4,
            Self::Active => 5,
            Self::Done => 6,
        }
    }
}

/// Take the hand-off `id` as far as it goes, returning the step reached.
pub async fn advance(state: &AppState, id: &str) -> Result<Step, AppError> {
    let Some(handoff) = store::get(state, id).await? else {
        return Err(AppError::NotFound("hand-off not found".into()));
    };
    // The whole run holds the space's lock, as a cancel and an undelegate
    // do: neither decides from a state this run is about to change, and
    // this run never carries on past one.
    let _guard = super::control::lock(&handoff.space_id).await;
    let Some(handoff) = store::get(state, id).await? else {
        return Err(AppError::NotFound("hand-off not found".into()));
    };
    if handoff.state != store::ACTIVE {
        return Ok(Step::parse(&handoff.step));
    }
    let space = crate::spaces::db::get_space(&state.db, state.db_backend, &handoff.space_id)
        .await?
        .ok_or_else(|| AppError::NotFound("Space not found".into()))?;
    let target = Target::open(&handoff.target_pds, &state.config.user_agent).await?;
    if target.did != handoff.target_did {
        return Err(AppError::Conflict(format!(
            "the target PDS now names itself {}, not {}",
            target.did, handoff.target_did
        )));
    }
    let (password, email) = store::secrets(state, id).await?;
    let invite_code = store::invite_code(state, id).await?;
    let mut step = Step::parse(&handoff.step);

    if step == Step::Start {
        if crate::spaces::authority::space_hosting(&state.db, state.db_backend, &space).await?
            == Hosting::Hosted
        {
            crate::spaces::publish::withdraw_and_freeze(state, &space.id).await?;
        }
        super::control::record_step(state, &handoff, &space, Step::Frozen).await?;
        step = Step::Frozen;
    }

    if step == Step::Frozen {
        if target.create_session(&space.did, &password).await.is_err() {
            let keyring = state.config.keyring().ok_or_else(|| {
                AppError::ServerMisconfigured("TOKEN_ENCRYPTION_KEY is required".into())
            })?;
            let signing = crate::spaces::authority::signing_key(
                &state.db,
                state.db_backend,
                &keyring,
                &space.did,
            )
            .await?
            .ok_or_else(|| {
                AppError::Conflict("this space isn't on a DID this instance holds".into())
            })?;
            let token = crate::auth::service_auth::sign_service_auth(
                &signing,
                &space.did,
                &target.did,
                "com.atproto.server.createAccount",
            )?;
            target
                .create_account(
                    &token,
                    &space.did,
                    &handoff.handle,
                    &password,
                    email.as_deref().map(|e| e.as_str()),
                    invite_code.as_deref().map(|c| c.as_str()),
                )
                .await?;
        }
        super::control::record_step(state, &handoff, &space, Step::Account).await?;
        step = Step::Account;
    }

    let session = target.create_session(&space.did, &password).await?;

    if step == Step::Account {
        import_meta(state, &target, &session, &space).await?;
        super::control::record_step(state, &handoff, &space, Step::Meta).await?;
        step = Step::Meta;
    }

    if step == Step::Meta {
        switch(state, &target, &session, &space, &handoff).await?;
        step = Step::Switched;
    }

    if step == Step::Switched {
        target.activate(&session).await.or_else(|e| match &e {
            AppError::XrpcError { message, .. } if message.contains("already") => Ok(()),
            _ => Err(e),
        })?;
        super::control::record_step(state, &handoff, &space, Step::Active).await?;
        step = Step::Active;
    }

    if step == Step::Active {
        // A credential the new host won't give yet is an alert and a retry
        // of this step later, never a reason to undo the move.
        if let Err(e) = crate::spaces::handoff::syncer::authorize(
            state,
            &target,
            Some(&session),
            id,
            &space.did,
            &space_ref(&space),
        )
        .await
        {
            alert(
                state,
                &space,
                &format!("syncing from the new host failed: {e}"),
            )
            .await;
            return Err(AppError::Internal(format!("not synced yet: {e}")));
        }
        crate::spaces::handoff::expire_registrations(state, &space).await;
        super::control::record_step(state, &handoff, &space, Step::Done).await?;
        store::finish(state, id, store::COMPLETED, None).await?;
        super::control::audit(
            state,
            super::control::EVENT_COMPLETED,
            None,
            &space,
            serde_json::json!({ "handoff": id }),
        )
        .await;
        step = Step::Done;
    }
    Ok(step)
}

/// The policy the space has on the target: managedspace, naming this
/// instance, publishing its policy as it did here.
pub async fn target_policy(state: &AppState, space: &Space) -> Result<serde_json::Value, AppError> {
    let publish_policy = match crate::spaces::policy::SpacePolicy::of(space) {
        Ok(crate::spaces::policy::SpacePolicy::Member(m)) => m.publish_policy,
        Ok(crate::spaces::policy::SpacePolicy::Managed(m)) => m.publish_policy,
        Err(_) => false,
    };
    crate::spaces::managing_app::ensure_entry(state).await?;
    Ok(serde_json::json!({
        "$type": crate::spaces::policy::MANAGEDSPACE,
        "managingApp": crate::spaces::managing_app::managing_app(state).await?,
        "publishPolicy": publish_policy,
    }))
}

/// Create the space on the target, or check the one it already has.
async fn import_meta(
    state: &AppState,
    target: &Target,
    session: &Session,
    space: &Space,
) -> Result<(), AppError> {
    let space_ref = space_ref(space);
    let policy = target_policy(state, space).await?;
    match target.get_space(session, &space_ref).await? {
        Some(existing) if existing == policy => Ok(()),
        // Never deleted and imported again: a deleted space may not come back.
        Some(_) => target.update_space(session, &space_ref, &policy).await,
        None => {
            let mut writers = Vec::new();
            let mut after: Option<String> = None;
            loop {
                let page = crate::spaces::writers::list(
                    &state.db,
                    state.db_backend,
                    &space.id,
                    after.as_deref(),
                    500,
                )
                .await?;
                let done = page.len() < 500;
                after = page.last().map(|w| w.space_rev.clone());
                writers.extend(page.into_iter().filter(|w| w.repo_did != space.did));
                if done {
                    break;
                }
            }
            let rev = crate::tid::generate_tid();
            writers.push(crate::spaces::writers::Writer {
                repo_did: space.did.clone(),
                rev: rev.clone(),
                hash: hex::decode(EMPTY_REPO_DATA).expect("a constant"),
                space_rev: rev,
            });
            let archive = crate::spaces::space_meta::serialize_space_meta(
                &space_ref,
                &policy,
                &[],
                &writers,
            )?;
            target.import_space_meta(session, archive).await
        }
    }
}

/// The operation that points the DID at the target, built over the DID's
/// operation in effect: keys ranked above HappyView's stay first, then
/// HappyView's, then the target's; its keys and endpoint replace ours.
pub fn handoff_changes(
    current: &serde_json::Value,
    ours: &str,
    target_url: &str,
    recommended: &serde_json::Value,
    legacy: LegacyEntries,
) -> Result<crate::spaces::identity::Changes, AppError> {
    let bad = |why: &str| AppError::XrpcError {
        status: axum::http::StatusCode::BAD_GATEWAY,
        code: "TargetRefused",
        message: format!("the target PDS recommended unusable credentials: {why}"),
    };
    let strings = |v: &serde_json::Value| -> Vec<String> {
        v.as_array()
            .map(|a| {
                a.iter()
                    .filter_map(|x| x.as_str().map(str::to_owned))
                    .collect()
            })
            .unwrap_or_default()
    };
    let did_key = |v: &serde_json::Value| {
        v.as_str()
            .filter(|k| k.starts_with("did:key:z"))
            .map(str::to_owned)
    };

    let current_keys = strings(&current["rotationKeys"]);
    let ours_at = current_keys
        .iter()
        .position(|k| k == ours)
        .ok_or_else(|| AppError::Conflict("HappyView's rotation key is no longer listed".into()))?;
    let mut rotation: Vec<String> = current_keys[..=ours_at].to_vec();
    for key in strings(&recommended["rotationKeys"]) {
        if !key.starts_with("did:key:z") {
            return Err(bad("a rotation key isn't a did:key"));
        }
        if !rotation.contains(&key) {
            rotation.push(key);
        }
    }
    if rotation.len() == ours_at + 1 {
        return Err(bad("no rotation key of its own"));
    }
    if rotation.len() > 5 {
        return Err(bad("more rotation keys than a DID may list"));
    }

    let signing = did_key(&recommended["verificationMethods"]["atproto"])
        .ok_or_else(|| bad("no #atproto did:key"))?;
    let kem = did_key(&recommended["verificationMethods"]["atproto_kem"])
        .ok_or_else(|| bad("no #atproto_kem did:key"))?;
    let endpoint = recommended["services"]["atproto_pds"]["endpoint"]
        .as_str()
        .ok_or_else(|| bad("no #atproto_pds endpoint"))?;
    let normalized = |u: &str| u.trim_end_matches('/').to_ascii_lowercase();
    // A target that runs behind a proxy may name its public address; the
    // operator named the address it is reached at, which is the one that
    // must match.
    let endpoint = if normalized(endpoint) == normalized(target_url) {
        endpoint.trim_end_matches('/').to_string()
    } else {
        return Err(bad(&format!(
            "#atproto_pds is {endpoint}, not {target_url}"
        )));
    };

    let mut methods = current["verificationMethods"]
        .as_object()
        .cloned()
        .unwrap_or_default();
    methods.insert("atproto".into(), signing.clone().into());
    methods.insert("atproto_kem".into(), kem.into());
    let mut services = current["services"].as_object().cloned().unwrap_or_default();
    services.insert(
        "atproto_pds".into(),
        serde_json::json!({ "type": "AtprotoPersonalDataServer", "endpoint": endpoint }),
    );
    match legacy {
        LegacyEntries::Repoint => {
            methods.insert(
                crate::spaces::authority::LEGACY_SIGNING_METHOD.into(),
                signing.into(),
            );
            services.insert(
                crate::spaces::authority::LEGACY_HOST_SERVICE.into(),
                serde_json::json!({ "type": "AtprotoSpaceHost", "endpoint": endpoint }),
            );
        }
        LegacyEntries::Drop => {
            methods.remove(crate::spaces::authority::LEGACY_SIGNING_METHOD);
            services.remove(crate::spaces::authority::LEGACY_HOST_SERVICE);
        }
    }
    Ok(crate::spaces::identity::Changes {
        rotation_keys: Some(rotation),
        verification_methods: Some(methods),
        services: Some(services),
        also_known_as: Some(strings(&recommended["alsoKnownAs"])),
    })
}

/// Whether the DID's operation in effect already points at the target.
pub fn points_at(current: &serde_json::Value, target_url: &str) -> bool {
    current["services"]["atproto_pds"]["endpoint"]
        .as_str()
        .is_some_and(|e| {
            e.trim_end_matches('/')
                .eq_ignore_ascii_case(target_url.trim_end_matches('/'))
        })
}

/// Sign and submit the operation that hands the DID to the target, then mark
/// the space delegated. Resumes by reading the DID's operation in effect: if
/// it already points at the target, only the local switch is left.
async fn switch(
    state: &AppState,
    target: &Target,
    session: &Session,
    space: &Space,
    handoff: &store::Handoff,
) -> Result<(), AppError> {
    // An operation whose answer was lost may still land: nothing is decided
    // until it settles.
    if crate::spaces::identity::operation_pending(state, &space.did).await? {
        return Err(AppError::XrpcError {
            status: axum::http::StatusCode::SERVICE_UNAVAILABLE,
            code: "PlcOperationPending",
            message: "an operation on the space's DID hasn't settled yet".into(),
        });
    }
    let current = crate::spaces::identity::current_operation(state, &space.did).await?;
    if !points_at(&current, &target.url) {
        // Re-checked just before signing: no member repo may be hosted here.
        let hosted = super::control::hosted_member_repos(state, space).await?;
        if hosted > 0 {
            return Err(AppError::Conflict(
                "a member repo is hosted here again; it moves to its member's PDS first".into(),
            ));
        }
        let (ours, _, _) = crate::spaces::identity::genesis_keys(state, &space.did).await?;
        let recommended = target.recommended_credentials(session).await?;
        let legacy = LegacyEntries::parse(&handoff.legacy_entries);
        let changes = handoff_changes(&current, &ours, &target.url, &recommended, legacy)?;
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
        let (result, op_id) =
            crate::spaces::identity::commit_with_id(state, &handoff.started_by, prepared).await;
        if let Some(op_id) = &op_id {
            store::set_plc_op(state, &handoff.id, op_id).await?;
        }
        result?;
    } else if handoff.plc_op_id.is_none()
        && let Some(op_id) = store::latest_published_op(state, &space.did).await?
    {
        // Published by an earlier run whose answer came back after it gave
        // up: record it, so the watcher knows the operation as ours.
        store::set_plc_op(state, &handoff.id, &op_id).await?;
    }
    mark_delegated(state, space, handoff, &target.url).await
}

/// The local switch: the space delegated, its delegation recorded with our
/// managing app and pinned client id, and the hand-off at `switched`, in one
/// transaction.
async fn mark_delegated(
    state: &AppState,
    space: &Space,
    handoff: &store::Handoff,
    host: &str,
) -> Result<(), AppError> {
    let managing_app = crate::spaces::managing_app::managing_app(state).await?;
    let client_id = crate::spaces::handoff::syncer::client_id(state);
    let mut tx = crate::db::begin_write(&state.db, state.db_backend)
        .await
        .map_err(|e| AppError::Internal(format!("failed to start a transaction: {e}")))?;
    crate::spaces::hosting::set(
        &mut *tx,
        state.db_backend,
        &space.id,
        Hosting::Delegated,
        &[Hosting::HandingOff, Hosting::Delegated],
    )
    .await?;
    crate::spaces::managing_app::record_delegation_for(
        &mut *tx,
        state.db_backend,
        &space.id,
        host,
        &managing_app,
        Some(&client_id),
    )
    .await?;
    store::set_switched(state, &mut tx, &handoff.id).await?;
    tx.commit()
        .await
        .map_err(|e| AppError::Internal(format!("failed to commit a switch: {e}")))?;
    crate::event_log::log_event(
        &state.db,
        crate::event_log::EventLog {
            event_type: super::EVENT_SWITCHED.into(),
            severity: crate::event_log::Severity::Warn,
            actor_did: Some(handoff.started_by.clone()),
            subject: Some(space.did.clone()),
            detail: serde_json::json!({ "handoff": handoff.id, "host": host }),
        },
        state.db_backend,
    )
    .await;
    Ok(())
}

pub async fn alert(state: &AppState, space: &Space, message: &str) {
    tracing::warn!(space = %space.id, did = %space.did, "{message}");
    crate::event_log::log_event(
        &state.db,
        crate::event_log::EventLog {
            event_type: super::EVENT_ALERT.into(),
            severity: crate::event_log::Severity::Error,
            actor_did: None,
            subject: Some(space.did.clone()),
            detail: serde_json::json!({ "space": space.id, "message": message }),
        },
        state.db_backend,
    )
    .await;
}

#[cfg(test)]
mod tests {
    use super::*;

    fn current() -> serde_json::Value {
        serde_json::json!({
            "rotationKeys": ["did:key:zCreator", "did:key:zOurs"],
            "verificationMethods": {
                "atproto": "did:key:zOldSign",
                "atproto_kem": "did:key:zOldKem",
                "atproto_space": "did:key:zOldSign",
            },
            "services": {
                "atproto_pds": { "type": "AtprotoPersonalDataServer", "endpoint": "https://hv.example" },
                "atproto_space_host": { "type": "AtprotoSpaceHost", "endpoint": "https://hv.example" },
            },
            "alsoKnownAs": [],
        })
    }

    fn recommended() -> serde_json::Value {
        serde_json::json!({
            "rotationKeys": ["did:key:zTarget"],
            "verificationMethods": { "atproto": "did:key:zNewSign", "atproto_kem": "did:key:zNewKem" },
            "services": { "atproto_pds": { "type": "AtprotoPersonalDataServer", "endpoint": "https://pds.example" } },
            "alsoKnownAs": ["at://space123.pds.example"],
        })
    }

    #[test]
    fn happyview_ranks_above_the_target_and_the_creator_above_both() {
        let c = handoff_changes(
            &current(),
            "did:key:zOurs",
            "https://pds.example",
            &recommended(),
            LegacyEntries::Repoint,
        )
        .unwrap();
        assert_eq!(
            c.rotation_keys.unwrap(),
            vec!["did:key:zCreator", "did:key:zOurs", "did:key:zTarget"]
        );
        let methods = c.verification_methods.unwrap();
        assert_eq!(methods["atproto"], "did:key:zNewSign");
        assert_eq!(methods["atproto_kem"], "did:key:zNewKem");
        assert_eq!(methods["atproto_space"], "did:key:zNewSign");
        let services = c.services.unwrap();
        assert_eq!(services["atproto_pds"]["endpoint"], "https://pds.example");
        assert_eq!(
            services["atproto_space_host"]["endpoint"],
            "https://pds.example"
        );
        assert_eq!(c.also_known_as.unwrap(), vec!["at://space123.pds.example"]);
    }

    #[test]
    fn the_legacy_entries_can_be_dropped_instead() {
        let c = handoff_changes(
            &current(),
            "did:key:zOurs",
            "https://pds.example",
            &recommended(),
            LegacyEntries::Drop,
        )
        .unwrap();
        assert!(
            !c.verification_methods
                .unwrap()
                .contains_key("atproto_space")
        );
        assert!(!c.services.unwrap().contains_key("atproto_space_host"));
    }

    #[test]
    fn unusable_recommendations_are_refused() {
        let mut other_host = recommended();
        other_host["services"]["atproto_pds"]["endpoint"] = "https://elsewhere.example".into();
        let mut no_kem = recommended();
        no_kem["verificationMethods"]
            .as_object_mut()
            .unwrap()
            .remove("atproto_kem");
        let mut not_a_key = recommended();
        not_a_key["rotationKeys"] = serde_json::json!(["https://x"]);
        let mut too_many = recommended();
        too_many["rotationKeys"] =
            serde_json::json!(["did:key:z1", "did:key:z2", "did:key:z3", "did:key:z4"]);
        for (why, rec) in [
            ("host", other_host),
            ("kem", no_kem),
            ("key", not_a_key),
            ("count", too_many),
        ] {
            assert!(
                handoff_changes(
                    &current(),
                    "did:key:zOurs",
                    "https://pds.example",
                    &rec,
                    LegacyEntries::Repoint
                )
                .is_err(),
                "{why}"
            );
        }
        // HappyView's key must still be listed.
        assert!(
            handoff_changes(
                &current(),
                "did:key:zGone",
                "https://pds.example",
                &recommended(),
                LegacyEntries::Repoint
            )
            .is_err()
        );
    }
}
