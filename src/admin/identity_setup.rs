//! The service identity's setup through the admin API, for a dashboard that
//! reaches this instance with a management ticket rather than a session on
//! its own origin.
//!
//! Every route needs `settings:manage`. The steps are the setup wizard's
//! (`crate::setup`), with three differences: changing mode is one atomic
//! call that refuses before it changes anything; registering a did:plc is
//! idempotent; and the attached account signs in through a server-side state
//! bound to the admin who started it, with no session cookie swapped.

use axum::Json;
use axum::extract::State;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Redirect, Response};
use rand::Rng;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::AppState;
use crate::db::{adapt_sql, now_rfc3339};
use crate::error::AppError;
use crate::event_log::{EventLog, Severity, log_event};
use crate::service_identity::{self, IdentityMode, ServiceIdentity};

use super::auth::UserAuth;
use super::permissions::Permission;

/// The redirect a stored sign-in carries when it is an attach step's: the
/// state follows the prefix. Never a URL, so nothing else can mistake it for
/// one, and `/auth/login` refuses it.
pub(crate) const ATTACH_REDIRECT_PREFIX: &str = "hv-attach:";

/// How long an attach state lasts.
const ATTACH_TTL_MINUTES: i64 = 10;

/// What `did:web` is refused with when the instance isn't on its own
/// address.
const DID_WEB_REFUSED: &str = "did:web is only available on the project's own HappyProto address.";

/// The scopes the attached account signs in with: the dashboard's
/// `ATTACHED_ACCOUNT_SCOPE`.
pub(crate) fn attached_account_scope() -> String {
    format!(
        "atproto identity:* {}",
        crate::lexicon_publishing::status::SCHEMA_WRITE_SCOPE
    )
}

#[derive(Debug, Serialize, PartialEq)]
pub(crate) struct ModeAllowed {
    ok: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    reason: Option<String>,
}

/// One of the instance's domains that a did:web may name.
#[derive(Debug, Clone, Serialize, PartialEq)]
pub(crate) struct DidWebHost {
    /// The host as a request to the domain names it: its port included when
    /// it has one.
    pub host: String,
    pub primary: bool,
    #[serde(skip)]
    pub url: String,
}

/// The host a request to `url` names: lowercased, with its port when it has
/// one.
pub(crate) fn request_host(url: &str) -> Option<String> {
    let url = url::Url::parse(url).ok()?;
    let host = url.host_str()?.to_ascii_lowercase();
    Some(match url.port() {
        Some(port) => format!("{host}:{port}"),
        None => host,
    })
}

/// The did:web that names `host`.
pub(crate) fn did_web_for_host(host: &str) -> String {
    format!("did:web:{}", host.replace(':', "%3A"))
}

/// The host a did:web names, port included.
pub(crate) fn host_of_did_web(did: &str) -> Option<String> {
    let host = did.strip_prefix("did:web:")?;
    Some(host.replace("%3A", ":").replace("%3a", ":"))
}

/// The domains a did:web may name: every domain the instance serves, or with
/// `DID_WEB_HOST` set, only that one. The primary comes first.
pub(crate) async fn did_web_hosts(state: &AppState) -> Vec<DidWebHost> {
    let pin = state
        .config
        .did_web_host
        .as_deref()
        .map(str::to_ascii_lowercase);
    let mut hosts: Vec<DidWebHost> = state
        .domain_cache
        .all()
        .await
        .into_iter()
        .filter(|d| {
            pin.as_deref()
                .is_none_or(|pin| d.host().eq_ignore_ascii_case(pin))
        })
        .filter_map(|d| {
            Some(DidWebHost {
                host: request_host(&d.url)?,
                primary: d.is_primary,
                url: d.url.clone(),
            })
        })
        .collect();
    hosts.sort_by(|a, b| b.primary.cmp(&a.primary).then(a.host.cmp(&b.host)));
    hosts
}

/// `host`, checked as a did:web host: one of [`did_web_hosts`], reached at
/// its URL by this instance. The host as stored, or why it can't be.
pub(crate) async fn check_did_web_host(state: &AppState, host: &str) -> Result<String, String> {
    let wanted = host.trim().trim_end_matches('/').to_ascii_lowercase();
    let wanted = wanted
        .strip_prefix("https://")
        .or_else(|| wanted.strip_prefix("http://"))
        .unwrap_or(&wanted)
        .to_string();
    let hosts = did_web_hosts(state).await;
    let Some(found) = hosts.into_iter().find(|h| h.host == wanted) else {
        return Err(if state.config.did_web_host.is_some() {
            DID_WEB_REFUSED.to_string()
        } else {
            format!("{wanted} isn't one of this instance's domains.")
        });
    };
    // PUBLIC_URL is the address the instance is configured to have, and a
    // DID_WEB_HOST the address the platform gave it: both are taken as
    // reaching it. Any other domain is probed, a primary one included when
    // it isn't PUBLIC_URL's.
    let configured = request_host(&state.config.public_url).as_deref() == Some(found.host.as_str());
    if !configured && state.config.did_web_host.is_none() {
        crate::did_web_probe::reaches_this_instance(
            &state.config.url_with_base_path(&found.url),
            &found.host,
            &state.config.user_agent,
        )
        .await?;
    }
    Ok(found.host)
}

