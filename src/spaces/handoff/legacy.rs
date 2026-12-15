//! Moving a space on its creator's own DID onto that creator's PDS (HAP-588
//! phase d, `kind = user_authority`).
//!
//! These spaces predate per-space DIDs: their authority is the creator's
//! DID, and only this instance hosts them. The creator's DID already names
//! their PDS, so the move needs no account and no PLC operation. Once the
//! space is imported there, that PDS is its host (the spec makes an
//! authority's `#atproto_pds` the host of its spaces), and this instance
//! stays its managing app and syncs it, as after a hand-off of a space DID.
//!
//! The creator starts it from an app, with that app's session, which must
//! hold the space scopes importing needs. The steps, under the space's lock:
//!
//! 1. Freeze: what the space publishes is withdrawn, and every write to it
//!    waits, including a creator's write that would be forwarded to the PDS
//!    it is moving to.
//! 2. Import the space (`importSpaceMeta`) with a managedspace policy naming
//!    this instance. Marked before it is sent and once it answered, so a
//!    resume knows a space it finds there is ours. From here the only way is
//!    forward.
//! 3. Import the creator's repo in the space (`importRepo`), only onto no
//!    repo at all: an import replaces whatever is there.
//! 4. The local switch, then sync, as after a space DID's hand-off.
//!
//! A move that can't finish after step 2 deletes the copy it made, and the
//! space is hosted here again.

use base64::Engine;

use crate::AppState;
use crate::error::AppError;
use crate::jobs::Job;
use crate::jobs::native::NativeOutcome;
use crate::spaces::handoff::store::{self, Step};
use crate::spaces::handoff::target::Target;
use crate::spaces::hosting::Hosting;
use crate::spaces::types::Space;

/// Whether creators may move their spaces this way: `off` (the default) or
/// `on`, changed only through the super-admin settings route.
pub const SETTING: &str = "space_handoff.legacy_migrate";

/// The procedure a creator's app calls to start a move.
pub const METHOD: &str = "dev.happyview.space.moveToMyPds";

/// A creator asked for their space to move to their PDS.
pub const EVENT_REQUESTED: &str = "space_handoff.user_move_requested";

/// How long a space may stay frozen before its import is sent.
const FREEZE_LIMIT_MINUTES: i64 = 60;

const RETRY_MS: i64 = 2 * 60 * 1000;

pub async fn enabled(state: &AppState) -> bool {
    crate::admin::settings::get_setting(&state.db, SETTING, state.db_backend)
        .await
        .is_some_and(|v| v.trim() == "on")
}

/// A space on its creator's own DID, not on a did:plc this instance created
/// nor on the instance's DID.
pub async fn on_creator_did(state: &AppState, space: &Space) -> Result<bool, AppError> {
    if space.did != space.creator_did || space.authority_did != space.did {
        return Ok(false);
    }
    if crate::spaces::authority::holds(&state.db, state.db_backend, &space.did).await? {
        return Ok(false);
    }
    Ok(!crate::spaces::auth::is_instance_authority(
        &state.db,
        state.db_backend,
        &state.config.public_url,
        space,
    )
    .await)
}

/// The creator's app session a move runs with, and the PDS it talks to.
pub struct AppSession {
    pub api_client_id: String,
    pub dpop_key_id: String,
    pub did: String,
    pub pds: String,
    /// Tests stand in a session that calls a fake PDS without DPoP.
    #[cfg(test)]
    plain: bool,
}

/// Fake sessions for tests: (api client, DPoP key) to (DID, PDS, grant).
#[cfg(test)]
type FakeSessions = dashmap::DashMap<(String, String), (String, String, String)>;
#[cfg(test)]
pub(crate) static FAKE_SESSIONS: std::sync::LazyLock<FakeSessions> =
    std::sync::LazyLock::new(dashmap::DashMap::new);

fn refused(method: &str, status: reqwest::StatusCode, body: &str) -> AppError {
    crate::spaces::handoff::target::refused(method, status, body)
}

impl AppSession {
    /// The session, and the grant its authorization server reports for it
    /// now. `None` when there is none to use.
    pub async fn load(
        state: &AppState,
        api_client_id: &str,
        dpop_key_id: &str,
        did: &str,
    ) -> Result<Option<(Self, String)>, AppError> {
        #[cfg(test)]
        if let Some(fake) = FAKE_SESSIONS.get(&(api_client_id.to_string(), dpop_key_id.to_string()))
        {
            let (fake_did, pds, granted) = fake.value().clone();
            if fake_did != did {
                return Ok(None);
            }
            if granted == "!unreachable" {
                return Err(AppError::BadGateway(
                    "the authorization server didn't answer".into(),
                ));
            }
            return Ok(Some((
                Self {
                    api_client_id: api_client_id.into(),
                    dpop_key_id: dpop_key_id.into(),
                    did: did.into(),
                    pds,
                    plain: true,
                },
                granted,
            )));
        }
        let Some(keyring) = state.config.keyring() else {
            return Ok(None);
        };
        // A refused grant, or a session no longer stored, is a session that's
        // gone; anything else (the authorization server unreachable, say) is
        // worth trying again.
        let granted = match crate::oauth::pds_write::verified_granted_scope(
            &state.http,
            &state.db,
            state.db_backend,
            &keyring,
            &state.oauth,
            &state.config.plc_url,
            api_client_id,
            did,
            dpop_key_id,
        )
        .await
        {
            Ok(granted) => granted,
            Err(AppError::Auth(_) | AppError::Forbidden(_) | AppError::NotFound(_)) => {
                return Ok(None);
            }
            Err(e) => return Err(e),
        };
        let row: Option<(Option<String>,)> = crate::db::query_as(&crate::db::adapt_sql(
            "SELECT s.pds_url FROM happyview_dpop_sessions s \
             JOIN happyview_api_clients c ON c.id = s.api_client_id AND c.is_active = 1 \
             WHERE s.api_client_id = ? AND s.user_did = ? AND s.dpop_key_id = ? \
             AND s.verified_at IS NOT NULL",
            state.db_backend,
        ))
        .bind(api_client_id)
        .bind(did)
        .bind(dpop_key_id)
        .fetch_optional(&state.db)
        .await
        .map_err(|e| AppError::Internal(format!("failed to read a session: {e}")))?;
        let Some(pds) = row.and_then(|(pds,)| pds) else {
            return Ok(None);
        };
        Ok(Some((
            Self {
                api_client_id: api_client_id.into(),
                dpop_key_id: dpop_key_id.into(),
                did: did.into(),
                pds: pds.trim_end_matches('/').to_string(),
                #[cfg(test)]
                plain: false,
            },
            granted,
        )))
    }

    async fn answer(method: &str, resp: reqwest::Response) -> Result<serde_json::Value, AppError> {
        let status = resp.status();
        let body = resp.text().await.unwrap_or_default();
        // An import the PDS refuses outright won't take on a retry.
        let import = matches!(
            method,
            "com.atproto.space.importSpaceMeta" | "com.atproto.space.importRepo"
        );
        if import
            && status.is_client_error()
            && status != reqwest::StatusCode::TOO_MANY_REQUESTS
            && status != reqwest::StatusCode::UNAUTHORIZED
        {
            let body: String = body.chars().take(200).collect();
            return Err(stop(format!(
                "the creator's PDS refused {method}: {status} {body}"
            )));
        }
        if !status.is_success() {
            return Err(refused(method, status, &body));
        }
        if body.trim().is_empty() {
            return Ok(serde_json::Value::Null);
        }
        serde_json::from_str(&body).map_err(|_| {
            AppError::BadGateway(format!("{method} answered with something that isn't JSON"))
        })
    }

    fn keyring(state: &AppState) -> Result<crate::plugin::encryption::Keyring, AppError> {
        state
            .config
            .keyring()
            .ok_or_else(|| AppError::ServerMisconfigured("TOKEN_ENCRYPTION_KEY is required".into()))
    }

