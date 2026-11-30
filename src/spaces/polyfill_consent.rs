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

/// What an answer to a spaces method says about the PDS. A PDS that has no
/// such method says so: `501 MethodNotImplemented` from the reference, `404`,
/// or the reference's `No service configured for <nsid>` when it tried to
/// route the call elsewhere.
fn says_absent(status: u16, body: &str) -> bool {
    status == 501
        || status == 404
        || body.contains("MethodNotImplemented")
        || body.contains("Method not implemented")
        || body.contains("No service configured")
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
        let body = crate::http_retry::read_limited(resp, 4096)
            .await
            .map(|b| String::from_utf8_lossy(&b).into_owned())
            .unwrap_or_default();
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

/// Ask the PDS as the user, through the session: a PDS that answers every
/// anonymous call with `401` answers a signed-in one with what it has.
async fn probe_signed_in(state: &AppState, did: &str, auth: &crate::repo::PdsAuth) -> Verdict {
    let resp = match tokio::time::timeout(
        PROBE_TIMEOUT,
        auth.get_with_headers(state, did, "com.atproto.space.listSpaces", "", &[]),
    )
    .await
    {
        Ok(Ok(resp)) => resp,
        _ => return Verdict::Unknown,
    };
    let status = resp.status().as_u16();
    let body = crate::http_retry::read_limited(resp, 4096)
        .await
        .map(|b| String::from_utf8_lossy(&b).into_owned())
        .unwrap_or_default();
    if (200..300).contains(&status) {
        Verdict::Present
    } else if says_absent(status, &body) {
        Verdict::Absent
    } else {
        Verdict::Unknown
    }
}

/// How long one probe request may take.
const PROBE_TIMEOUT: Duration = Duration::from_secs(5);

/// Probe a PDS now and remember the verdict: anonymously, then, when that
/// says nothing and a session is at hand, as the user.
pub(crate) async fn refresh_verdict(
    state: &AppState,
    pds: &str,
    session: Option<(&str, &crate::repo::PdsAuth)>,
) -> Verdict {
    let mut verdict = probe_anonymously(state, pds).await;
    if verdict == Verdict::Unknown
        && let Some((did, auth)) = session
    {
        verdict = probe_signed_in(state, did, auth).await;
    }
    if let Err(e) = write_verdict(state, pds, verdict).await {
        tracing::warn!(pds, error = %e, "could not record a PDS's spaces verdict");
    }
    verdict
}

/// PDSes being probed in the background, so concurrent requests start one
/// probe rather than one each.
static REFRESHING: std::sync::LazyLock<std::sync::Mutex<std::collections::HashSet<String>>> =
    std::sync::LazyLock::new(Default::default);

/// The last verdict for a PDS, never probing inline. A stale or missing one
/// starts a background refresh, at most one per PDS at a time; a missing one
/// answers [`Verdict::Unknown`] until it lands.
pub(crate) async fn cached_verdict(
    state: &AppState,
    pds: &str,
    session: Option<(String, crate::repo::PdsAuth)>,
) -> Verdict {
    let cached = match read_verdict(state, pds).await {
        Ok(cached) => cached,
        Err(e) => {
            tracing::warn!(pds, error = %e, "could not read a PDS's spaces verdict");
            return Verdict::Unknown;
        }
    };
    let stale = cached
        .as_ref()
        .is_none_or(|(verdict, checked_at)| !is_fresh(*verdict, checked_at));
    if stale {
        let first = REFRESHING
            .lock()
            .map(|mut set| set.insert(pds.to_string()))
            .unwrap_or(false);
        if first {
            let (state, pds) = (state.clone(), pds.to_string());
            tokio::spawn(async move {
                let session = session.as_ref().map(|(did, auth)| (did.as_str(), auth));
                refresh_verdict(&state, &pds, session).await;
                if let Ok(mut set) = REFRESHING.lock() {
                    set.remove(&pds);
                }
            });
        }
    }
    cached.map_or(Verdict::Unknown, |(verdict, _)| verdict)
}

fn is_fresh(verdict: Verdict, checked_at: &str) -> bool {
    chrono::DateTime::parse_from_rfc3339(checked_at)
        .ok()
        .and_then(|t| {
            chrono::Utc::now()
                .signed_duration_since(t.with_timezone(&chrono::Utc))
                .to_std()
                .ok()
        })
        .is_some_and(|age| age < verdict.ttl())
}

async fn read_verdict(state: &AppState, pds: &str) -> Result<Option<(Verdict, String)>, AppError> {
    let sql = adapt_sql(
        "SELECT verdict, checked_at FROM happyview_space_pds_verdicts WHERE pds_endpoint = ?",
        state.db_backend,
    );
    let row: Option<(String, String)> = crate::db::query_as(&sql)
        .bind(pds.trim_end_matches('/'))
        .fetch_optional(&state.db)
        .await
        .map_err(|e| AppError::Internal(format!("failed to read a PDS verdict: {e}")))?;
    Ok(row.map(|(v, at)| (Verdict::parse(&v), at)))
}

async fn write_verdict(state: &AppState, pds: &str, verdict: Verdict) -> Result<(), AppError> {
    let sql = adapt_sql(
        "INSERT INTO happyview_space_pds_verdicts (pds_endpoint, verdict, checked_at) VALUES (?, ?, ?) \
         ON CONFLICT (pds_endpoint) DO UPDATE SET verdict = EXCLUDED.verdict, checked_at = EXCLUDED.checked_at",
        state.db_backend,
    );
    crate::db::query(&sql)
        .bind(pds.trim_end_matches('/'))
        .bind(verdict.as_str())
        .bind(crate::db::now_rfc3339())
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
/// `space` is the space the request resolved. `None` is only for creating a
/// space, which has no repo yet; anything else fails closed.
pub async fn repo_is_held_here(
    state: &AppState,
    did: &str,
    space: Option<&crate::spaces::types::Space>,
    creating: bool,
) -> Result<bool, AppError> {
    let Some(space) = space else {
        return Ok(creating);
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
    fn only_a_missing_method_says_absent() {
        assert!(says_absent(501, ""));
        assert!(says_absent(404, ""));
        assert!(says_absent(
            400,
            r#"{"error":"InvalidRequest","message":"No service configured for com.atproto.space.listSpaces"}"#
        ));
        assert!(!says_absent(401, r#"{"error":"AuthMissing"}"#));
        assert!(!says_absent(
            400,
            r#"{"error":"InvalidRequest","message":"missing space"}"#
        ));
        assert!(!says_absent(503, ""));
    }

    async fn state() -> AppState {
        crate::test_support::test_state_with_pool(crate::test_support::migrated_memory_pool().await)
    }

    async fn pds_answering(status: u16) -> wiremock::MockServer {
        let server = wiremock::MockServer::start().await;
        wiremock::Mock::given(wiremock::matchers::any())
            .respond_with(wiremock::ResponseTemplate::new(status))
            .mount(&server)
            .await;
        server
    }

    #[tokio::test]
    async fn a_pds_answering_that_the_methods_are_missing_is_absent() {
        let state = state().await;
        let pds = pds_answering(501).await;
        assert_eq!(
            refresh_verdict(&state, &pds.uri(), None).await,
            Verdict::Absent
        );
    }

    /// A blanket `401` says nothing, so the path stays shut.
    #[tokio::test]
    async fn a_pds_answering_everything_alike_is_unknown() {
        let state = state().await;
        let pds = pds_answering(401).await;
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

    /// The cache never probes inline: with nothing recorded the answer is
    /// unknown, and a recorded verdict is what's served.
    #[tokio::test]
    async fn a_verdict_is_served_from_the_cache() {
        let state = state().await;
        let pds = pds_answering(501).await;
        assert_eq!(
            cached_verdict(&state, "http://127.0.0.1:1", None).await,
            Verdict::Unknown
        );
        refresh_verdict(&state, &pds.uri(), None).await;
        assert_eq!(
            cached_verdict(&state, &pds.uri(), None).await,
            Verdict::Absent
        );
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
