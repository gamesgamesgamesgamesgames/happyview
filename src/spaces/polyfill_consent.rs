//! Space access for repos HappyView holds, when the user's PDS can't grant it.
//!
//! A `space:` scope is granted by the user's authorization server. A PDS that
//! doesn't support spaces can't grant one, so since HappyView started checking
//! the grant at its source (HAP-416), apps couldn't reach the spaces HappyView
//! hosts for those users, though their repos are held by HappyView precisely
//! because their PDS can't hold them ("polyfill").
//!
//! The polyfill path lets them, within these bounds:
//!
//! - The space is one HappyView hosts. Every caller of the space scope checks
//!   is a HappyView-hosted space route.
//! - The caller's repo in it is `polyfill` or `migrating`, and the caller's PDS
//!   doesn't serve spaces. Once either changes, the PDS can grant `space:`
//!   itself, and only a real grant counts again.
//! - The session's registered scopes cover the request. The client's
//!   registration bounds what a session may register.
//! - The user consented to it, in one of two ways, by the API client's
//!   `require_space_consent` setting:
//!   - an operator's own app (`false`, the default) counts as consented, the
//!     way the instance's own dashboard does;
//!   - any other app needs the [`PERMISSION_SET`] granted by the user's
//!     authorization server, for this instance's audience.
//!
//! A real `space:` grant always counts; this path is only tried after it.

use std::time::Duration;

use axum::http::StatusCode;

use crate::AppState;
use crate::db::adapt_sql;
use crate::error::AppError;
use crate::spaces::host_mode::HostMode;

/// The permission set an app includes to ask for access to the spaces
/// HappyView holds for its users. It sits directly under `dev.happyview`,
/// beside `dev.happyview.adminFull`, so the lexicon authority HappyView
/// already publishes for (`_lexicon.happyview.dev`) covers it: a name a level
/// deeper, such as `dev.happyview.polyfill.space`, would need a DNS record of
/// its own under `polyfill.happyview.dev`.
pub const PERMISSION_SET: &str = "dev.happyview.polyfillSpaces";

/// The method the permission set grants: a name for the grant rather than a
/// route, as `dev.happyview.admin.manage` is for the admin API. It sits under
/// the set's own authority group, as a permission set requires.
pub const LXM: &str = "dev.happyview.space.polyfill";

/// The error code a third-party app gets when the polyfill path would apply
/// but the user hasn't granted [`PERMISSION_SET`]. Distinct, so an app can
/// send the user through sign-in again with the include.
pub const CONSENT_REQUIRED: &str = "SpaceConsentRequired";

/// The permission-set lexicon for [`PERMISSION_SET`], exactly as it is to be
/// published.
pub fn builtin_permission_set(nsid: &str) -> Option<serde_json::Value> {
    (nsid == PERMISSION_SET).then(|| {
        serde_json::from_str(include_str!("polyfill_permission_set.json"))
            .expect("the built-in permission set is valid JSON")
    })
}

/// Whether a scope the authorization server granted holds the expanded
/// permission set for this instance: an `rpc` permission naming [`LXM`] whose
/// audience is `instance_did`, with any service fragment.
///
/// The set's permission takes its audience from the include (`inheritAud`),
/// so consent given for one HappyView instance isn't consent for another. A
/// wildcard audience doesn't count: an include can't produce one, and
/// `transition:generic` doesn't either.
pub fn grants_polyfill(granted_scope: &str, instance_did: &str) -> bool {
    happyview_scopes::parse_scope_list(granted_scope)
        .iter()
        .filter_map(|s| happyview_scopes::RpcPermission::parse(s))
        .any(|p| {
            p.lxm.iter().any(|l| l == LXM)
                && p.aud
                    .split('#')
                    .next()
                    .is_some_and(|did| did == instance_did)
        })
}