    pub async fn get(
        &self,
        state: &AppState,
        method: &str,
        params: &[(&str, &str)],
    ) -> Result<serde_json::Value, AppError> {
        let query = url::form_urlencoded::Serializer::new(String::new())
            .extend_pairs(params)
            .finish();
        #[cfg(test)]
        if self.plain {
            let resp = state
                .http
                .get(format!("{}/xrpc/{method}?{query}", self.pds))
                .send()
                .await
                .map_err(|e| AppError::BadGateway(e.to_string()))?;
            return Self::answer(method, resp).await;
        }
        let resp = crate::oauth::pds_write::dpop_pds_get(
            &state.http,
            &state.db,
            state.db_backend,
            &Self::keyring(state)?,
            &state.oauth,
            &state.config.plc_url,
            &self.api_client_id,
            &self.did,
            &self.dpop_key_id,
            method,
            &query,
            &[],
        )
        .await?;
        Self::answer(method, resp).await
    }

    pub async fn post(
        &self,
        state: &AppState,
        method: &str,
        body: &serde_json::Value,
    ) -> Result<serde_json::Value, AppError> {
        #[cfg(test)]
        if self.plain {
            let resp = state
                .http
                .post(format!("{}/xrpc/{method}", self.pds))
                .json(body)
                .send()
                .await
                .map_err(|e| AppError::BadGateway(e.to_string()))?;
            return Self::answer(method, resp).await;
        }
        let resp = crate::oauth::pds_write::dpop_pds_post(
            &state.http,
            &state.db,
            state.db_backend,
            &Self::keyring(state)?,
            &state.oauth,
            &state.config.plc_url,
            &self.api_client_id,
            &self.did,
            &self.dpop_key_id,
            method,
            body,
        )
        .await?;
        Self::answer(method, resp).await
    }

    pub async fn post_archive(
        &self,
        state: &AppState,
        method: &str,
        archive: Vec<u8>,
    ) -> Result<(), AppError> {
        #[cfg(test)]
        if self.plain {
            let resp = state
                .http
                .post(format!("{}/xrpc/{method}", self.pds))
                .header("content-type", crate::spaces::star_repo::MEDIA_TYPE)
                .body(archive)
                .send()
                .await
                .map_err(|e| AppError::BadGateway(e.to_string()))?;
            return Self::answer(method, resp).await.map(|_| ());
        }
        let resp = crate::oauth::pds_write::dpop_pds_post_bytes(
            &state.http,
            &state.db,
            state.db_backend,
            &Self::keyring(state)?,
            &state.oauth,
            &state.config.plc_url,
            &self.api_client_id,
            &self.did,
            &self.dpop_key_id,
            method,
            crate::spaces::star_repo::MEDIA_TYPE,
            archive.into(),
        )
        .await?;
        Self::answer(method, resp).await.map(|_| ())
    }

    /// The space's policy on the PDS, or `None` when it has no such space.
    pub async fn get_space(
        &self,
        state: &AppState,
        space_ref: &str,
    ) -> Result<Option<serde_json::Value>, AppError> {
        match self
            .get(state, "com.atproto.space.getSpace", &[("space", space_ref)])
            .await
        {
            Ok(answer) => Ok(Some(answer["policy"].clone())),
            Err(AppError::XrpcError { message, .. })
                if message.contains("SpaceNotFound") || message.contains("SpaceDeleted") =>
            {
                Ok(None)
            }
            Err(e) => Err(e),
        }
    }

    /// The rev and `data` of the creator's repo in the space on the PDS, or
    /// `None` when it has none.
    pub async fn latest(
        &self,
        state: &AppState,
        space_ref: &str,
    ) -> Result<Option<(String, Vec<u8>)>, AppError> {
        match self
            .get(
                state,
                "com.atproto.space.getLatestCommit",
                &[("space", space_ref), ("repo", &self.did)],
            )
            .await
        {
            Ok(answer) => {
                let data = &answer["commit"]["data"];
                let encoded = data["$bytes"]
                    .as_str()
                    .or_else(|| data.as_str())
                    .unwrap_or("");
                let rev = answer["commit"]["rev"]
                    .as_str()
                    .unwrap_or_default()
                    .to_string();
                base64::engine::general_purpose::STANDARD_NO_PAD
                    .decode(encoded.trim_end_matches('='))
                    .map(|data| Some((rev, data)))
                    .map_err(|_| {
                        AppError::BadGateway("getLatestCommit answered without data".into())
                    })
            }
            Err(AppError::XrpcError { message, .. }) if message.contains("RepoNotFound") => {
                Ok(None)
            }
            Err(e) => Err(e),
        }
    }
}

/// Whether `granted` lets the session do what a move needs in `space`: create
/// and update the space, and read and write every collection of the
/// creator's repo there.
pub fn grant_covers(granted: &str, space: &Space) -> bool {
    use happyview_scopes::{ManageOp, ScopePermissions, SpaceAction, SpaceTarget};
    let permissions = ScopePermissions::parse(granted);
    let allows = |target| {
        permissions.allows_space_for_user(
            &space.did,
            &space.type_nsid,
            &space.did,
            &space.skey,
            target,
        )
    };
    allows(SpaceTarget::Manage(ManageOp::Create))
        && allows(SpaceTarget::Manage(ManageOp::Update))
        && allows(SpaceTarget::Read)
        && [
            SpaceAction::Create,
            SpaceAction::Update,
            SpaceAction::Delete,
        ]
        .into_iter()
        .all(|action| {
            allows(SpaceTarget::Write {
                action,
                collection: "*",
            })
        })
}

/// The creator's PDS as their DID names it now, which must be the one the
/// session talks to.
async fn destination(state: &AppState, session: &AppSession) -> Result<String, AppError> {
    let named =
        crate::profile::resolve_pds_endpoint(&state.http, &state.config.plc_url, &session.did)
            .await?
            .trim_end_matches('/')
            .to_string();
    if !named.eq_ignore_ascii_case(&session.pds) {
        return Err(AppError::Conflict(format!(
            "your DID names {named} as your PDS, but this session is with {}; sign in again",
            session.pds
        )));
    }
    Ok(named)
}

fn space_ref(space: &Space) -> String {
    crate::spaces::handoff::job::space_ref(space)
}

/// Everything a move can check before it starts.
pub struct Checked {
    pub session: AppSession,
    pub target: Target,
}

/// The checks before a move starts, for `caller`'s session
/// (`api_client_id`, `dpop_key_id`).
pub async fn check(
    state: &AppState,
    space: &Space,
    caller: &str,
    api_client_id: &str,
    dpop_key_id: &str,
) -> Result<Checked, AppError> {
    if !enabled(state).await {
        return Err(AppError::Forbidden(
            "this instance's operator hasn't enabled moving spaces to their creators' PDSes".into(),
        ));
    }
    if caller != space.creator_did {
        return Err(AppError::Forbidden(
            "only the account that created this space can move it".into(),
        ));
    }
    if !on_creator_did(state, space).await? {
        return Err(AppError::BadRequest(
            "only a space on its creator's own DID moves this way".into(),
        ));
    }
    if crate::spaces::hosting::of(&state.db, state.db_backend, &space.id).await? != Hosting::Hosted
    {
        return Err(AppError::Conflict("this space isn't hosted here".into()));
    }
    if let Some(h) = store::latest(state, &space.id).await?
        && (h.state == store::ACTIVE || h.state == store::CANCELLING)
    {
        return Err(AppError::Conflict(
            "this space is already being moved".into(),
        ));
    }
    crate::spaces::managing_app::managing_app(state)
        .await
        .map_err(|_| {
            AppError::ServerMisconfigured(
                "this instance needs a service identity to manage a space it moves".into(),
            )
        })?;
    let (session, granted) = AppSession::load(state, api_client_id, dpop_key_id, caller)
        .await?
        .ok_or_else(|| {
            AppError::Forbidden("this app's session can't be used for a move; sign in again".into())
        })?;
    if !grant_covers(&granted, space) {
        return Err(AppError::Forbidden(format!(
            "this session needs space scopes for {}: manage create and update, read, and create, update and delete on every collection",
            space.type_nsid
        )));
    }
    let pds = destination(state, &session).await?;
    let target = Target::open(&pds, &state.config.user_agent).await?;
    if !target.takes_spaces().await? {
        return Err(AppError::BadRequest(
            "your PDS can't take a space: it has no com.atproto.space.exportSpaceMeta".into(),
        ));
    }
    if session.get_space(state, &space_ref(space)).await?.is_some() {
        return Err(AppError::Conflict(
            "a space already exists at this address on your PDS".into(),
        ));
    }
    let hosted = crate::spaces::handoff::control::hosted_member_repos(state, space).await?;
    if hosted > 0 {
        return Err(AppError::Conflict(format!(
            "this instance still hosts {hosted} member repo(s) in the space; they move to their members' PDSes first"
        )));
    }
    Ok(Checked { session, target })
}