/// The did:web a request asks for: `requested`, checked, or with none named
/// on an instance with `DID_WEB_HOST`, that host's. `None` only where a
/// did:web may still follow the request's domain.
pub(crate) async fn requested_did_web(
    state: &AppState,
    requested: Option<&str>,
) -> Result<Option<String>, AppError> {
    let host = match (requested, state.config.did_web_host.as_deref()) {
        (Some(host), _) => host.to_string(),
        (None, Some(pin)) => did_web_hosts(state)
            .await
            .into_iter()
            .next()
            .map(|h| h.host)
            .ok_or_else(|| AppError::BadRequest(format!("{DID_WEB_REFUSED} ({pin})")))?,
        (None, None) => return Ok(None),
    };
    let host = check_did_web_host(state, &host)
        .await
        .map_err(AppError::BadRequest)?;
    Ok(Some(did_web_for_host(&host)))
}

/// The checks a did:web on `host` would pass, as the dashboard lists them.
async fn host_checks(state: &AppState, host: &str) -> Result<Value, AppError> {
    let did = did_web_for_host(host);
    let (reachable, reason) = match check_did_web_host(state, host).await {
        Ok(_) => (true, None),
        Err(reason) => (false, Some(reason)),
    };
    let entries = crate::service_entries::list_entries(&state.db, state.db_backend).await?;
    let identity = service_identity::get_identity(&state.db, state.db_backend).await?;
    // A did:web's #atproto key, read as its document would publish it; any
    // other identity gets one made when did:web is chosen.
    let (key_ok, key_detail) = match identity.as_ref().filter(|i| i.mode == IdentityMode::DidWeb) {
        Some(identity) => match crate::server::extract_public_key_multibase(identity, state) {
            Ok(multibase) => (true, format!("#atproto: {multibase}")),
            Err(_) => (
                false,
                "#atproto can't be read; choose did:web again to make a new key".to_string(),
            ),
        },
        None => (true, "#atproto is made when did:web is chosen".to_string()),
    };
    let mut body = json!({
        "ok": reachable,
        "host": host,
        "did": did,
        "checks": [
            { "key": "reachable", "ok": reachable, "detail": reason },
            { "key": "id", "ok": true, "detail": did },
            {
                "key": "key",
                "ok": key_ok,
                "detail": key_detail,
            },
            {
                "key": "service",
                "ok": !entries.is_empty(),
                "detail": if entries.is_empty() {
                    "No service entries yet, so PDSes can't proxy to this DID.".to_string()
                } else {
                    format!("{} service entries", entries.len())
                },
            },
        ],
    });
    if let Some(reason) = reason {
        body["reason"] = reason.into();
    }
    Ok(body)
}

/// Which modes this instance may take. did:web needs a domain it may name
/// ([`did_web_hosts`]).
pub(crate) async fn allowed_modes(state: &AppState) -> Vec<(&'static str, ModeAllowed)> {
    let did_web = if !did_web_hosts(state).await.is_empty() {
        ModeAllowed {
            ok: true,
            reason: None,
        }
    } else if state.domain_cache.primary().await.is_none() {
        ModeAllowed {
            ok: false,
            reason: Some("this instance has no primary domain yet".into()),
        }
    } else {
        ModeAllowed {
            ok: false,
            reason: Some(DID_WEB_REFUSED.into()),
        }
    };
    let ok = || ModeAllowed {
        ok: true,
        reason: None,
    };
    vec![
        ("not_exposed", ok()),
        ("did_web", did_web),
        ("did_plc", ok()),
        ("attach_account", ok()),
    ]
}

/// Refuse `mode` when this instance may not take it, with the reason.
pub(crate) async fn require_mode_allowed(
    state: &AppState,
    mode: &IdentityMode,
) -> Result<(), AppError> {
    match allowed_modes(state)
        .await
        .into_iter()
        .find(|(name, _)| *name == mode.as_str())
    {
        Some((_, allowed)) if !allowed.ok => Err(AppError::BadRequest(
            allowed
                .reason
                .unwrap_or_else(|| "that mode isn't available".into()),
        )),
        _ => Ok(()),
    }
}