/// The DID an app names as this instance's audience in the include: the
/// service identity's DID, or, on an instance with no identity or one that
/// isn't exposed, the `did:web` of `PUBLIC_URL`. `None` when neither can be
/// had, which includes a database error: the answer fails closed.
pub async fn instance_did(state: &AppState) -> Option<String> {
    use crate::service_identity::IdentityMode;
    let identity = match crate::service_identity::get_identity(&state.db, state.db_backend).await {
        Ok(identity) => identity,
        Err(e) => {
            tracing::warn!(error = %e, "could not read the service identity");
            return None;
        }
    };
    match identity {
        None => crate::auth::service_auth::did_web_for(&state.config.public_url),
        Some(identity) if identity.mode == IdentityMode::NotExposed => {
            crate::auth::service_auth::did_web_for(&state.config.public_url)
        }
        Some(_) => crate::auth::service_auth::instance_did(
            &state.db,
            state.db_backend,
            &state.config.public_url,
        )
        .await
        .ok(),
    }
}

/// The scope an app adds to its sign-in to ask for the polyfill path on this
/// instance, or `None` when the instance can't offer one: it has no DID, or
/// its DID can't be named as a scope's audience (a `did:web` with a port).
pub async fn include_scope(state: &AppState) -> Option<String> {
    let did = instance_did(state).await?;
    let aud = format!("{did}#happyview");
    if !happyview_scopes::is_absolute_did_ref(&aud) {
        return None;
    }
    // The audience is one percent-encoded value.
    Some(format!(
        "include:{PERMISSION_SET}?aud={}",
        urlencoding::encode(&aud)
    ))
}

/// Whether the API client requires its users' consent for the polyfill path.
pub async fn client_requires_consent(
    state: &AppState,
    api_client_id: &str,
) -> Result<bool, AppError> {
    let sql = adapt_sql(
        "SELECT require_space_consent FROM happyview_api_clients WHERE id = ?",
        state.db_backend,
    );
    let row: Option<(i32,)> = crate::db::query_as(&sql)
        .bind(api_client_id)
        .fetch_optional(&state.db)
        .await
        .map_err(|e| AppError::Internal(format!("failed to read an API client: {e}")))?;
    // A client that isn't there grants nothing; requiring consent is the
    // answer that does.
    Ok(row.is_none_or(|(v,)| v != 0))
}

/// What HappyView knows about whether a PDS serves spaces, for the polyfill
/// path. Only [`Verdict::Absent`] opens it: a PDS that couldn't be reached, or
/// answered in a way that says nothing, is [`Verdict::Unknown`], and the path
/// stays shut.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Verdict {
    /// The PDS doesn't serve spaces: its method list leaves them out, or it
    /// answers that the methods aren't there.
    Absent,
    /// The PDS serves spaces.
    Present,
    /// Nothing conclusive.
    Unknown,
}

impl Verdict {
    fn as_str(self) -> &'static str {
        match self {
            Self::Absent => "absent",
            Self::Present => "present",
            Self::Unknown => "unknown",
        }
    }

    fn parse(value: &str) -> Self {
        match value {
            "absent" => Self::Absent,
            "present" => Self::Present,
            _ => Self::Unknown,
        }
    }

    /// How long the verdict is served before it is refreshed.
    fn ttl(self) -> Duration {
        match self {
            Self::Absent | Self::Present => Duration::from_secs(60 * 60),
            Self::Unknown => Duration::from_secs(5 * 60),
        }
    }
}

/// How many TTLs old a verdict may be and still be served while it is being
/// refreshed. Past that it reads as [`Verdict::Unknown`], so a refresh that
/// keeps failing can't keep an old answer alive.
const MAX_STALENESS_TTLS: u32 = 2;

/// The `did` a verdict from an anonymous probe is stored under: it is about
/// the PDS, for everyone on it.
const ANONYMOUS: &str = "";

/// What an XRPC error answer says about the PDS: whether it is a PDS saying
/// it has no such method. Only an exact answer counts, on `400`, `404` or
/// `501`: the error `MethodNotImplemented`, as the reference PDS answers, or a
/// message `No service configured for com.atproto.space.…`, which the
/// reference gives when it tried to route the call elsewhere.
fn says_absent(status: u16, body: &[u8]) -> bool {
    if !matches!(status, 400 | 404 | 501) {
        return false;
    }
    let Ok(json) = serde_json::from_slice::<serde_json::Value>(body) else {
        return false;
    };
    json.get("error").and_then(|e| e.as_str()) == Some("MethodNotImplemented")
        || json
            .get("message")
            .and_then(|m| m.as_str())
            .is_some_and(|m| m.starts_with("No service configured for com.atproto.space."))
}