/// Record the move and queue its job, with the creator's app session.
pub async fn start(state: &AppState, space: &Space, checked: Checked) -> Result<String, AppError> {
    let id = store::insert_user_move(
        state,
        &store::NewUserMove {
            space_id: &space.id,
            did: &space.did,
            target_pds: &checked.target.url,
            target_did: &checked.target.did,
            api_client_id: &checked.session.api_client_id,
            dpop_key_id: &checked.session.dpop_key_id,
        },
    )
    .await?;
    crate::jobs::db::create_job(
        state,
        crate::spaces::handoff::job::JOB_TYPE,
        &serde_json::json!({ "handoff_id": id }),
        &space.creator_did,
        false,
        Some(&checked.session.api_client_id),
        Some(&checked.session.dpop_key_id),
    )
    .await?;
    crate::spaces::handoff::control::audit(
        state,
        EVENT_REQUESTED,
        Some(&space.creator_did),
        space,
        serde_json::json!({ "handoff": id, "target": checked.target.url }),
    )
    .await;
    Ok(id)
}

/// The fold of the creator's local repo in the space, its records, and its
/// rev, or `None` when the creator holds no records there.
async fn creator_repo(
    state: &AppState,
    space: &Space,
) -> Result<
    Option<(
        crate::spaces::space_mac::Commit,
        Vec<crate::spaces::types::SpaceRecord>,
    )>,
    AppError,
> {
    let records = crate::spaces::db::list_all_space_records(
        &state.db,
        state.db_backend,
        &space.id,
        &space.did,
    )
    .await?;
    if records.is_empty() {
        return Ok(None);
    }
    let mut fold = crate::spaces::lthash::LtHashState::new();
    for r in &records {
        fold.add(&crate::spaces::lthash::record_element(
            &r.collection,
            &r.rkey,
            &r.cid,
        ));
    }
    let mut conn = state
        .db
        .acquire()
        .await
        .map_err(|e| AppError::Internal(format!("failed to acquire connection: {e}")))?;
    let rev =
        crate::spaces::db::read_repo_state(&mut conn, state.db_backend, &space.id, &space.did)
            .await?
            .and_then(|s| s.rev)
            .unwrap_or_else(crate::tid::generate_tid);
    drop(conn);
    Ok(Some((
        crate::spaces::space_mac::Commit {
            ver: 1,
            repo: space.did.clone(),
            space: space_ref(space),
            rev,
            data: fold.hash(),
        },
        records,
    )))
}

/// Whether a space at the move's address on the creator's PDS is the copy
/// this move made: the move sent an import, the space names this instance's
/// DID as its managing app (whatever fragment), and its writers are the ones
/// the import named. `None` when there is no space there. Never decided by
/// an exact match of the policy, which a PDS may normalise.
async fn copy_is_ours(
    state: &AppState,
    session: &AppSession,
    space: &Space,
    moved: &store::UserMove,
) -> Result<Option<bool>, AppError> {
    let import_sent = moved.import_started_at.is_some();
    let space_ref = space_ref(space);
    let Some(policy) = session.get_space(state, &space_ref).await? else {
        return Ok(None);
    };
    let instance = crate::auth::service_auth::instance_did(
        &state.db,
        state.db_backend,
        &state.config.public_url,
    )
    .await?;
    let names_us = policy["managingApp"]
        .as_str()
        .and_then(|app| app.split_once('#'))
        .is_some_and(|(did, _)| did == instance);
    if !import_sent || !names_us {
        return Ok(Some(false));
    }
    if moved.writers_sent_unreadable {
        return Ok(Some(false));
    }
    let sent = match &moved.writers_sent {
        Some(sent) => sent.clone(),
        None => writer_dids(state, space).await?,
    };
    let listed = writers_there(state, session, space).await?;
    Ok(Some(sent == listed))
}

/// The writer set of the space on the creator's PDS, read with a credential
/// the creator's own delegation token gets.
async fn writers_there(
    state: &AppState,
    session: &AppSession,
    space: &Space,
) -> Result<std::collections::BTreeSet<String>, AppError> {
    let space_ref = space_ref(space);
    let token = session
        .get(
            state,
            "com.atproto.space.getDelegationToken",
            &[("space", &space_ref)],
        )
        .await?["token"]
        .as_str()
        .map(str::to_owned)
        .ok_or_else(|| AppError::BadGateway("the creator's PDS gave no delegation token".into()))?;
    let key = crate::spaces::authority::random_key()?;
    let key_did =
        happyview_plc::private_key_to_did_key(&zeroize::Zeroizing::new(key.to_bytes().to_vec()))?;
    let target = Target::open(&session.pds, &state.config.user_agent).await?;
    let (credential, _) = target
        .authorize_space_sync(&space_ref, &key_did, Some(&token), None)
        .await?;
    let mut listed = std::collections::BTreeSet::new();
    let mut cursor: Option<String> = None;
    loop {
        let mut params = vec![("space", space_ref.clone()), ("limit", "1000".to_string())];
        if let Some(c) = &cursor {
            params.push(("cursor", c.clone()));
        }
        let resp = crate::spaces::native_client::credential_get(
            state,
            &credential,
            &key,
            &space.did,
            &session.pds,
            "com.atproto.space.listWriters",
            &params,
            axum::http::HeaderMap::new(),
        )
        .await?;
        let page: serde_json::Value = resp
            .json()
            .await
            .map_err(|e| AppError::BadGateway(format!("listWriters answered badly: {e}")))?;
        let repos = page["repos"].as_array().cloned().unwrap_or_default();
        for entry in &repos {
            // A removal is typed; an untyped entry is one only without a rev.
            let removed = match entry["$type"].as_str() {
                Some(t) => t.ends_with("#repoRemoved"),
                None => entry["repoRev"].is_null(),
            };
            if let Some(repo) = entry["repo"].as_str()
                && !removed
            {
                listed.insert(repo.to_string());
            }
        }
        match page["cursor"].as_str() {
            Some(c) if repos.len() >= 1000 => cursor = Some(c.to_string()),
            _ => break,
        }
    }
    Ok(listed)
}

/// The DIDs of [`archive_writers`].
async fn writer_dids(
    state: &AppState,
    space: &Space,
) -> Result<std::collections::BTreeSet<String>, AppError> {
    Ok(archive_writers(state, space)
        .await?
        .into_iter()
        .map(|w| w.repo_did)
        .collect())
}

/// The archive's writers: every writer this instance knows, the creator
/// among them.
async fn archive_writers(
    state: &AppState,
    space: &Space,
) -> Result<Vec<crate::spaces::writers::Writer>, AppError> {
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
        writers.extend(page);
        if done {
            break;
        }
    }
    Ok(writers)
}

/// Why a move can't go on, as opposed to a failure worth retrying.
fn stop(message: impl Into<String>) -> AppError {
    AppError::XrpcError {
        status: axum::http::StatusCode::CONFLICT,
        code: "MoveStopped",
        message: message.into(),
    }
}

fn is_stop(e: &AppError) -> bool {
    matches!(
        e,
        AppError::XrpcError {
            code: "MoveStopped",
            ..
        }
    )
}