/// GET /admin/service-identity/setup
pub(super) async fn status(
    auth: UserAuth,
    State(state): State<AppState>,
) -> Result<Json<Value>, AppError> {
    auth.require(Permission::SettingsManage).await?;
    let setup = service_identity::get_setup_status(&state.db, state.db_backend).await?;
    let identity = service_identity::get_identity(&state.db, state.db_backend).await?;
    let attached = identity
        .as_ref()
        .and_then(|i| i.attached_account_did.clone());
    let signed_in = match &attached {
        Some(did) => attached_session_stored(&state, did).await?,
        None => false,
    };
    let code_requested = plc_code_requested(&state).await?;
    let allowed: serde_json::Map<String, Value> = allowed_modes(&state)
        .await
        .into_iter()
        .map(|(mode, allowed)| (mode.to_string(), json!(allowed)))
        .collect();
    let chosen = identity
        .as_ref()
        .filter(|i| i.mode == IdentityMode::DidWeb)
        .and_then(|i| i.did.as_deref())
        .and_then(host_of_did_web);
    Ok(Json(json!({
        "identity_mode": setup.identity_mode,
        "did": identity.as_ref().and_then(|i| i.did.clone()),
        "identity_configured": setup.identity_configured,
        "plc_verified": setup.plc_verified,
        "setup_complete": setup.setup_complete,
        "allowed_modes": allowed,
        "attach": {
            "attached_account_did": attached,
            "signed_in": signed_in,
            "code_requested": code_requested,
        },
        "did_web": {
            "hosts": did_web_hosts(&state).await,
            "chosen": chosen,
        },
    })))
}

/// Whether a session is stored for the attached account `did` that can do
/// what the PLC steps ask: one granting `identity:*`. A dashboard sign-in's
/// narrower session doesn't count.
pub(crate) async fn attached_session_stored(state: &AppState, did: &str) -> Result<bool, AppError> {
    use atrium_common::store::Store;
    let Ok(did) = atrium_api::types::string::Did::new(did.to_string()) else {
        return Ok(false);
    };
    let store = crate::auth::oauth_store::DbSessionStore::new(
        state.db.clone(),
        state.db_backend,
        state.config.keyring(),
    );
    let session = store
        .get(&did)
        .await
        .map_err(|e| AppError::Internal(format!("session lookup failed: {e}")))?;
    Ok(session.is_some_and(|session| {
        session
            .token_set
            .scope
            .as_deref()
            .unwrap_or_default()
            .split_whitespace()
            .any(|scope| scope == "identity:*")
    }))
}

async fn plc_code_requested(state: &AppState) -> Result<bool, AppError> {
    let row: Option<(Option<String>,)> = crate::db::query_as(&adapt_sql(
        "SELECT plc_code_requested_at FROM happyview_service_identity WHERE id = 1",
        state.db_backend,
    ))
    .fetch_optional(&state.db)
    .await
    .map_err(|e| AppError::Internal(format!("identity lookup failed: {e}")))?;
    Ok(row.and_then(|(at,)| at).is_some())
}

#[derive(Debug, Deserialize)]
pub(super) struct ChangeModeBody {
    mode: String,
    attached_account_did: Option<String>,
    /// The mode the caller last read. Sent, a change since is a 409.
    expected_mode: Option<String>,
    /// Leaving did:plc or an attached account that has a DID: that DID,
    /// typed back, to confirm it is being given up.
    confirm_did: Option<String>,
    /// For did:web, the domain it names: one of `did_web.hosts`. Left out, a
    /// did:web that names a domain keeps it, the one `DID_WEB_HOST` names is
    /// taken when that is set, and otherwise the did:web follows whichever
    /// domain a request names, as before domains could be chosen.
    did_web_host: Option<String>,
}

fn conflict(body: Value) -> Response {
    (StatusCode::CONFLICT, Json(body)).into_response()
}

