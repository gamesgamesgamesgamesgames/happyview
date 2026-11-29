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
/// service identity's DID, or the `did:web` of `PUBLIC_URL` on an instance
/// whose identity isn't exposed.
pub async fn instance_did(state: &AppState) -> Option<String> {
    if let Ok(did) = crate::auth::service_auth::instance_did(
        &state.db,
        state.db_backend,
        &state.config.public_url,
    )
    .await
    {
        return Some(did);
    }
    let host = state
        .config
        .public_url
        .trim()
        .trim_end_matches('/')
        .rsplit("://")
        .next()
        .filter(|h| !h.is_empty())?
        .to_string();
    Some(format!("did:web:{}", host.replace(':', "%3A")))
}

/// The scope an app adds to its sign-in to ask for the polyfill path on this
/// instance.
pub async fn include_scope(state: &AppState) -> String {
    match instance_did(state).await {
        // The audience is one percent-encoded value: a did:web for a host
        // with a port already holds a `%3A`, which must survive decoding.
        Some(did) => format!(
            "include:{PERMISSION_SET}?aud={}",
            urlencoding::encode(&format!("{did}#happyview"))
        ),
        None => format!("include:{PERMISSION_SET}"),
    }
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

/// Whether the PDS at `pds` lacks spaces support, as HappyView's detection
/// last saw it. An unreachable PDS reads as lacking it, as detection does.
pub async fn pds_lacks_spaces(state: &AppState, pds: &str) -> bool {
    match crate::spaces::pds_support::get_support(state, pds, false).await {
        Ok(support) => !support.supported,
        Err(e) => {
            tracing::warn!(pds, error = %e, "could not check a PDS's spaces support");
            false
        }
    }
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

/// Whether the caller's repo in the space at (`space_type`, `authority`,
/// `skey`) is held by HappyView: `polyfill` or `migrating`. A space not yet
/// created, or one the caller has never written to, starts with its repo
/// here.
pub async fn repo_is_held_here(
    state: &AppState,
    did: &str,
    space_type: &str,
    authority: &str,
    skey: &str,
) -> Result<bool, AppError> {
    let Some(space) = crate::spaces::db::get_space_by_address(
        &state.db,
        state.db_backend,
        authority,
        space_type,
        skey,
    )
    .await?
    else {
        return Ok(true);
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
    Ok(mode != HostMode::Native)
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
}