/// A move that must wait for an admin: the creator's repo on their PDS isn't
/// the one sent. The space stays frozen until an admin finishes or abandons
/// the move.
fn held(message: impl Into<String>) -> AppError {
    AppError::XrpcError {
        status: axum::http::StatusCode::CONFLICT,
        code: "MoveHeld",
        message: message.into(),
    }
}

fn is_held(e: &AppError) -> bool {
    matches!(
        e,
        AppError::XrpcError {
            code: "MoveHeld",
            ..
        }
    )
}

/// A move held for an admin.
pub const EVENT_HELD: &str = "space_handoff.user_move_held";
/// An admin finished a held move, accepting the creator's PDS's repo.
pub const EVENT_FINISHED: &str = "space_handoff.user_move_finished";
/// An admin abandoned a held move.
pub const EVENT_ABANDONED: &str = "space_handoff.user_move_abandoned";

/// Take the move `id` as far as it goes, under the space's lock.
pub async fn advance(state: &AppState, id: &str) -> Result<Step, AppError> {
    let Some(handoff) = store::get(state, id).await? else {
        return Err(AppError::NotFound("move not found".into()));
    };
    let _guard = crate::spaces::handoff::control::lock(&handoff.space_id).await;
    let Some(handoff) = store::get(state, id).await? else {
        return Err(AppError::NotFound("move not found".into()));
    };
    if handoff.state != store::ACTIVE {
        return Ok(Step::parse(&handoff.step));
    }
    let moved = store::user_move(state, id).await?;
    // Held for an admin: nothing moves until one acts.
    if moved.held_at.is_some() {
        return Ok(Step::parse(&handoff.step));
    }
    let space = crate::spaces::db::get_space(&state.db, state.db_backend, &handoff.space_id)
        .await?
        .ok_or_else(|| AppError::NotFound("Space not found".into()))?;
    let (Some(api_client_id), Some(dpop_key_id)) =
        (moved.api_client_id.as_deref(), moved.dpop_key_id.as_deref())
    else {
        return Err(stop("this move names no session"));
    };
    let Some((session, granted)) =
        AppSession::load(state, api_client_id, dpop_key_id, &space.did).await?
    else {
        return Err(stop("the creator's app session can no longer be used"));
    };
    if !grant_covers(&granted, &space) {
        return Err(stop(
            "the creator's app session no longer holds the space scopes a move needs",
        ));
    }
    let space_ref = space_ref(&space);
    let mut step = Step::parse(&handoff.step);

    let hosting = crate::spaces::hosting::of(&state.db, state.db_backend, &space.id).await?;
    if step == Step::Start {
        match hosting {
            Hosting::Hosted => {
                crate::spaces::publish::withdraw_and_freeze(state, &space.id).await?
            }
            Hosting::HandingOff => {}
            Hosting::Delegated => return Err(stop("the space is already hosted elsewhere")),
        }
        crate::spaces::handoff::control::record_step(state, &handoff, &space, Step::Frozen).await?;
        step = Step::Frozen;
    }

    // Every step before the switch runs only on a frozen space.
    if (step == Step::Frozen || step == Step::Meta)
        && crate::spaces::hosting::of(&state.db, state.db_backend, &space.id).await?
            != Hosting::HandingOff
    {
        return Err(stop("the space isn't frozen for a move"));
    }

    if step == Step::Frozen {
        // Re-checked just before the import: the destination, that no space
        // is there unless it is ours, and that no member repo is hosted here.
        let pds = destination(state, &session).await?;
        if !pds.eq_ignore_ascii_case(&handoff.target_pds) {
            return Err(stop(format!(
                "the creator's PDS is now {pds}, not {}",
                handoff.target_pds
            )));
        }
        let target = Target::open(&pds, &state.config.user_agent).await?;
        if target.did != handoff.target_did {
            return Err(stop(format!(
                "the creator's PDS now names itself {}, not {}",
                target.did, handoff.target_did
            )));
        }
        if crate::spaces::handoff::control::hosted_member_repos(state, &space).await? > 0 {
            return Err(stop("a member repo is hosted here again"));
        }
        let policy = crate::spaces::handoff::job::target_policy(state, &space).await?;
        match copy_is_ours(state, &session, &space, &moved).await? {
            None => {
                let writers = archive_writers(state, &space).await?;
                let dids = writers.iter().map(|w| w.repo_did.clone()).collect();
                store::set_writers_sent(state, id, &dids).await?;
                let archive = crate::spaces::space_meta::serialize_space_meta(
                    &space_ref,
                    &policy,
                    &[],
                    &writers,
                )?;
                store::mark_import(state, id, false).await?;
                session
                    .post_archive(state, "com.atproto.space.importSpaceMeta", archive)
                    .await?;
                store::mark_import(state, id, true).await?;
            }
            // An import whose answer was lost.
            Some(true) => {
                store::mark_import(state, id, true).await?;
            }
            Some(false) => {
                return Err(stop(
                    "a space this move didn't make is at this address on the creator's PDS",
                ));
            }
        }
        crate::spaces::handoff::control::record_step(state, &handoff, &space, Step::Meta).await?;
        step = Step::Meta;
    }

    if step == Step::Meta {
        let local = creator_repo(state, &space).await?;
        // With nothing of the creator's to send, any repo of theirs there is
        // a stray all the same.
        if local.is_none() && session.latest(state, &space_ref).await?.is_some() {
            return Err(held(
                "the creator already has a repo in this space on their PDS, and none was sent",
            ));
        }
        if let Some((commit, records)) = local {
            match session
                .latest(state, &space_ref)
                .await?
                .map(|(_, data)| data)
            {
                None => {
                    let archive = crate::spaces::star_repo::serialize_repo(&commit, &records)?;
                    session
                        .post_archive(state, "com.atproto.space.importRepo", archive)
                        .await?;
                    let landed = session
                        .latest(state, &space_ref)
                        .await?
                        .map(|(_, data)| data);
                    if landed.as_deref() != Some(&commit.data[..]) {
                        return Err(held(
                            "the creator's repo on their PDS doesn't match what was sent",
                        ));
                    }
                }
                // A resume: the import already landed.
                Some(data) if data == commit.data => {}
                // An import replaces whatever is there: never over a repo.
                Some(_) => {
                    return Err(held(
                        "the creator already has a repo in this space on their PDS that isn't the one being moved",
                    ));
                }
            }
        }
        switch(state, &handoff, &space, &session, false).await?;
        step = Step::Switched;
    }

    if step == Step::Switched || step == Step::Active {
        let target = Target::open(&handoff.target_pds, &state.config.user_agent).await?;
        if let Err(e) = crate::spaces::handoff::syncer::authorize(
            state, &target, None, id, &space.did, &space_ref,
        )
        .await
        {
            crate::spaces::handoff::job::alert(
                state,
                &space,
                &format!("syncing from the creator's PDS failed: {e}"),
            )
            .await;
            return Err(AppError::Internal(format!("not synced yet: {e}")));
        }
        crate::spaces::handoff::expire_registrations(state, &space).await;
        crate::spaces::handoff::control::record_step(state, &handoff, &space, Step::Done).await?;
        store::finish(state, id, store::COMPLETED, None).await?;
        crate::spaces::handoff::control::audit(
            state,
            crate::spaces::handoff::control::EVENT_COMPLETED,
            None,
            &space,
            serde_json::json!({ "handoff": id }),
        )
        .await;
        step = Step::Done;
    }
    Ok(step)
}