/// PUT /admin/service-identity/mode: start the identity over in `mode`.
///
/// Everything is checked before anything is written: the mode is one this
/// instance may take, an attached account is named, the caller's view is
/// current, and a DID being left behind was confirmed. Then one statement
/// clears the old identity (its DID, its keys and whether setup was done,
/// keeping the service entries) and sets up the new one, with any keys it
/// needs. A refused change leaves the identity as it was.
pub(super) async fn change_mode(
    auth: UserAuth,
    State(state): State<AppState>,
    Json(body): Json<ChangeModeBody>,
) -> Result<Response, AppError> {
    auth.require(Permission::SettingsManage).await?;
    let mode = IdentityMode::parse(&body.mode)
        .ok_or_else(|| AppError::BadRequest(format!("invalid identity mode: {}", body.mode)))?;
    require_mode_allowed(&state, &mode).await?;
    let attached = match mode {
        IdentityMode::AttachAccount => Some(
            body.attached_account_did
                .as_deref()
                .map(str::trim)
                .filter(|did| atrium_api::types::string::Did::new(did.to_string()).is_ok())
                .ok_or_else(|| {
                    AppError::BadRequest("attach_account needs attached_account_did, a DID".into())
                })?
                .to_string(),
        ),
        _ => None,
    };
    let did_web = match mode {
        IdentityMode::DidWeb => requested_did_web(&state, body.did_web_host.as_deref()).await?,
        _ => None,
    };

    let current = service_identity::get_identity(&state.db, state.db_backend).await?;
    let current_mode = current.as_ref().map(|c| c.mode.as_str());
    if let Some(expected) = body.expected_mode.as_deref()
        && current_mode.unwrap_or("not_exposed") != expected
    {
        return Ok(conflict(json!({
            "error": "identity changed",
            "mode": current_mode,
        })));
    }
    // Asking for the mode it already has changes nothing, except a did:plc,
    // where starting over is the point (and is confirmed below).
    if let Some(current) = &current
        && current.mode == mode
        && mode != IdentityMode::DidPlc
        && current.attached_account_did.as_deref() == attached.as_deref()
        && (mode != IdentityMode::DidWeb || current.did == did_web || did_web.is_none())
    {
        return Ok(StatusCode::NO_CONTENT.into_response());
    }
    if let Some(warning) = leaving_a_did(
        current.as_ref(),
        &mode,
        attached.as_deref(),
        did_web.as_deref(),
    ) && body.confirm_did.as_deref().map(str::trim)
        != current.as_ref().and_then(|c| c.did.as_deref())
    {
        return Ok(conflict(warning));
    }

    // A did:web moving to another of its domains keeps its key and its
    // finished setup: only the DID it is known by changes.
    if let Some(current) = &current
        && current.mode == IdentityMode::DidWeb
        && mode == IdentityMode::DidWeb
    {
        let updated = crate::db::query(&adapt_sql(
            "UPDATE happyview_service_identity SET did = ?, updated_at = ? \
             WHERE id = 1 AND updated_at = ?",
            state.db_backend,
        ))
        .bind(did_web.as_deref())
        .bind(now_rfc3339())
        .bind(current.updated_at.as_str())
        .execute(&state.db)
        .await
        .map_err(|e| AppError::Internal(format!("failed to change the identity: {e}")))?;
        if updated.rows_affected() == 0 {
            return Ok(conflict(json!({
                "error": "identity changed",
                "mode": current.mode.as_str(),
            })));
        }
        log_event(
            &state.db,
            EventLog {
                event_type: "service_identity.did_web_host_changed".to_string(),
                severity: Severity::Info,
                actor_did: Some(auth.did.clone()),
                subject: None,
                detail: json!({
                    "left_did": current.did,
                    "did": did_web,
                }),
            },
            state.db_backend,
        )
        .await;
        return Ok(StatusCode::NO_CONTENT.into_response());
    }

    let (signing_key_enc, rotation_key_enc) = match mode {
        IdentityMode::DidWeb => (
            Some(crate::setup::generate_encrypted_signing_key(&state)?),
            None,
        ),
        IdentityMode::DidPlc => (
            Some(crate::setup::generate_encrypted_signing_key(&state)?),
            Some(crate::setup::generate_encrypted_signing_key(&state)?),
        ),
        IdentityMode::AttachAccount | IdentityMode::NotExposed => (None, None),
    };

    let now = now_rfc3339();
    // One statement: the row is replaced whole, or not at all. With
    // `expected_mode`, only while the mode is still the one read.
    let mut sql = String::from(
        "UPDATE happyview_service_identity SET mode = ?, did = ?, signing_key_enc = ?, \
         rotation_key_enc = ?, attached_account_did = ?, setup_complete = ?, \
         plc_code_requested_at = NULL, updated_at = ? WHERE id = 1",
    );
    // Only while the row is still the one read, so a change made meanwhile,
    // such as a DID registered since, is never wiped unconfirmed.
    if current.is_some() {
        sql.push_str(" AND updated_at = ?");
    }
    let mut query = crate::db::query(&adapt_sql(&sql, state.db_backend))
        .bind(mode.as_str())
        .bind(did_web.as_deref())
        .bind(signing_key_enc.as_deref())
        .bind(rotation_key_enc.as_deref())
        .bind(attached.as_deref())
        .bind(false)
        .bind(&now);
    if let Some(current) = &current {
        query = query.bind(current.updated_at.as_str());
    }
    let updated = query
        .execute(&state.db)
        .await
        .map_err(|e| AppError::Internal(format!("failed to change the identity: {e}")))?;
    if updated.rows_affected() == 0 {
        if current.is_some() {
            let now_mode = service_identity::get_identity(&state.db, state.db_backend)
                .await?
                .map(|i| i.mode.as_str().to_string());
            return Ok(conflict(json!({
                "error": "identity changed",
                "mode": now_mode,
            })));
        }
        service_identity::upsert_identity(
            &state.db,
            state.db_backend,
            &mode,
            did_web.as_deref(),
            signing_key_enc.as_deref(),
            rotation_key_enc.as_deref(),
            attached.as_deref(),
        )
        .await?;
    }

    log_event(
        &state.db,
        EventLog {
            event_type: "service_identity.mode_changed".to_string(),
            severity: Severity::Info,
            actor_did: Some(auth.did.clone()),
            subject: None,
            detail: json!({
                "from": current_mode,
                "to": mode.as_str(),
                "left_did": current.as_ref().and_then(|c| c.did.clone()),
                "did": did_web,
            }),
        },
        state.db_backend,
    )
    .await;

    Ok(StatusCode::NO_CONTENT.into_response())
}