/// Ask the PDS, without signing in: its method list if it publishes one, or
/// how it answers a spaces method beside one that can't exist. Both have to
/// say "not here" for the answer to be [`Verdict::Absent`]; a server that
/// answers everything alike (a blanket `401`) says nothing.
async fn probe_anonymously(state: &AppState, pds: &str) -> Verdict {
    let support = crate::spaces::pds_support::probe(&state.http, pds).await;
    match support.tier {
        crate::spaces::pds_support::DetectionTier::Descriptor => {
            return if support.supported {
                Verdict::Present
            } else {
                Verdict::Absent
            };
        }
        crate::spaces::pds_support::DetectionTier::Probe if support.supported => {
            return Verdict::Present;
        }
        crate::spaces::pds_support::DetectionTier::Unreachable => return Verdict::Unknown,
        _ => {}
    }
    let ask = |nsid: &'static str| async move {
        let resp = state
            .http
            .get(format!("{}/xrpc/{nsid}", pds.trim_end_matches('/')))
            .timeout(PROBE_TIMEOUT)
            .send()
            .await
            .ok()?;
        let status = resp.status().as_u16();
        let body = crate::http_retry::read_limited(resp, 4096).await.ok()?;
        Some((status, body))
    };
    let (real, control) = tokio::join!(
        ask("com.atproto.space.listSpaces"),
        ask("com.atproto.space.zzzProbeControlDoesNotExist")
    );
    match (real, control) {
        (Some((rs, rb)), Some((cs, cb))) if says_absent(rs, &rb) && says_absent(cs, &cb) => {
            Verdict::Absent
        }
        _ => Verdict::Unknown,
    }
}

/// The DPoP session a signed-in probe is made with.
#[derive(Debug, Clone)]
pub struct ProbeSession {
    pub did: String,
    pub api_client_id: String,
    pub dpop_key_id: String,
}

/// Ask the PDS as the user, through their session: a PDS that answers every
/// anonymous call with `401` answers a signed-in one with what it has. Only
/// the session's current access token is used, never refreshed: an expired
/// or refused token is [`Verdict::Unknown`].
async fn probe_signed_in(state: &AppState, session: &ProbeSession) -> Verdict {
    let Some(keyring) = state.config.keyring() else {
        return Verdict::Unknown;
    };
    let answer = crate::oauth::pds_write::dpop_pds_get_once(
        &state.http,
        &state.db,
        state.db_backend,
        &keyring,
        &state.config.plc_url,
        &session.api_client_id,
        &session.did,
        &session.dpop_key_id,
        "com.atproto.space.listSpaces",
        PROBE_TIMEOUT,
    )
    .await;
    match answer {
        Ok(Some((status, _))) if (200..300).contains(&status) => Verdict::Present,
        Ok(Some((status, body))) if says_absent(status, &body) => Verdict::Absent,
        _ => Verdict::Unknown,
    }
}

/// How long one probe request may take.
const PROBE_TIMEOUT: Duration = Duration::from_secs(5);

/// Probe a PDS now and remember the verdict.
///
/// The anonymous probe's answer is about the PDS and stored for everyone on
/// it. When it says nothing and a session is at hand, the PDS is asked as the
/// user, and that answer is stored for that user only: a PDS-wide verdict is
/// never taken from one account's answer. Answers the verdict that applies to
/// the user.
pub(crate) async fn refresh_verdict(
    state: &AppState,
    pds: &str,
    session: Option<&ProbeSession>,
) -> Verdict {
    let started = crate::db::now_rfc3339();
    let anonymous = probe_anonymously(state, pds).await;
    record(state, pds, ANONYMOUS, anonymous, &started).await;
    if anonymous != Verdict::Unknown {
        return anonymous;
    }
    let Some(session) = session else {
        return anonymous;
    };
    let started = crate::db::now_rfc3339();
    let signed_in = probe_signed_in(state, session).await;
    record(state, pds, &session.did, signed_in, &started).await;
    signed_in
}

async fn record(state: &AppState, pds: &str, did: &str, verdict: Verdict, started: &str) {
    if let Err(e) = write_verdict(state, pds, did, verdict, started).await {
        tracing::warn!(pds, error = %e, "could not record a PDS's spaces verdict");
    }
}