/// The local switch: delegated, the delegation recorded, the creator's repo
/// read from their PDS from now on, in one transaction.
async fn switch(
    state: &AppState,
    handoff: &store::Handoff,
    space: &Space,
    session: &AppSession,
    accept_theirs: bool,
) -> Result<(), AppError> {
    let managing_app = crate::spaces::managing_app::managing_app(state).await?;
    let client_id = crate::spaces::handoff::syncer::client_id(state);
    let creator = creator_repo(state, space).await?;
    // The PDS gives the imported repo a rev of its own; an admin finishing a
    // held move takes the PDS's repo as it is.
    let landed = match &creator {
        Some(_) => session.latest(state, &space_ref(space)).await?,
        None => None,
    };
    let landed_rev = landed
        .as_ref()
        .map(|(rev, _)| rev.clone())
        .filter(|rev| !rev.is_empty());
    let mut tx = crate::db::begin_write(&state.db, state.db_backend)
        .await
        .map_err(|e| AppError::Internal(format!("failed to start a transaction: {e}")))?;
    let switched = crate::spaces::hosting::set(
        &mut *tx,
        state.db_backend,
        &space.id,
        Hosting::Delegated,
        &[Hosting::HandingOff, Hosting::Delegated],
    )
    .await?;
    // Dropped, and so rolled back, unless the space was still frozen.
    if !switched {
        return Err(stop("the space isn't frozen for a move"));
    }
    crate::spaces::managing_app::record_delegation_for(
        &mut *tx,
        state.db_backend,
        &space.id,
        &session.pds,
        &managing_app,
        Some(&client_id),
    )
    .await?;
    if let Some((commit, records)) = &creator {
        let data = match (&landed, accept_theirs) {
            (Some((_, theirs)), true) => theirs.clone(),
            _ => commit.data.to_vec(),
        };
        if accept_theirs {
            // Kept for recovery: what the creator held here that their PDS's
            // repo doesn't carry.
            let now = crate::db::now_rfc3339();
            for r in records {
                crate::db::query(&crate::db::adapt_sql(
                    "INSERT INTO happyview_space_stranded_records (uri, space_id, author_did, collection, rkey, record, cid, handoff_id, stranded_at) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?)",
                    state.db_backend,
                ))
                .bind(&r.uri)
                .bind(&space.id)
                .bind(&r.author_did)
                .bind(&r.collection)
                .bind(&r.rkey)
                .bind(r.record.to_string())
                .bind(&r.cid)
                .bind(&handoff.id)
                .bind(&now)
                .execute(&mut *tx)
                .await
                .map_err(|e| AppError::Internal(format!("failed to keep a stranded record: {e}")))?;
            }
            // The index is rebuilt from the PDS's repo by the first sync.
            crate::db::query(&crate::db::adapt_sql(
                "DELETE FROM happyview_space_records WHERE space_id = ? AND author_did = ?",
                state.db_backend,
            ))
            .bind(&space.id)
            .bind(&space.did)
            .execute(&mut *tx)
            .await
            .map_err(|e| {
                AppError::Internal(format!("failed to clear the creator's records: {e}"))
            })?;
            crate::db::query(&crate::db::adapt_sql(
                "UPDATE happyview_space_repo_state SET sync_cursor = NULL, lthash_state = ? WHERE space_id = ? AND author_did = ?",
                state.db_backend,
            ))
            .bind(crate::spaces::lthash::LtHashState::new().as_bytes().to_vec())
            .bind(&space.id)
            .bind(&space.did)
            .execute(&mut *tx)
            .await
            .map_err(|e| AppError::Internal(format!("failed to reset the creator's repo: {e}")))?;
        }
        crate::db::query(&crate::db::adapt_sql(
            "UPDATE happyview_space_repo_state SET host_mode = 'native', hash = ?, rev = COALESCE(?, rev), updated_at = ? WHERE space_id = ? AND author_did = ?",
            state.db_backend,
        ))
        .bind(data)
        .bind(landed_rev)
        .bind(crate::db::now_rfc3339())
        .bind(&space.id)
        .bind(&space.did)
        .execute(&mut *tx)
        .await
        .map_err(|e| AppError::Internal(format!("failed to move the creator's repo: {e}")))?;
    }
    store::set_switched(state, &mut tx, &handoff.id).await?;
    tx.commit()
        .await
        .map_err(|e| AppError::Internal(format!("failed to commit a switch: {e}")))?;
    crate::spaces::handoff::control::audit(
        state,
        crate::spaces::handoff::EVENT_SWITCHED,
        Some(&space.creator_did),
        space,
        serde_json::json!({ "handoff": handoff.id, "host": session.pds }),
    )
    .await;
    Ok(())
}

/// A move that can't finish. Before its import it is simply unfrozen. After,
/// the copy it made on the creator's PDS is deleted first, and only a copy
/// shown to be its own: one that can't be shown, or can't be deleted, holds
/// the move, frozen, for an admin, with an alert. The space is never hosted
/// here again while a copy of it may still be live there.
async fn give_up(
    state: &AppState,
    handoff: &store::Handoff,
    message: &str,
) -> Result<bool, AppError> {
    let moved = store::user_move(state, &handoff.id).await?;
    let space =
        crate::spaces::db::get_space(&state.db, state.db_backend, &handoff.space_id).await?;
    if moved.import_started_at.is_some()
        && let Some(space) = &space
    {
        // Each failure below is retried while it may be passing, and held for
        // an admin once the move has been frozen long past its limit.
        let long_frozen = frozen_for(handoff) > chrono::Duration::minutes(2 * FREEZE_LIMIT_MINUTES);
        let bounded = |e: AppError, what: &str| {
            let why = format!("the move stopped ({message}), and {what}: {e}");
            async move {
                if long_frozen {
                    hold_for_admin(state, handoff, space, &why).await
                } else {
                    e
                }
            }
        };
        let session = match (moved.api_client_id.as_deref(), moved.dpop_key_id.as_deref()) {
            (Some(c), Some(k)) => match AppSession::load(state, c, k, &space.did).await {
                Ok(found) => found.map(|(s, _)| s),
                Err(e) => {
                    return Err(bounded(e, "the creator's app session can't be checked").await);
                }
            },
            _ => None,
        };
        let Some(session) = session else {
            return Err(hold_for_admin(
                state,
                handoff,
                space,
                &format!("the move stopped ({message}), and the copy it made on the creator's PDS can't be deleted without the creator's app session"),
            )
            .await);
        };
        let ours = match copy_is_ours(state, &session, space, &moved).await {
            Ok(ours) => ours,
            Err(e) => {
                return Err(bounded(
                    e,
                    "whether the space on the creator's PDS is the copy it made can't be checked",
                )
                .await);
            }
        };
        match ours {
            None => {}
            Some(true) => {
                if let Err(e) = session
                    .post(
                        state,
                        "com.atproto.space.deleteSpace",
                        &serde_json::json!({ "space": space_ref(space) }),
                    )
                    .await
                {
                    return Err(bounded(
                        e,
                        "the copy it made on the creator's PDS can't be deleted",
                    )
                    .await);
                }
            }
            Some(false) => {
                return Err(hold_for_admin(
                    state,
                    handoff,
                    space,
                    &format!("the move stopped ({message}), and the space at its address on the creator's PDS can't be shown to be the copy it made"),
                )
                .await);
            }
        }
    }
    if !unfreeze_failed(state, handoff, message).await? {
        return Ok(false);
    }
    if let Some(space) = &space {
        crate::spaces::handoff::job::alert(
            state,
            space,
            &format!("a move to the creator's PDS stopped and was undone: {message}. Anything written straight to the space on that PDS since the import was removed with it."),
        )
        .await;
    }
    Ok(true)
}

/// How long the move has been under way.
fn frozen_for(handoff: &store::Handoff) -> chrono::Duration {
    chrono::DateTime::parse_from_rfc3339(&handoff.created_at)
        .map(|t| chrono::Utc::now() - t.with_timezone(&chrono::Utc))
        .unwrap_or_default()
}

/// Hold the move for an admin, the space frozen, with a protected alert.
async fn hold_for_admin(
    state: &AppState,
    handoff: &store::Handoff,
    space: &Space,
    why: &str,
) -> AppError {
    let _ = store::set_held(state, &handoff.id, true, Some(why)).await;
    crate::spaces::handoff::control::audit(
        state,
        EVENT_HELD,
        None,
        space,
        serde_json::json!({ "handoff": handoff.id, "why": why }),
    )
    .await;
    crate::spaces::handoff::job::alert(
        state,
        space,
        &format!("a move to the creator's PDS is held for an admin: {why}. The space stays frozen here. If the space at {} on {} isn't this instance's to delete, the creator or an admin deletes it there, then an admin releases the move.", space_ref(space), handoff.target_pds),
    )
    .await;
    held(why)
}