/// The confirmation a change needs when it leaves a did:plc, or an attached
/// account with a DID, behind: `None` when it needs none.
fn leaving_a_did(
    current: Option<&ServiceIdentity>,
    mode: &IdentityMode,
    attached: Option<&str>,
    did_web: Option<&str>,
) -> Option<Value> {
    let current = current?;
    let did = current.did.as_deref()?;
    let staying = match current.mode {
        IdentityMode::DidPlc => *mode == IdentityMode::DidPlc,
        IdentityMode::DidWeb => {
            if *mode == IdentityMode::DidWeb && did_web == Some(did) {
                return None;
            }
            false
        }
        IdentityMode::AttachAccount => {
            *mode == IdentityMode::AttachAccount
                && attached == current.attached_account_did.as_deref()
        }
        _ => return None,
    };
    if staying && current.mode == IdentityMode::AttachAccount {
        return None;
    }
    let warning = match current.mode {
        IdentityMode::DidPlc => format!(
            "This discards {did} and its rotation key. The DID stays registered at the PLC directory, and HappyView can't change it again without that key."
        ),
        IdentityMode::DidWeb => format!(
            "This stops using {did}. Anything that reaches this instance by that DID stops working until it is told the new one."
        ),
        _ => format!(
            "This stops using {did}. Its DID document keeps listing this instance until it is changed at the account's PDS."
        ),
    };
    Some(json!({
        "error": "confirm",
        "current_did": did,
        "mode": current.mode.as_str(),
        "warning": warning,
    }))
}

#[derive(Debug, Deserialize)]
pub(super) struct CheckHostBody {
    host: String,
}

/// POST /admin/service-identity/setup/did-web/check: whether a did:web may
/// name `host`, checked as choosing it would be, without choosing it.
pub(super) async fn check_host(
    auth: UserAuth,
    State(state): State<AppState>,
    Json(body): Json<CheckHostBody>,
) -> Result<Json<Value>, AppError> {
    auth.require(Permission::SettingsManage).await?;
    let host = body.host.trim().trim_end_matches('/').to_ascii_lowercase();
    let host = host
        .strip_prefix("https://")
        .or_else(|| host.strip_prefix("http://"))
        .unwrap_or(&host)
        .to_string();
    Ok(Json(host_checks(&state, &host).await?))
}

/// POST /admin/service-identity/setup/plc/register: the setup step, made
/// idempotent. A did:plc this setup already registered is answered again.
pub(super) async fn plc_register(
    auth: UserAuth,
    State(state): State<AppState>,
) -> Result<Json<Value>, AppError> {
    auth.require(Permission::SettingsManage).await?;
    crate::setup::require_setup_incomplete(&state).await?;
    if let Some(identity) = service_identity::get_identity(&state.db, state.db_backend).await?
        && identity.mode == IdentityMode::DidPlc
        && let Some(did) = identity.did
    {
        return Ok(Json(json!({ "did": did, "created": false })));
    }
    let Json(registered) = crate::setup::plc_register(auth, State(state)).await?;
    Ok(Json(json!({ "did": registered.did, "created": true })))
}

#[derive(Debug, Deserialize)]
pub(super) struct DidDocumentQuery {
    host: Option<String>,
}

