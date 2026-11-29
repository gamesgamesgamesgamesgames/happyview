//! Forwarding `space.*` calls for spaces HappyView doesn't host.
//!
//! In Proposal 0016, the methods a client calls about its own data (records,
//! blobs, the delegation token, and managing a space it is the authority of)
//! are "implemented by PDS": the caller's own PDS, over OAuth. A personal space
//! (`com.atproto.personalspace.policy`) is anchored on the user's own DID, so
//! its host is the user's PDS and every record in it is in the user's own repo
//! there.
//!
//! HappyView serves these methods for the spaces it hosts. For any other space
//! it used to answer `Space not found`. Now an authenticated call is sent to
//! the caller's own PDS as the caller, the way an unrecognised method is. What
//! is not forwarded:
//!
//! - space-host and syncer methods (`authorizeSpaceSync`, `listWriters`, the
//!   notifications), which belong to the space authority's `#atproto_pds` and
//!   are never the caller's PDS's to answer for someone else's space;
//! - calls not signed in through an app's DPoP session: a space credential,
//!   which the spec has clients present to the repo's or the authority's host
//!   directly; an anonymous call, which has no PDS to go to; and a dashboard
//!   cookie, which HappyView may hold no PDS session for. These are answered
//!   as before, with `SpaceNotFound`;
//! - methods with no `space` (`createSpace`, `listSpaces`), which HappyView
//!   answers itself.

use axum::body::Body;
use axum::extract::{FromRequestParts, Request, State};
use axum::http::{Method, StatusCode};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};

use crate::AppState;
use crate::auth::XrpcClaims;
use crate::error::AppError;
use crate::spaces::{SpaceUri, db};

/// The largest body buffered to read its `space` before forwarding. A space
/// write carries records, not blobs, and `applyWrites` takes at most 200 of
/// them.
const MAX_BODY: usize = 16 * 1024 * 1024;

/// The method a call is forwarded as, or `None` when it is never forwarded.
///
/// HappyView's own `dev.happyview.space.*` names are forwarded under the
/// protocol names they stand for, since a PDS knows only those.
pub fn forwarded_method(nsid: &str) -> Option<String> {
    const SPACE: &[&str] = &[
        // Repo reads, on the repo's account's own PDS.
        "getRecord",
        "listRecords",
        "getBlob",
        "listBlobs",
        "getLatestCommit",
        "getRepoState",
        "getRepo",
        "listRepoOps",
        // Writes, on the author's own PDS.
        "createRecord",
        "putRecord",
        "deleteRecord",
        "applyWrites",
        "clearRecords",
        // The user's PDS mints the token they take to the space host.
        "getDelegationToken",
        // Managing a space, on the authority's own PDS.
        "getSpace",
        "updateSpace",
        "deleteSpace",
        "removeWriter",
        "exportSpaceMeta",
        "importSpaceMeta",
        "importRepo",
    ];
    const MEMBERSPACE: &[&str] = &[
        "putMembers",
        "removeMembers",
        "listMembers",
        "putMember",
        "removeMember",
    ];
    const SIMPLESPACE: &[&str] = &[
        "getSpace",
        "updateSpace",
        "deleteSpace",
        "listMembers",
        "putMember",
        "addMember",
        "removeMember",
    ];

    if let Some(name) = nsid.strip_prefix("com.atproto.space.") {
        return SPACE.contains(&name).then(|| nsid.to_string());
    }
    if let Some(name) = nsid.strip_prefix("com.atproto.memberspace.") {
        return MEMBERSPACE.contains(&name).then(|| nsid.to_string());
    }
    if let Some(name) = nsid.strip_prefix("com.atproto.simplespace.") {
        return SIMPLESPACE.contains(&name).then(|| nsid.to_string());
    }
    match nsid.strip_prefix("dev.happyview.space.")? {
        "getMemberGrant" => Some("com.atproto.space.getDelegationToken".into()),
        name @ ("getRecord" | "listRecords" | "createRecord" | "putRecord" | "deleteRecord"
        | "applyWrites" | "getBlob") => Some(format!("com.atproto.space.{name}")),
        _ => None,
    }
}