/// End the move as `end` and host the space here again, in one transaction;
/// then publish what the space publishes again. A move no longer under way
/// is left as it is, and so is its space: whether it was ended is returned.
async fn unfreeze(
    state: &AppState,
    handoff: &store::Handoff,
    end: &str,
    message: &str,
) -> Result<bool, AppError> {
    let mut tx = crate::db::begin_write(&state.db, state.db_backend)
        .await
        .map_err(|e| AppError::Internal(format!("failed to start a transaction: {e}")))?;
    let ended = crate::db::query(&crate::db::adapt_sql(
        "UPDATE happyview_space_handoffs SET state = ?, error = ?, held_at = NULL, updated_at = ? WHERE id = ? AND state IN (?, ?)",
        state.db_backend,
    ))
    .bind(end)
    .bind(message)
    .bind(crate::db::now_rfc3339())
    .bind(&handoff.id)
    .bind(store::ACTIVE)
    .bind(store::CANCELLING)
    .execute(&mut *tx)
    .await
    .map_err(|e| AppError::Internal(format!("failed to end a move: {e}")))?
    .rows_affected()
        > 0;
    if !ended {
        return Ok(false);
    }
    crate::spaces::hosting::set(
        &mut *tx,
        state.db_backend,
        &handoff.space_id,
        Hosting::Hosted,
        &[Hosting::HandingOff, Hosting::Hosted],
    )
    .await?;
    tx.commit()
        .await
        .map_err(|e| AppError::Internal(format!("failed to end a move: {e}")))?;
    if let Err(e) =
        crate::spaces::publish::sync(state, &handoff.space_id, crate::spaces::publish::Scope::All)
            .await
    {
        tracing::warn!(space = %handoff.space_id, error = %e, "couldn't publish a space again after its move stopped");
    }
    Ok(true)
}

/// [`unfreeze`], ending the move as failed.
async fn unfreeze_failed(
    state: &AppState,
    handoff: &store::Handoff,
    message: &str,
) -> Result<bool, AppError> {
    unfreeze(state, handoff, store::FAILED, message).await
}

/// The job's run of a `user_authority` move.
pub async fn run(state: &AppState, _job: &Job, id: &str) -> NativeOutcome {
    match advance(state, id).await {
        Ok(step) => NativeOutcome::Completed(serde_json::json!({ "step": step.as_str() })),
        Err(e) => {
            let message = e.to_string();
            let Ok(Some(handoff)) = store::get(state, id).await else {
                return NativeOutcome::Failed(message);
            };
            if handoff.state != store::ACTIVE {
                return NativeOutcome::Completed(
                    serde_json::json!({ "step": handoff.step, "cancelled": true }),
                );
            }
            let step = Step::parse(&handoff.step);
            if is_held(&e) {
                let _ = store::set_held(state, id, true, Some(&message)).await;
                if let Ok(Some(space)) =
                    crate::spaces::db::get_space(&state.db, state.db_backend, &handoff.space_id)
                        .await
                {
                    crate::spaces::handoff::control::audit(
                        state,
                        EVENT_HELD,
                        None,
                        &space,
                        serde_json::json!({ "handoff": id, "why": message }),
                    )
                    .await;
                    crate::spaces::handoff::job::alert(
                        state,
                        &space,
                        &format!("a move to the creator's PDS is held for an admin to finish or abandon: {message}"),
                    )
                    .await;
                }
                return NativeOutcome::Completed(
                    serde_json::json!({ "step": step.as_str(), "held": message }),
                );
            }
            // Before or after its import: a move frozen too long gives up,
            // deleting its copy only once it is shown to be ours.
            let frozen_too_long = step <= Step::Meta
                && frozen_for(&handoff) > chrono::Duration::minutes(FREEZE_LIMIT_MINUTES);
            let permanent = is_stop(&e)
                || matches!(
                    e,
                    AppError::Forbidden(_) | AppError::Auth(_) | AppError::BadRequest(_)
                )
                || frozen_too_long;
            // After the switch, only forward.
            if !permanent || step >= Step::Switched {
                let _ = store::set_error(state, id, &message).await;
                return NativeOutcome::RetryAt {
                    not_before_ms: chrono::Utc::now().timestamp_millis() + RETRY_MS,
                    result: serde_json::json!({ "step": step.as_str(), "error": message }),
                };
            }
            let _guard = crate::spaces::handoff::control::lock(&handoff.space_id).await;
            // Read again under the lock: an admin or the creator may have
            // ended, finished or held the move since.
            let fresh = match store::get(state, id).await {
                Ok(Some(h)) => store::user_move(state, id).await.map(|m| Some((h, m))),
                Ok(None) => Ok(None),
                Err(e) => Err(e),
            };
            let handoff = match fresh {
                Ok(Some((h, m)))
                    if h.state == store::ACTIVE
                        && m.held_at.is_none()
                        && Step::parse(&h.step) < Step::Switched =>
                {
                    h
                }
                Ok(_) => {
                    return NativeOutcome::Completed(
                        serde_json::json!({ "step": step.as_str(), "cancelled": true }),
                    );
                }
                Err(e) => {
                    return NativeOutcome::RetryAt {
                        not_before_ms: chrono::Utc::now().timestamp_millis() + RETRY_MS,
                        result: serde_json::json!({ "step": step.as_str(), "error": e.to_string() }),
                    };
                }
            };
            match give_up(state, &handoff, &message).await {
                Ok(_) => NativeOutcome::Failed(message),
                Err(e) if is_held(&e) => NativeOutcome::Completed(
                    serde_json::json!({ "step": step.as_str(), "held": e.to_string() }),
                ),
                Err(undo) => {
                    let _ =
                        store::set_error(state, id, &format!("{message}; undoing: {undo}")).await;
                    NativeOutcome::RetryAt {
                        not_before_ms: chrono::Utc::now().timestamp_millis() + RETRY_MS,
                        result: serde_json::json!({ "step": step.as_str(), "error": message }),
                    }
                }
            }
        }
    }
}

/// Whether `granted` names `method` for `aud` in an `rpc:` scope of its own.
/// A blanket grant such as `transition:generic` isn't consent to move a
/// space.
pub fn consents_by_name(granted: &str, method: &str, aud: &str) -> bool {
    granted
        .split_whitespace()
        .filter_map(happyview_scopes::RpcPermission::parse)
        .any(|p| p.matches(method, aud))
}

/// The procedure a creator's app calls to cancel a move before its import.
pub const CANCEL_METHOD: &str = "dev.happyview.space.cancelMoveToMyPds";
/// A move was cancelled before its import.
pub const EVENT_CANCELLED: &str = "space_handoff.user_move_cancelled";

/// The active move of `space`, if it is a `user_authority` one.
async fn active_move(
    state: &AppState,
    space: &Space,
) -> Result<(store::Handoff, store::UserMove), AppError> {
    let handoff = store::latest(state, &space.id)
        .await?
        .filter(|h| h.state == store::ACTIVE)
        .ok_or_else(|| AppError::Conflict("this space has no move under way".into()))?;
    let moved = store::user_move(state, &handoff.id).await?;
    if moved.kind != store::KIND_USER_AUTHORITY {
        return Err(AppError::Conflict(
            "this space has no move under way".into(),
        ));
    }
    Ok((handoff, moved))
}

/// Whether the move of `space` can be cancelled: under way, and its import
/// never sent. After that the creator's PDS may be hosting the space, and
/// only an admin's abandon (which deletes the copy) undoes it.
pub async fn check_cancel(state: &AppState, space: &Space) -> Result<store::Handoff, AppError> {
    let (handoff, moved) = active_move(state, space).await?;
    if moved.import_started_at.is_some() {
        return Err(AppError::Conflict(
            "this move has already sent its import; an admin can abandon it".into(),
        ));
    }
    Ok(handoff)
}