/// GET /admin/service-identity/setup/did-document: what
/// `/.well-known/did.json` serves on a domain.
pub(super) async fn did_document(
    auth: UserAuth,
    State(state): State<AppState>,
    axum::extract::Query(query): axum::extract::Query<DidDocumentQuery>,
) -> Result<Json<Value>, AppError> {
    auth.require(Permission::SettingsManage).await?;
    let identity = service_identity::get_identity(&state.db, state.db_backend)
        .await?
        .filter(|i| i.mode == IdentityMode::DidWeb)
        .ok_or_else(|| AppError::BadRequest("the identity isn't did:web".into()))?;
    // A named domain's, as choosing it would make it; else the chosen
    // domain's; else the primary domain's, as a request to it names it.
    let host = match (
        query.host.as_deref(),
        identity.did.as_deref().and_then(host_of_did_web),
    ) {
        (Some(wanted), _) => {
            let wanted = wanted.trim().trim_end_matches('/').to_ascii_lowercase();
            let wanted = wanted
                .strip_prefix("https://")
                .or_else(|| wanted.strip_prefix("http://"))
                .unwrap_or(&wanted)
                .to_string();
            did_web_hosts(&state)
                .await
                .into_iter()
                .find(|h| h.host == wanted)
                .map(|h| h.host)
                .ok_or_else(|| {
                    AppError::BadRequest(format!("{wanted} isn't one of this instance's domains."))
                })?
        }
        (None, Some(chosen)) => chosen,
        (None, None) => {
            let primary = state.domain_cache.primary().await.ok_or_else(|| {
                AppError::BadRequest("this instance has no primary domain yet".into())
            })?;
            request_host(&primary.url).unwrap_or_else(|| primary.host().to_string())
        }
    };
    Ok(Json(
        crate::server::did_web_document(&state, &identity, &host).await?,
    ))
}

#[derive(Debug, Deserialize)]
pub(super) struct AttachStartBody {
    identifier: String,
    return_to: String,
}

/// Whether the dashboard may have a browser sent back to `return_to`: one
/// of this instance's domains, or an origin `MANAGEMENT_RETURN_ORIGINS`
/// names.
async fn return_allowed(state: &AppState, return_to: &str) -> bool {
    let Ok(url) = url::Url::parse(return_to) else {
        return false;
    };
    if !matches!(url.scheme(), "https" | "http") || !url.username().is_empty() {
        return false;
    }
    let origin = url.origin().ascii_serialization();
    state.domain_cache.is_allowed_origin(&origin).await
        || state.config.management_return_origins.contains(&origin)
}

/// POST /admin/service-identity/setup/attach/start: start the attached
/// account's sign-in. Answers its URL and a state the dashboard confirms
/// with; the state is the caller's alone, used once, for ten minutes.
pub(super) async fn attach_start(
    auth: UserAuth,
    State(state): State<AppState>,
    Json(body): Json<AttachStartBody>,
) -> Result<Json<Value>, AppError> {
    auth.require(Permission::SettingsManage).await?;
    // Before setup completes it is a setup step; after, a re-sign-in for a
    // session that lapsed. Either way the mode is attach_account.
    service_identity::get_identity(&state.db, state.db_backend)
        .await?
        .filter(|i| i.mode == IdentityMode::AttachAccount && i.attached_account_did.is_some())
        .ok_or_else(|| {
            AppError::BadRequest("set the identity to attach_account with an account first".into())
        })?;
    if !return_allowed(&state, body.return_to.trim()).await {
        return Err(AppError::BadRequest(
            "return_to must be on this instance or an allowed dashboard origin".into(),
        ));
    }
    let identifier = body.identifier.trim();
    if identifier.is_empty() {
        return Err(AppError::BadRequest("identifier is required".into()));
    }

    let mut bytes = [0u8; 32];
    rand::rng().fill_bytes(&mut bytes);
    let attach = hex::encode(bytes);
    let now = chrono::Utc::now();
    sweep_expired(&state).await;
    crate::db::query(&adapt_sql(
        "INSERT INTO happyview_identity_attach_states (state, caller_did, return_to, created_at, expires_at) \
         VALUES (?, ?, ?, ?, ?)",
        state.db_backend,
    ))
    .bind(&attach)
    .bind(&auth.did)
    .bind(body.return_to.trim())
    .bind(now.to_rfc3339())
    .bind((now + chrono::Duration::minutes(ATTACH_TTL_MINUTES)).to_rfc3339())
    .execute(&state.db)
    .await
    .map_err(|e| AppError::Internal(format!("failed to store the attach state: {e}")))?;

    let url = crate::auth::routes::start_attach_sign_in(&state, identifier, &attach).await?;
    Ok(Json(json!({ "url": url, "state": attach })))
}

async fn sweep_expired(state: &AppState) {
    let _ = crate::db::query(&adapt_sql(
        "DELETE FROM happyview_identity_attach_states WHERE expires_at < ?",
        state.db_backend,
    ))
    .bind(now_rfc3339())
    .execute(&state.db)
    .await;
}