/// The `space` a query names.
fn space_from_query(query: &str) -> Option<String> {
    url::form_urlencoded::parse(query.as_bytes())
        .find(|(k, _)| k == "space")
        .map(|(_, v)| v.into_owned())
}

/// The `space` a JSON body names.
fn space_from_body(body: &[u8]) -> Option<String> {
    serde_json::from_slice::<serde_json::Value>(body)
        .ok()?
        .get("space")?
        .as_str()
        .map(str::to_string)
}

/// Whether HappyView hosts the space `space` names. A value that isn't a
/// space URI reads as hosted, so the handler answers it as it always has.
///
/// A space addressed under its creator's DID counts too, as simplespace routes
/// resolve it, so whichever route it arrives on its handler answers.
async fn hosts(state: &AppState, space: &str) -> Result<bool, AppError> {
    let Ok(uri) = SpaceUri::parse(space) else {
        return Ok(true);
    };
    if db::get_space_by_address(
        &state.db,
        state.db_backend,
        &uri.did,
        &uri.type_nsid,
        &uri.skey,
    )
    .await?
    .is_some()
    {
        return Ok(true);
    }
    Ok(
        db::list_spaces_by_owner(&state.db, state.db_backend, &uri.did)
            .await?
            .iter()
            .any(|s| s.type_nsid == uri.type_nsid && s.skey == uri.skey),
    )
}

/// Whether the call is signed in through an app's DPoP session, the only kind
/// HappyView holds a PDS session for whatever the account. A dashboard cookie
/// or a space credential is answered by the handler as before.
fn is_dpop(parts: &axum::http::request::Parts) -> bool {
    parts
        .headers
        .get(axum::http::header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|v| v.starts_with("DPoP "))
}

fn not_hosted(message: String) -> Response {
    AppError::XrpcError {
        status: StatusCode::NOT_FOUND,
        code: "SpaceNotFound",
        message,
    }
    .into_response()
}

/// Send a `space.*` call naming a space HappyView doesn't host to the caller's
/// own PDS. Every other call goes on to its handler unchanged.
pub async fn forward_unhosted(
    State(state): State<AppState>,
    request: Request,
    next: Next,
) -> Response {
    match forward_unhosted_inner(&state, request, next).await {
        Ok(response) => response,
        Err(err) => err.into_response(),
    }
}