/// Cancel a move before its import, holding the space's lock: the space is
/// hosted here again, and nothing was sent to the creator's PDS.
pub async fn cancel(
    state: &AppState,
    actor: &str,
    space: &Space,
    _guard: tokio::sync::OwnedMutexGuard<()>,
) -> Result<(), AppError> {
    let handoff = check_cancel(state, space).await?;
    if !unfreeze(state, &handoff, store::CANCELLED, "cancelled").await? {
        return Err(AppError::Conflict(
            "this space has no move under way".into(),
        ));
    }
    crate::spaces::handoff::control::audit(
        state,
        EVENT_CANCELLED,
        Some(actor),
        space,
        serde_json::json!({ "handoff": handoff.id }),
    )
    .await;
    Ok(())
}

/// A move an admin can abandon: under way, and not yet switched.
pub async fn check_abandon(state: &AppState, space: &Space) -> Result<store::Handoff, AppError> {
    let (handoff, _) = active_move(state, space).await?;
    if Step::parse(&handoff.step) >= Step::Switched {
        return Err(AppError::Conflict(
            "this move has switched; the space is hosted on the creator's PDS".into(),
        ));
    }
    Ok(handoff)
}

#[derive(serde::Deserialize)]
pub struct MoveInput {
    space: String,
}

/// The creator's move routes, mounted beside the space routes and behind the
/// same rate limit.
pub fn routes() -> axum::Router<AppState> {
    axum::Router::new()
        .route(
            &format!("/xrpc/{METHOD}"),
            axum::routing::post(move_to_my_pds),
        )
        .route(
            &format!("/xrpc/{CANCEL_METHOD}"),
            axum::routing::post(cancel_move_to_my_pds),
        )
}

/// `POST /xrpc/dev.happyview.space.moveToMyPds`: a space's creator, through
/// an app's session holding `rpc:dev.happyview.space.moveToMyPds` and the
/// space scopes an import needs, moves their space onto their own PDS.
pub async fn move_to_my_pds(
    axum::extract::State(state): axum::extract::State<AppState>,
    claims: crate::auth::XrpcClaims,
    axum::Json(input): axum::Json<MoveInput>,
) -> Result<axum::Json<serde_json::Value>, AppError> {
    let identity = claims
        .identity
        .ok_or_else(|| AppError::Auth("moving a space needs the creator's app session".into()))?;
    let (Some(client_key), Some(dpop_key_id)) = (identity.client_key(), identity.dpop_key_id())
    else {
        return Err(AppError::Auth(
            "moving a space needs the creator's app session".into(),
        ));
    };
    let api_client_id = crate::repo::get_dpop_client_id(&state, client_key).await?;
    let uri = crate::spaces::SpaceUri::parse(&input.space)?;
    let space = crate::spaces::hosting::space_named(&state.db, state.db_backend, &uri)
        .await?
        .ok_or_else(|| AppError::NotFound("Space not found".into()))?;
    if let Some((_, granted)) =
        AppSession::load(&state, &api_client_id, dpop_key_id, identity.did()).await?
    {
        let aud = crate::spaces::managing_app::managing_app(&state).await?;
        if !consents_by_name(&granted, METHOD, &aud) {
            return Err(AppError::Forbidden(format!(
                "this session needs rpc:{METHOD}?aud={aud}"
            )));
        }
    }
    let checked = check(&state, &space, identity.did(), &api_client_id, dpop_key_id).await?;
    let id = start(&state, &space, checked).await?;
    Ok(axum::Json(serde_json::json!({
        "id": id,
        "message": "Your space is moving to your PDS. Writes to it wait until the move finishes.",
    })))
}

/// A held move, checked before an admin's token is spent.
pub async fn check_held(state: &AppState, space: &Space) -> Result<store::Handoff, AppError> {
    let handoff = store::latest(state, &space.id)
        .await?
        .filter(|h| h.state == store::ACTIVE)
        .ok_or_else(|| AppError::Conflict("this space has no move waiting".into()))?;
    let moved = store::user_move(state, &handoff.id).await?;
    if moved.kind != store::KIND_USER_AUTHORITY || moved.held_at.is_none() {
        return Err(AppError::Conflict(
            "this space has no move held for an admin".into(),
        ));
    }
    Ok(handoff)
}

/// An admin finishes a held move: the creator's PDS's repo is taken as it
/// is, what the creator held here is kept as stranded records, and the move
/// goes on to sync. Only a move whose import landed, and whose space there
/// is shown to be the copy it made, can be finished. Called holding the
/// space's lock.
pub async fn finish_held(
    state: &AppState,
    actor: &str,
    space: &Space,
    guard: tokio::sync::OwnedMutexGuard<()>,
) -> Result<(), AppError> {
    let handoff = check_held(state, space).await?;
    let moved = store::user_move(state, &handoff.id).await?;
    let (Some(client), Some(key)) = (moved.api_client_id.as_deref(), moved.dpop_key_id.as_deref())
    else {
        return Err(AppError::Conflict("this move names no session".into()));
    };
    if Step::parse(&handoff.step) != Step::Meta || moved.imported_at.is_none() {
        return Err(AppError::Conflict(
            "this move's import never landed on the creator's PDS; it can only be abandoned".into(),
        ));
    }
    let (session, _) = AppSession::load(state, client, key, &space.did)
        .await?
        .ok_or_else(|| {
            AppError::Conflict("the creator's app session can no longer be used".into())
        })?;
    if copy_is_ours(state, &session, space, &moved).await? != Some(true) {
        return Err(AppError::Conflict(
            "the space on the creator's PDS can't be shown to be the copy this move made; it can only be abandoned".into(),
        ));
    }
    switch(state, &handoff, space, &session, true).await?;
    store::set_held(state, &handoff.id, false, None).await?;
    crate::spaces::handoff::control::audit(
        state,
        EVENT_FINISHED,
        Some(actor),
        space,
        serde_json::json!({ "handoff": handoff.id }),
    )
    .await;
    drop(guard);
    // Sync, as any move does after its switch; the job takes over if that
    // fails now.
    if let Err(e) = advance(state, &handoff.id).await {
        tracing::warn!(space = %space.id, error = %e, "a finished move isn't synced yet; its job retries");
        crate::jobs::db::create_job(
            state,
            crate::spaces::handoff::job::JOB_TYPE,
            &serde_json::json!({ "handoff_id": handoff.id }),
            &space.creator_did,
            false,
            Some(client),
            Some(key),
        )
        .await?;
    }
    Ok(())
}

/// An admin released a held move once its space was gone from the creator's
/// PDS, hosting the space here again.
pub const EVENT_RELEASED: &str = "space_handoff.user_move_released";

/// What an admin's release found on the creator's PDS.
#[derive(Debug)]
pub enum Release {
    /// No space is at the move's address there: the space can be hosted
    /// here again. `checked` says how that was established: as the creator,
    /// or anonymously with the admin's note of what they checked.
    Gone { checked: String },
    /// A space is, or may be, still at the move's address there: nothing
    /// changes.
    CopyRemains(serde_json::Value),
}

/// The import a move sent and never heard back from may still land for this
/// long.
const IMPORT_IN_FLIGHT_MINUTES: i64 = 10;