type AttachRow = (String, String, Option<String>, Option<String>);

/// The state's caller, its return address, who signed in, and when it was
/// used, while it hasn't expired.
async fn attach_row(state: &AppState, attach: &str) -> Result<Option<AttachRow>, AppError> {
    crate::db::query_as(&adapt_sql(
        "SELECT caller_did, return_to, signed_in_did, used_at FROM happyview_identity_attach_states \
         WHERE state = ? AND expires_at > ?",
        state.db_backend,
    ))
    .bind(attach)
    .bind(now_rfc3339())
    .fetch_optional(&state.db)
    .await
    .map_err(|e| AppError::Internal(format!("attach state lookup failed: {e}")))
}

/// The attached account's sign-in finished, as `did`: note who signed in
/// against the state, and send the browser back to the dashboard. No
/// HappyView session is set; the account's OAuth session was stored before
/// this runs.
pub(crate) async fn finish_attach(state: &AppState, attach: &str, did: &str) -> Response {
    let row = match attach_row(state, attach).await {
        Ok(Some(row)) if row.3.is_none() => row,
        _ => {
            return AppError::BadRequest(
                "this sign-in has expired; start it again from the identity settings".into(),
            )
            .into_response();
        }
    };
    let expected = service_identity::get_identity(&state.db, state.db_backend)
        .await
        .ok()
        .flatten()
        .and_then(|i| i.attached_account_did);
    let outcome = if expected.as_deref() == Some(did) {
        let stored = crate::db::query(&adapt_sql(
            "UPDATE happyview_identity_attach_states SET signed_in_did = ? WHERE state = ? AND used_at IS NULL",
            state.db_backend,
        ))
        .bind(did)
        .bind(attach)
        .execute(&state.db)
        .await;
        match stored {
            Ok(_) => vec![("attach", "ok".to_string())],
            Err(_) => vec![
                ("attach", "error".to_string()),
                ("message", "the sign-in couldn't be recorded".to_string()),
            ],
        }
    } else {
        vec![
            ("attach", "error".to_string()),
            (
                "message",
                "that account isn't the one this instance is attaching".to_string(),
            ),
        ]
    };
    let mut url = match url::Url::parse(&row.1) {
        Ok(url) => url,
        Err(_) => {
            return AppError::BadRequest("the return address is invalid".into()).into_response();
        }
    };
    {
        let mut query = url.query_pairs_mut();
        query.append_pair("attach_state", attach);
        for (key, value) in &outcome {
            query.append_pair(key, value);
        }
    }
    Redirect::to(url.as_str()).into_response()
}

#[derive(Debug, Deserialize)]
pub(super) struct AttachConfirmBody {
    state: String,
}