async fn forward_unhosted_inner(
    state: &AppState,
    request: Request,
    next: Next,
) -> Result<Response, AppError> {
    let Some(nsid) = request.uri().path().strip_prefix("/xrpc/") else {
        return Ok(next.run(request).await);
    };
    let Some(method) = forwarded_method(nsid) else {
        return Ok(next.run(request).await);
    };

    let (mut parts, body) = request.into_parts();
    let raw_query = parts.uri.query().unwrap_or("").to_string();
    let is_query = parts.method == Method::GET;

    let (space, bytes) = if is_query {
        (space_from_query(&raw_query), None)
    } else {
        let bytes = axum::body::to_bytes(body, MAX_BODY)
            .await
            .map_err(|e| AppError::BadRequest(format!("could not read the request body: {e}")))?;
        (space_from_body(&bytes), Some(bytes))
    };
    let pass_on = |parts, bytes: Option<axum::body::Bytes>| {
        Request::from_parts(parts, bytes.map(Body::from).unwrap_or_else(Body::empty))
    };

    let Some(space) = space else {
        return Ok(next.run(pass_on(parts, bytes)).await);
    };
    if !is_dpop(&parts) || hosts(state, &space).await? {
        return Ok(next.run(pass_on(parts, bytes)).await);
    }

    // Only now is the caller authenticated: the handler that would otherwise
    // do it isn't run, so a DPoP proof is checked once.
    let claims = XrpcClaims::from_request_parts(&mut parts, state).await?;
    let Some(identity) = claims.identity else {
        return Ok(not_hosted(format!(
            "HappyView doesn't host {space}. Call the space's host directly."
        )));
    };

    let proxy_config = state.proxy_config.load();
    if !proxy_config.allows(&method) {
        return Err(AppError::Forbidden(format!(
            "HappyView doesn't host {space}, and this instance's proxy policy doesn't \
             allow forwarding {method} to your PDS"
        )));
    }

    tracing::debug!(
        %method,
        did = %identity.did(),
        %space,
        "forwarding a call for a space HappyView doesn't host to the caller's PDS"
    );

    match bytes {
        None => {
            crate::xrpc::forward_query_to_caller_pds(state, &identity, &method, &raw_query, &parts)
                .await
        }
        Some(bytes) => {
            let json: serde_json::Value = serde_json::from_slice(&bytes)
                .map_err(|e| AppError::BadRequest(format!("invalid JSON body: {e}")))?;
            crate::xrpc::forward_to_caller_pds(state, &identity, &method, &json, &parts).await
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn methods_implemented_by_the_users_pds_are_forwarded_under_their_own_names() {
        for nsid in [
            "com.atproto.space.getRecord",
            "com.atproto.space.listRecords",
            "com.atproto.space.getBlob",
            "com.atproto.space.listBlobs",
            "com.atproto.space.getLatestCommit",
            "com.atproto.space.getRepoState",
            "com.atproto.space.getRepo",
            "com.atproto.space.listRepoOps",
            "com.atproto.space.createRecord",
            "com.atproto.space.putRecord",
            "com.atproto.space.deleteRecord",
            "com.atproto.space.applyWrites",
            "com.atproto.space.clearRecords",
            "com.atproto.space.getDelegationToken",
            "com.atproto.space.getSpace",
            "com.atproto.space.updateSpace",
            "com.atproto.space.deleteSpace",
            "com.atproto.memberspace.putMembers",
            "com.atproto.memberspace.putMember",
            "com.atproto.simplespace.getSpace",
            "com.atproto.simplespace.addMember",
        ] {
            assert_eq!(forwarded_method(nsid).as_deref(), Some(nsid), "{nsid}");
        }
    }

    #[test]
    fn host_syncer_and_local_methods_are_never_forwarded() {
        for nsid in [
            "com.atproto.space.authorizeSpaceSync",
            "com.atproto.space.getSpaceCredential",
            "com.atproto.space.listWriters",
            "com.atproto.space.listRepos",
            "com.atproto.space.notifyRepoUpdate",
            "com.atproto.space.notifyWrite",
            "com.atproto.space.notifySpaceDeleted",
            "com.atproto.space.notifyCredentialsRevoked",
            "com.atproto.space.registerNotify",
            "com.atproto.space.unregisterNotify",
            "com.atproto.space.createSpace",
            "com.atproto.space.listSpaces",
            "com.atproto.simplespace.createSpace",
            "dev.happyview.space.createInvite",
            "dev.happyview.space.listSpaces",
            "app.bsky.feed.getTimeline",
        ] {
            assert_eq!(forwarded_method(nsid), None, "{nsid}");
        }
    }

    #[test]
    fn happyviews_own_names_are_forwarded_as_the_protocol_methods_they_stand_for() {
        assert_eq!(
            forwarded_method("dev.happyview.space.getMemberGrant").as_deref(),
            Some("com.atproto.space.getDelegationToken")
        );
        assert_eq!(
            forwarded_method("dev.happyview.space.getBlob").as_deref(),
            Some("com.atproto.space.getBlob")
        );
        assert_eq!(
            forwarded_method("dev.happyview.space.applyWrites").as_deref(),
            Some("com.atproto.space.applyWrites")
        );
    }

    #[test]
    fn the_space_is_read_from_the_query_or_the_body() {
        assert_eq!(
            space_from_query(
                "repo=did%3Aplc%3Aa&space=at%3Aspace%2Fdid%3Aplc%3Aa%2Fcom.example.t%2Fself"
            )
            .as_deref(),
            Some("at:space/did:plc:a/com.example.t/self")
        );
        assert_eq!(space_from_query("repo=did%3Aplc%3Aa"), None);
        assert_eq!(
            space_from_body(br#"{"space":"at:space/did:plc:a/com.example.t/self","x":1}"#)
                .as_deref(),
            Some("at:space/did:plc:a/com.example.t/self")
        );
        assert_eq!(space_from_body(b"not json"), None);
    }
}