/// PDSes being probed in the background, keyed by PDS and user, so concurrent
/// requests start one probe rather than one each.
static REFRESHING: std::sync::LazyLock<std::sync::Mutex<std::collections::HashSet<String>>> =
    std::sync::LazyLock::new(Default::default);

/// Holds a [`REFRESHING`] slot, and frees it however the refresh ends, a
/// panic included.
struct RefreshSlot(String);

impl RefreshSlot {
    fn claim(key: String) -> Option<Self> {
        let claimed = REFRESHING
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(key.clone());
        // Built only once the lock is released, and only when claimed: a slot
        // frees its key when dropped.
        claimed.then(|| Self(key))
    }
}

impl Drop for RefreshSlot {
    fn drop(&mut self) {
        REFRESHING
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&self.0);
    }
}

/// The verdict that applies to `session`'s user on `pds`, never probing
/// inline. A stale or missing one starts a background refresh, at most one
/// per PDS and user at a time; a missing one, or one past its maximum
/// staleness, answers [`Verdict::Unknown`] until a refresh lands.
///
/// The PDS-wide verdict and the user's own are both read. `Present` from
/// either shuts the path; otherwise `Absent` from either opens it.
pub(crate) async fn cached_verdict(
    state: &AppState,
    pds: &str,
    session: Option<ProbeSession>,
) -> Verdict {
    let did = session.as_ref().map_or(ANONYMOUS, |s| s.did.as_str());
    let (anonymous, own) = match read_verdicts(state, pds, did).await {
        Ok(found) => found,
        Err(e) => {
            tracing::warn!(pds, error = %e, "could not read a PDS's spaces verdict");
            return Verdict::Unknown;
        }
    };
    let assess = |found: &Option<(Verdict, String)>| match found {
        None => (Verdict::Unknown, true),
        Some((verdict, at)) => match age(at) {
            Some(age) if age < verdict.ttl() => (*verdict, false),
            Some(age) if age < verdict.ttl() * MAX_STALENESS_TTLS => (*verdict, true),
            _ => (Verdict::Unknown, true),
        },
    };
    let (anonymous, anonymous_stale) = assess(&anonymous);
    let (own, own_stale) = if did == ANONYMOUS {
        (Verdict::Unknown, false)
    } else {
        assess(&own)
    };

    let needs_refresh = anonymous_stale || (anonymous == Verdict::Unknown && own_stale);
    if needs_refresh
        && let Some(slot) = RefreshSlot::claim(format!("{}\u{1f}{did}", pds.trim_end_matches('/')))
    {
        let (state, pds) = (state.clone(), pds.to_string());
        tokio::spawn(async move {
            let _slot = slot;
            refresh_verdict(&state, &pds, session.as_ref()).await;
        });
    }

    if anonymous == Verdict::Present || own == Verdict::Present {
        Verdict::Present
    } else if anonymous == Verdict::Absent || own == Verdict::Absent {
        Verdict::Absent
    } else {
        Verdict::Unknown
    }
}

fn age(checked_at: &str) -> Option<Duration> {
    let checked = chrono::DateTime::parse_from_rfc3339(checked_at).ok()?;
    chrono::Utc::now()
        .signed_duration_since(checked.with_timezone(&chrono::Utc))
        .to_std()
        .ok()
}

type Found = Option<(Verdict, String)>;

/// The PDS-wide verdict and `did`'s own.
async fn read_verdicts(state: &AppState, pds: &str, did: &str) -> Result<(Found, Found), AppError> {
    let sql = adapt_sql(
        "SELECT did, verdict, checked_at FROM happyview_space_pds_verdicts \
         WHERE pds_endpoint = ? AND (did = ? OR did = ?)",
        state.db_backend,
    );
    let rows: Vec<(String, String, String)> = crate::db::query_as(&sql)
        .bind(pds.trim_end_matches('/'))
        .bind(ANONYMOUS)
        .bind(did)
        .fetch_all(&state.db)
        .await
        .map_err(|e| AppError::Internal(format!("failed to read a PDS verdict: {e}")))?;
    let mut anonymous = None;
    let mut own = None;
    for (row_did, verdict, at) in rows {
        let found = Some((Verdict::parse(&verdict), at));
        if row_did == ANONYMOUS {
            anonymous = found;
        } else {
            own = found;
        }
    }
    Ok((anonymous, own))
}