/// POST /admin/service-identity/setup/attach/confirm: the attached
/// account's sign-in, as the caller who started it. The admin is who the
/// request authenticates as, never anything in its body.
pub(super) async fn attach_confirm(
    auth: UserAuth,
    State(state): State<AppState>,
    Json(body): Json<AttachConfirmBody>,
) -> Result<StatusCode, AppError> {
    auth.require(Permission::SettingsManage).await?;
    let unknown = || AppError::BadRequest("unknown, used or expired attach state".into());
    let (caller, _, signed_in, used) = attach_row(&state, body.state.trim())
        .await?
        .ok_or_else(unknown)?;
    if used.is_some() {
        return Err(unknown());
    }
    if caller != auth.did {
        return Err(AppError::Forbidden(
            "this attach state was started by another admin".into(),
        ));
    }
    let attached = service_identity::get_identity(&state.db, state.db_backend)
        .await?
        .and_then(|i| i.attached_account_did);
    let Some(signed_in) = signed_in else {
        return Err(AppError::Conflict(
            "the attached account hasn't finished signing in".into(),
        ));
    };
    if attached.as_deref() != Some(signed_in.as_str()) {
        return Err(AppError::BadRequest(
            "the account that signed in isn't the one this instance is attaching".into(),
        ));
    }
    let used = crate::db::query(&adapt_sql(
        "UPDATE happyview_identity_attach_states SET used_at = ? WHERE state = ? AND used_at IS NULL",
        state.db_backend,
    ))
    .bind(now_rfc3339())
    .bind(body.state.trim())
    .execute(&state.db)
    .await
    .map_err(|e| AppError::Internal(format!("failed to use the attach state: {e}")))?;
    if used.rows_affected() == 0 {
        return Err(unknown());
    }
    Ok(StatusCode::NO_CONTENT)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn identity(mode: IdentityMode, did: Option<&str>, attached: Option<&str>) -> ServiceIdentity {
        ServiceIdentity {
            mode,
            did: did.map(str::to_string),
            signing_key_enc: None,
            attached_account_did: attached.map(str::to_string),
            setup_complete: true,
            created_at: String::new(),
            updated_at: String::new(),
        }
    }

    #[test]
    fn leaving_a_did_needs_confirming_and_staying_put_doesnt() {
        let plc = identity(IdentityMode::DidPlc, Some("did:plc:a"), None);
        let warning = leaving_a_did(Some(&plc), &IdentityMode::DidWeb, None, None).unwrap();
        assert_eq!(warning["current_did"], "did:plc:a");
        // Starting did:plc over discards the old one too.
        assert!(leaving_a_did(Some(&plc), &IdentityMode::DidPlc, None, None).is_some());

        let attached = identity(
            IdentityMode::AttachAccount,
            Some("did:plc:b"),
            Some("did:plc:b"),
        );
        assert!(leaving_a_did(Some(&attached), &IdentityMode::NotExposed, None, None).is_some());
        assert!(
            leaving_a_did(
                Some(&attached),
                &IdentityMode::AttachAccount,
                Some("did:plc:c"),
                None
            )
            .is_some()
        );
        assert!(
            leaving_a_did(
                Some(&attached),
                &IdentityMode::AttachAccount,
                Some("did:plc:b"),
                None
            )
            .is_none()
        );

        // A did:web on a chosen domain is a DID too, unless it stays on it.
        let web = identity(IdentityMode::DidWeb, Some("did:web:x"), None);
        assert!(leaving_a_did(Some(&web), &IdentityMode::DidPlc, None, None).is_some());
        assert!(
            leaving_a_did(Some(&web), &IdentityMode::DidWeb, None, Some("did:web:y")).is_some()
        );
        assert!(
            leaving_a_did(Some(&web), &IdentityMode::DidWeb, None, Some("did:web:x")).is_none()
        );

        // Nothing to leave behind.
        let following = identity(IdentityMode::DidWeb, None, None);
        assert!(leaving_a_did(Some(&following), &IdentityMode::DidPlc, None, None).is_none());
        let unregistered = identity(IdentityMode::DidPlc, None, None);
        assert!(leaving_a_did(Some(&unregistered), &IdentityMode::DidWeb, None, None).is_none());
        assert!(leaving_a_did(None, &IdentityMode::DidPlc, None, None).is_none());
    }

    /// The callback's hand-off: the account that signed in is noted when it
    /// is the attached one, and the browser goes back to the dashboard with
    /// the state and the outcome, never a session.
    #[tokio::test]
    async fn a_finished_sign_in_is_noted_and_sent_back() {
        let Some(state) = crate::test_support::test_state_from_env().await else {
            return;
        };
        let attached = format!("did:plc:attached{}", uuid::Uuid::new_v4().simple());
        service_identity::upsert_identity(
            &state.db,
            state.db_backend,
            &IdentityMode::AttachAccount,
            None,
            None,
            None,
            Some(&attached),
        )
        .await
        .unwrap();
        let now = chrono::Utc::now();
        for name in ["finish-ok", "finish-wrong"] {
            crate::db::query(&adapt_sql(
                "INSERT INTO happyview_identity_attach_states (state, caller_did, return_to, created_at, expires_at) VALUES (?, ?, ?, ?, ?)",
                state.db_backend,
            ))
            .bind(format!("{name}-{attached}"))
            .bind("did:plc:admin")
            .bind("https://dash.example/identity?step=attach")
            .bind(now.to_rfc3339())
            .bind((now + chrono::Duration::minutes(5)).to_rfc3339())
            .execute(&state.db)
            .await
            .unwrap();
        }

        let ok = finish_attach(&state, &format!("finish-ok-{attached}"), &attached).await;
        let location = ok.headers()["location"].to_str().unwrap().to_string();
        assert!(
            location
                .starts_with("https://dash.example/identity?step=attach&attach_state=finish-ok-"),
            "{location}"
        );
        assert!(location.ends_with("&attach=ok"), "{location}");
        assert!(ok.headers().get("set-cookie").is_none());
        let row = attach_row(&state, &format!("finish-ok-{attached}"))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(row.2.as_deref(), Some(attached.as_str()));

        let wrong = finish_attach(
            &state,
            &format!("finish-wrong-{attached}"),
            "did:plc:intruder",
        )
        .await;
        let location = wrong.headers()["location"].to_str().unwrap().to_string();
        assert!(location.contains("attach=error"), "{location}");
        let row = attach_row(&state, &format!("finish-wrong-{attached}"))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(row.2, None);

        let unknown = finish_attach(&state, "no-such-state", &attached).await;
        assert_eq!(unknown.status(), StatusCode::BAD_REQUEST);
    }
}