/// What is at the move's address on the creator's PDS: `Ok(None)` only when
/// the PDS answers that there is none, with whether that answer was to an
/// anonymous call. Asked with the creator's session when it can still be
/// used; any other answer counts as a copy that may be there.
async fn space_there(
    state: &AppState,
    handoff: &store::Handoff,
    moved: &store::UserMove,
    space: &Space,
) -> Result<Result<bool, serde_json::Value>, AppError> {
    let space_ref = space_ref(space);
    let session = match (moved.api_client_id.as_deref(), moved.dpop_key_id.as_deref()) {
        (Some(c), Some(k)) => AppSession::load(state, c, k, &space.did)
            .await?
            .map(|(s, _)| s),
        _ => None,
    };
    if let Some(session) = session {
        return Ok(match session.get_space(state, &space_ref).await {
            Ok(None) => Ok(false),
            Ok(Some(policy)) => Err(serde_json::json!({ "policy": policy })),
            Err(e) => Err(serde_json::json!({ "unchecked": e.to_string() })),
        });
    }
    let url = format!(
        "{}/xrpc/com.atproto.space.getSpace",
        handoff.target_pds.trim_end_matches('/')
    );
    let answer = match state
        .http
        .get(&url)
        .query(&[("space", &space_ref)])
        .send()
        .await
    {
        Ok(answer) => answer,
        Err(e) => return Ok(Err(serde_json::json!({ "unchecked": e.to_string() }))),
    };
    let status = answer.status();
    let body: serde_json::Value = answer.json().await.unwrap_or_default();
    if !status.is_success()
        && matches!(
            body["error"].as_str(),
            Some("SpaceNotFound" | "SpaceDeleted")
        )
    {
        return Ok(Ok(true));
    }
    if status.is_success() {
        return Ok(Err(serde_json::json!({ "policy": body["policy"] })));
    }
    Ok(Err(serde_json::json!({
        "unchecked": format!("the PDS answered {status}"),
        "answer": body,
    })))
}

/// A move an admin can release: held, and not switched.
pub async fn check_release(state: &AppState, space: &Space) -> Result<store::Handoff, AppError> {
    let handoff = check_held(state, space).await?;
    if Step::parse(&handoff.step) >= Step::Switched {
        return Err(AppError::Conflict(
            "this move has switched; the space is hosted on the creator's PDS".into(),
        ));
    }
    Ok(handoff)
}

/// Whether a held move can be released now. Read-only, so it runs, under
/// the space's lock, before an admin's token is spent.
///
/// Only once the creator's PDS answers that no space is at the move's
/// address: asked as the creator when their session can still be used (a
/// creator who signs in to the app again gives it a fresh one). An anonymous
/// "none" is taken only with `checked_by_admin`, the admin's own note of
/// what they checked on the PDS, since a PDS may answer so to hide a space.
/// An import sent and never answered is waited out first, as it may still
/// land.
pub async fn what_remains(
    state: &AppState,
    space: &Space,
    checked_by_admin: Option<&str>,
) -> Result<Release, AppError> {
    let checked_by_admin = checked_by_admin.map(str::trim).filter(|c| !c.is_empty());
    let handoff = check_release(state, space).await?;
    let moved = store::user_move(state, &handoff.id).await?;
    if moved.imported_at.is_none()
        && let Some(started) = moved
            .import_started_at
            .as_deref()
            .and_then(|t| chrono::DateTime::parse_from_rfc3339(t).ok())
        && chrono::Utc::now() - started.with_timezone(&chrono::Utc)
            < chrono::Duration::minutes(IMPORT_IN_FLIGHT_MINUTES)
    {
        return Err(AppError::Conflict(format!(
            "this move's import was sent and never answered, and may still land; release it {IMPORT_IN_FLIGHT_MINUTES} minutes after it was sent"
        )));
    }
    let remains = |found: serde_json::Value, remove: &str| {
        Release::CopyRemains(serde_json::json!({
            "pds": handoff.target_pds,
            "space": space_ref(space),
            "found": found,
            "remove": remove,
        }))
    };
    Ok(match space_there(state, &handoff, &moved, space).await? {
        Ok(false) => Release::Gone {
            checked: "as the creator".into(),
        },
        Ok(true) if checked_by_admin.is_some() => Release::Gone {
            checked: format!(
                "anonymously, with the admin's check: {}",
                checked_by_admin.unwrap_or_default()
            ),
        },
        Ok(true) => remains(
            serde_json::json!({ "unchecked": "the creator's app session can't be used, and the PDS's answer to an anonymous call may hide a space" }),
            "Have the creator sign in to the app again, so the check can be made as them, or check the creator's PDS yourself and release again with confirmCopyRemoved naming what you checked.",
        ),
        Err(found) => remains(
            found,
            "Delete this space on the creator's PDS (com.atproto.space.deleteSpace, as the creator), then release the move again.",
        ),
    })
}

/// Host a released move's space here again and end the move as failed,
/// once [`what_remains`] found it gone, under the same hold of the space's
/// lock.
pub async fn release_now(
    state: &AppState,
    actor: &str,
    space: &Space,
    released: &Release,
    _guard: &tokio::sync::OwnedMutexGuard<()>,
) -> Result<(), AppError> {
    let Release::Gone { checked } = released else {
        return Err(AppError::Conflict(
            "a space is still at this address on the creator's PDS".into(),
        ));
    };
    let handoff = check_release(state, space).await?;
    if !unfreeze_failed(
        state,
        &handoff,
        "released by an admin once the space was gone from the creator's PDS",
    )
    .await?
    {
        return Err(AppError::Conflict(
            "this space has no move under way".into(),
        ));
    }
    crate::spaces::handoff::control::audit(
        state,
        EVENT_RELEASED,
        Some(actor),
        space,
        serde_json::json!({
            "handoff": handoff.id,
            "pds": handoff.target_pds,
            "checked": checked,
        }),
    )
    .await;
    Ok(())
}

/// An admin abandons a held move: the copy it made on the creator's PDS is
/// deleted, and the space is hosted here again. Called holding the space's
/// lock.
pub async fn abandon_held(
    state: &AppState,
    actor: &str,
    space: &Space,
    _guard: tokio::sync::OwnedMutexGuard<()>,
) -> Result<(), AppError> {
    let handoff = check_abandon(state, space).await?;
    if !give_up(state, &handoff, "abandoned by an admin").await? {
        return Err(AppError::Conflict(
            "this space has no move under way".into(),
        ));
    }
    crate::spaces::handoff::control::audit(
        state,
        EVENT_ABANDONED,
        Some(actor),
        space,
        serde_json::json!({ "handoff": handoff.id }),
    )
    .await;
    Ok(())
}

/// `POST /xrpc/dev.happyview.space.cancelMoveToMyPds`: a space's creator,
/// through an app's session holding `rpc:dev.happyview.space.cancelMoveToMyPds`,
/// cancels a move before its import is sent.
pub async fn cancel_move_to_my_pds(
    axum::extract::State(state): axum::extract::State<AppState>,
    claims: crate::auth::XrpcClaims,
    axum::Json(input): axum::Json<MoveInput>,
) -> Result<axum::http::StatusCode, AppError> {
    let identity = claims.identity.ok_or_else(|| {
        AppError::Auth("cancelling a move needs the creator's app session".into())
    })?;
    let (Some(client_key), Some(dpop_key_id)) = (identity.client_key(), identity.dpop_key_id())
    else {
        return Err(AppError::Auth(
            "cancelling a move needs the creator's app session".into(),
        ));
    };
    let api_client_id = crate::repo::get_dpop_client_id(&state, client_key).await?;
    let uri = crate::spaces::SpaceUri::parse(&input.space)?;
    let space = crate::spaces::hosting::space_named(&state.db, state.db_backend, &uri)
        .await?
        .ok_or_else(|| AppError::NotFound("Space not found".into()))?;
    if identity.did() != space.creator_did {
        return Err(AppError::Forbidden(
            "only the space's creator can cancel its move".into(),
        ));
    }
    let (_, granted) = AppSession::load(&state, &api_client_id, dpop_key_id, identity.did())
        .await?
        .ok_or_else(|| {
            AppError::Forbidden("this app's session can't be used; sign in again".into())
        })?;
    let aud = crate::spaces::managing_app::managing_app(&state).await?;
    if !consents_by_name(&granted, CANCEL_METHOD, &aud) {
        return Err(AppError::Forbidden(format!(
            "this session needs rpc:{CANCEL_METHOD}?aud={aud}"
        )));
    }
    check_cancel(&state, &space).await?;
    let guard = crate::spaces::handoff::control::try_lock(&space.id).await?;
    cancel(&state, identity.did(), &space, guard).await?;
    Ok(axum::http::StatusCode::NO_CONTENT)
}

#[cfg(test)]
mod tests;