/// Store a verdict, stamped with when its probe started, unless one from a
/// later probe is already there: probes that finish out of order don't
/// replace a newer answer with an older one.
async fn write_verdict(
    state: &AppState,
    pds: &str,
    did: &str,
    verdict: Verdict,
    started: &str,
) -> Result<(), AppError> {
    let sql = adapt_sql(
        "INSERT INTO happyview_space_pds_verdicts (pds_endpoint, did, verdict, checked_at) VALUES (?, ?, ?, ?) \
         ON CONFLICT (pds_endpoint, did) DO UPDATE SET verdict = EXCLUDED.verdict, checked_at = EXCLUDED.checked_at \
         WHERE happyview_space_pds_verdicts.checked_at < EXCLUDED.checked_at",
        state.db_backend,
    );
    crate::db::query(&sql)
        .bind(pds.trim_end_matches('/'))
        .bind(did)
        .bind(verdict.as_str())
        .bind(started)
        .execute(&state.db)
        .await
        .map_err(|e| AppError::Internal(format!("failed to record a PDS verdict: {e}")))?;
    Ok(())
}

/// The PDS a DPoP session belongs to, as registration verified it.
pub async fn session_pds(
    state: &AppState,
    api_client_id: &str,
    dpop_key_id: &str,
) -> Result<Option<String>, AppError> {
    let sql = adapt_sql(
        "SELECT pds_url FROM happyview_dpop_sessions WHERE api_client_id = ? AND dpop_key_id = ?",
        state.db_backend,
    );
    let row: Option<(Option<String>,)> = crate::db::query_as(&sql)
        .bind(api_client_id)
        .bind(dpop_key_id)
        .fetch_optional(&state.db)
        .await
        .map_err(|e| AppError::Internal(format!("failed to read a session: {e}")))?;
    Ok(row.and_then(|(pds,)| pds))
}

/// Whether the caller's repo in `space` is held by HappyView in `polyfill`
/// mode. A `migrating` repo isn't: a migration only starts once the user's PDS
/// serves spaces, and from then on only a real grant counts.
///
/// `space` is the space the request resolved. `None` is only for a request
/// that names no one space (`unanchored`): creating a space, which has no repo
/// yet, or listing spaces. Anything else fails closed. An unanchored request
/// isn't checked repo by repo, so a listing also lists `migrating` repos; that
/// only matters for a user whose PDS verdict goes back to lacking spaces.
pub async fn repo_is_held_here(
    state: &AppState,
    did: &str,
    space: Option<&crate::spaces::types::Space>,
    unanchored: bool,
) -> Result<bool, AppError> {
    let Some(space) = space else {
        return Ok(unanchored);
    };
    let mut conn = state
        .db
        .acquire()
        .await
        .map_err(|e| AppError::Internal(format!("failed to acquire connection: {e}")))?;
    let mode = crate::spaces::db::read_repo_state(&mut conn, state.db_backend, &space.id, did)
        .await?
        .map(|r| r.host_mode)
        .unwrap_or_default();
    Ok(mode == HostMode::Polyfill)
}

/// The error code when this instance can't offer the permission set at all.
pub const CONSENT_UNAVAILABLE: &str = "SpaceConsentUnavailable";

/// The refusal a third-party app gets when the polyfill path would apply but
/// this instance can't name itself as the permission set's audience.
pub fn consent_unavailable() -> AppError {
    AppError::XrpcError {
        status: StatusCode::FORBIDDEN,
        code: CONSENT_UNAVAILABLE,
        message: "this app needs its user's consent for spaces HappyView holds for them, and \
                  this instance can't offer it: it has no DID an OAuth scope can name (a \
                  PUBLIC_URL with a port can't be one)"
            .into(),
    }
}

/// The refusal for a third-party app whose user hasn't consented: with the
/// scope to ask for, or [`consent_unavailable`] when there is none.
pub async fn consent_needed(state: &AppState) -> AppError {
    match include_scope(state).await {
        Some(include) => consent_required(&include),
        None => consent_unavailable(),
    }
}

/// The refusal a third-party app gets when the polyfill path would apply but
/// its user hasn't granted the permission set.
pub fn consent_required(include: &str) -> AppError {
    AppError::XrpcError {
        status: StatusCode::FORBIDDEN,
        code: CONSENT_REQUIRED,
        message: format!(
            "this app needs its user's consent for spaces HappyView holds for them: sign the \
             user in again with the scope `{include}`, alongside its space: scopes"
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const INSTANCE: &str = "did:web:hv.example.com";

    #[test]
    fn the_expanded_set_for_this_instance_grants_the_polyfill_path() {
        assert!(grants_polyfill(
            "atproto rpc:dev.happyview.space.polyfill?aud=did:web:hv.example.com%23happyview",
            INSTANCE
        ));
        assert!(grants_polyfill(
            "atproto rpc?lxm=dev.happyview.space.polyfill&lxm=com.example.x&aud=did:web:hv.example.com%23other",
            INSTANCE
        ));
    }

    #[test]
    fn nothing_else_grants_it() {
        for scope in [
            "atproto",
            "atproto transition:generic",
            // Another instance's consent.
            "atproto rpc:dev.happyview.space.polyfill?aud=did:web:other.example%23happyview",
            // A wildcard audience, which an include can't produce.
            "atproto rpc:dev.happyview.space.polyfill?aud=*",
            "atproto rpc:*?aud=did:web:hv.example.com%23happyview",
            // Unexpanded: a server returns it expanded.
            "atproto include:dev.happyview.polyfillSpaces?aud=did:web:hv.example.com%23happyview",
        ] {
            assert!(!grants_polyfill(scope, INSTANCE), "{scope}");
        }
    }

    /// The document as it is to be published, expanded as a server expands it
    /// for an include naming this instance, grants the path. Without an
    /// audience on the include it yields nothing, as `inheritAud` does.
    #[test]
    fn the_published_set_expands_to_the_grant() {
        let doc = builtin_permission_set(PERMISSION_SET).unwrap();
        assert_eq!(doc["id"], PERMISSION_SET);
        let set = happyview_scopes::LexPermissionSet {
            permissions: doc["defs"]["main"]["permissions"]
                .as_array()
                .unwrap()
                .iter()
                .filter_map(crate::oauth::client_auth::lex_permission)
                .collect(),
        };
        let expand = |scope: &str| -> Vec<String> {
            happyview_scopes::IncludeScope::parse(scope)
                .unwrap()
                .expand(&set)
                .into_iter()
                .map(|p| match p {
                    happyview_scopes::IncludedPermission::Rpc(p) => {
                        format!("rpc:{}?aud={}", p.lxm.join(","), p.aud)
                    }
                    other => panic!("unexpected permission {other:?}"),
                })
                .collect()
        };
        let expanded = expand(&format!(
            "include:{PERMISSION_SET}?aud=did:web:hv.example.com%23happyview"
        ));
        assert_eq!(expanded.len(), 1, "{expanded:?}");
        assert!(grants_polyfill(
            &format!("atproto {}", expanded[0]),
            INSTANCE
        ));
        assert!(expand(&format!("include:{PERMISSION_SET}")).is_empty());
    }

    #[test]
    fn only_an_exact_missing_method_answer_says_absent() {
        let not_implemented =
            br#"{"error":"MethodNotImplemented","message":"Method not implemented"}"#;
        assert!(says_absent(501, not_implemented));
        assert!(says_absent(400, not_implemented));
        assert!(says_absent(
            400,
            br#"{"error":"InvalidRequest","message":"No service configured for com.atproto.space.listSpaces"}"#
        ));
        // The status has to be one a missing method answers with.
        assert!(!says_absent(401, not_implemented));
        assert!(!says_absent(503, not_implemented));
        // A bare status, or the words anywhere but where they belong, isn't one.
        assert!(!says_absent(501, b""));
        assert!(!says_absent(404, b"not found"));
        assert!(!says_absent(
            400,
            br#"{"error":"InvalidRequest","message":"MethodNotImplemented"}"#
        ));
        assert!(!says_absent(
            400,
            br#"{"error":"InvalidRequest","message":"No service configured for app.bsky.feed.getTimeline"}"#
        ));
    }

    async fn state() -> AppState {
        crate::test_support::test_state_with_pool(crate::test_support::migrated_memory_pool().await)
    }

    fn not_implemented() -> wiremock::ResponseTemplate {
        wiremock::ResponseTemplate::new(501).set_body_json(serde_json::json!({
            "error": "MethodNotImplemented",
            "message": "Method not implemented",
        }))
    }

    async fn pds_answering(answer: wiremock::ResponseTemplate) -> wiremock::MockServer {
        let server = wiremock::MockServer::start().await;
        wiremock::Mock::given(wiremock::matchers::any())
            .respond_with(answer)
            .mount(&server)
            .await;
        server
    }

    #[tokio::test]
    async fn a_pds_answering_that_the_methods_are_missing_is_absent() {
        let state = state().await;
        let pds = pds_answering(not_implemented()).await;
        assert_eq!(
            refresh_verdict(&state, &pds.uri(), None).await,
            Verdict::Absent
        );
    }

    /// A blanket `401` says nothing, so the path stays shut.
    #[tokio::test]
    async fn a_pds_answering_everything_alike_is_unknown() {
        let state = state().await;
        let pds = pds_answering(wiremock::ResponseTemplate::new(401)).await;
        assert_eq!(
            refresh_verdict(&state, &pds.uri(), None).await,
            Verdict::Unknown
        );
    }

    /// A PDS that can't be reached is unknown, not absent.
    #[tokio::test]
    async fn an_unreachable_pds_is_unknown() {
        let state = state().await;
        assert_eq!(
            refresh_verdict(&state, "http://127.0.0.1:1", None).await,
            Verdict::Unknown
        );
    }

    async fn stamp(state: &AppState, pds: &str, did: &str, verdict: Verdict, age: Duration) {
        let at = (chrono::Utc::now() - chrono::Duration::from_std(age).unwrap()).to_rfc3339();
        crate::db::query(&adapt_sql(
            "DELETE FROM happyview_space_pds_verdicts WHERE pds_endpoint = ? AND did = ?",
            state.db_backend,
        ))
        .bind(pds)
        .bind(did)
        .execute(&state.db)
        .await
        .unwrap();
        write_verdict(state, pds, did, verdict, &at).await.unwrap();
    }

    async fn stored(state: &AppState, pds: &str, did: &str) -> Option<Verdict> {
        let row: Option<(String,)> = crate::db::query_as(&adapt_sql(
            "SELECT verdict FROM happyview_space_pds_verdicts WHERE pds_endpoint = ? AND did = ?",
            state.db_backend,
        ))
        .bind(pds.trim_end_matches('/'))
        .bind(did)
        .fetch_optional(&state.db)
        .await
        .unwrap();
        row.map(|(v,)| Verdict::parse(&v))
    }

    /// Wait for a background refresh to land, or give up.
    async fn until_stored(state: &AppState, pds: &str, did: &str, want: Verdict) -> bool {
        for _ in 0..100 {
            if stored(state, pds, did).await == Some(want) {
                return true;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        false
    }

    /// The cache never probes inline: with nothing recorded the answer is
    /// unknown, and the background refresh it starts lands the real verdict.
    #[tokio::test]
    async fn a_missing_verdict_is_unknown_until_the_refresh_lands() {
        let state = state().await;
        let pds = pds_answering(not_implemented()).await;
        assert_eq!(
            cached_verdict(&state, &pds.uri(), None).await,
            Verdict::Unknown
        );
        assert!(until_stored(&state, &pds.uri(), ANONYMOUS, Verdict::Absent).await);
        assert_eq!(
            cached_verdict(&state, &pds.uri(), None).await,
            Verdict::Absent
        );
    }

    /// A stale verdict is still served while it is refreshed, up to twice its
    /// TTL; past that it reads as unknown.
    #[tokio::test]
    async fn a_stale_verdict_is_served_until_its_maximum_staleness() {
        let state = state().await;
        // Nothing answers here, so the refresh it starts can't change the row
        // before the read.
        let pds = "http://127.0.0.1:1";
        let hour = Duration::from_secs(60 * 60);
        stamp(
            &state,
            pds,
            ANONYMOUS,
            Verdict::Absent,
            hour + Duration::from_secs(60),
        )
        .await;
        assert_eq!(cached_verdict(&state, pds, None).await, Verdict::Absent);
        stamp(
            &state,
            pds,
            ANONYMOUS,
            Verdict::Absent,
            hour * 2 + Duration::from_secs(60),
        )
        .await;
        assert_eq!(cached_verdict(&state, pds, None).await, Verdict::Unknown);
    }

    /// Requests that arrive while a refresh is in flight don't start another.
    #[tokio::test]
    async fn concurrent_requests_start_one_refresh() {
        let state = state().await;
        let server = pds_answering(not_implemented().set_delay(Duration::from_millis(100))).await;
        let pds = server.uri();
        // Requests arriving while a refresh is in flight. The in-memory test
        // database has one connection, so they're made one after another,
        // well inside the refresh's delayed answers.
        for _ in 0..8 {
            assert_eq!(cached_verdict(&state, &pds, None).await, Verdict::Unknown);
        }
        assert!(until_stored(&state, &pds, ANONYMOUS, Verdict::Absent).await);
        // One refresh asks for the method list once.
        let described = server
            .received_requests()
            .await
            .unwrap_or_default()
            .iter()
            .filter(|r| r.url.path().ends_with("community.lexicon.service.describe"))
            .count();
        assert_eq!(described, 1);
    }

    /// A refresh that ends early (here, by panicking) frees its slot, so the
    /// next stale read can start another.
    #[tokio::test]
    async fn a_failed_refresh_frees_its_slot() {
        let key = "http://example.invalid\u{1f}".to_string();
        let handle = tokio::spawn({
            let key = key.clone();
            async move {
                let _slot = RefreshSlot::claim(key).expect("free");
                panic!("refresh failed");
            }
        });
        assert!(handle.await.is_err());
        assert!(RefreshSlot::claim(key).is_some(), "the slot was freed");
    }

    /// An older probe that finishes last doesn't replace a newer verdict.
    #[tokio::test]
    async fn an_older_probe_never_replaces_a_newer_verdict() {
        let state = state().await;
        let pds = "https://pds.example";
        let now = crate::db::now_rfc3339();
        let earlier = (chrono::Utc::now() - chrono::Duration::seconds(30)).to_rfc3339();
        write_verdict(&state, pds, ANONYMOUS, Verdict::Present, &now)
            .await
            .unwrap();
        write_verdict(&state, pds, ANONYMOUS, Verdict::Absent, &earlier)
            .await
            .unwrap();
        assert_eq!(stored(&state, pds, ANONYMOUS).await, Some(Verdict::Present));
    }

    /// One user's signed-in answer applies to that user only.
    #[tokio::test]
    async fn a_signed_in_absent_is_that_users_alone() {
        let state = state().await;
        let pds = "https://pds.example";
        stamp(&state, pds, ANONYMOUS, Verdict::Unknown, Duration::ZERO).await;
        stamp(
            &state,
            pds,
            "did:plc:alice",
            Verdict::Absent,
            Duration::ZERO,
        )
        .await;
        let session = |did: &str| ProbeSession {
            did: did.into(),
            api_client_id: "c".into(),
            dpop_key_id: "k".into(),
        };
        assert_eq!(
            cached_verdict(&state, pds, Some(session("did:plc:alice"))).await,
            Verdict::Absent
        );
        assert_eq!(
            cached_verdict(&state, pds, Some(session("did:plc:bob"))).await,
            Verdict::Unknown
        );
        assert_eq!(cached_verdict(&state, pds, None).await, Verdict::Unknown);
    }

    /// A `PUBLIC_URL` with a port gives a `did:web` no scope can name, so the
    /// instance can't offer the permission set and says so.
    #[tokio::test]
    async fn an_instance_that_cant_be_named_offers_no_include() {
        let mut state = state().await;
        state.config.public_url = "https://hv.example.com:8443".into();
        assert_eq!(include_scope(&state).await, None);
        let AppError::XrpcError { code, .. } = consent_needed(&state).await else {
            panic!("not an XRPC error");
        };
        assert_eq!(code, CONSENT_UNAVAILABLE);

        state.config.public_url = "https://hv.example.com".into();
        assert_eq!(
            include_scope(&state).await.as_deref(),
            Some("include:dev.happyview.polyfillSpaces?aud=did%3Aweb%3Ahv.example.com%23happyview")
        );
    }
}
