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

/// The largest body buffered to read its `space` before forwarding: axum's
/// default body limit. A space write carries records, not blobs; the
/// reference PDS takes a record body of at most 1,000,000 bytes.
const MAX_BODY: usize = 2 * 1024 * 1024;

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
        // `addMember` is the earlier name of `putMember`, which a host on
        // that generation serves.
        if name == "addMember" {
            return Some("com.atproto.simplespace.putMember".into());
        }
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
fn space_from_body(body: &serde_json::Value) -> Option<String> {
    body.get("space")?.as_str().map(str::to_string)
}

/// `query` with `space` set to `space`, and `repo` to `caller` when it names
/// none: a `getBlob` from before the lexicons named the repo means the
/// caller's own, which is the only one their PDS serves them.
fn with_space_in_query(query: &str, space: &str, caller: Option<&str>) -> String {
    let mut pairs: Vec<(String, String)> = url::form_urlencoded::parse(query.as_bytes())
        .map(|(k, v)| {
            if k == "space" {
                (k.into_owned(), space.to_string())
            } else {
                (k.into_owned(), v.into_owned())
            }
        })
        .collect();
    if let Some(caller) = caller
        && !pairs.iter().any(|(k, _)| k == "repo")
    {
        pairs.push(("repo".into(), caller.to_string()));
    }
    url::form_urlencoded::Serializer::new(String::new())
        .extend_pairs(pairs)
        .finish()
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
fn is_dpop_header(headers: &axum::http::HeaderMap) -> bool {
    headers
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
    // Only a DPoP caller is forwarded, so nothing else is read here.
    if !is_dpop_header(request.headers()) {
        return Ok(next.run(request).await);
    }

    let (mut parts, body) = request.into_parts();
    let raw_query = parts.uri.query().unwrap_or("").to_string();
    let is_query = parts.method == Method::GET;

    let (space, json, bytes) = if is_query {
        (space_from_query(&raw_query), None, None)
    } else {
        let bytes = axum::body::to_bytes(body, MAX_BODY)
            .await
            .map_err(|_| too_large())?;
        let json = serde_json::from_slice::<serde_json::Value>(&bytes).ok();
        (json.as_ref().and_then(space_from_body), json, Some(bytes))
    };
    let pass_on = |parts, bytes: Option<axum::body::Bytes>| {
        Request::from_parts(parts, bytes.map(Body::from).unwrap_or_else(Body::empty))
    };

    let Some(space) = space else {
        return Ok(next.run(pass_on(parts, bytes)).await);
    };
    if hosts(state, &space).await? {
        return Ok(next.run(pass_on(parts, bytes)).await);
    }

    // The caller as the rate-limit middleware resolved it: the handler that
    // would otherwise do it isn't run, and a DPoP proof is checked once.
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

    let caller = identity.did().to_string();
    let fill_repo = method == "com.atproto.space.getBlob";
    // The caller's PDS may take the space in either URI form, whichever the
    // call used: `at:space/` is sent first, and the `at://` form once if the
    // PDS refuses that as malformed, as HappyView's own calls to PDSes do.
    // The PDS's answer to the last attempt is passed back as it is.
    let send = |form: crate::spaces::UriForm| {
        let space = form.write(&space);
        let json = json.clone();
        let (parts, identity, method, caller, raw_query) =
            (&parts, &identity, &method, &caller, &raw_query);
        async move {
            match json {
                None => {
                    let query = with_space_in_query(
                        raw_query,
                        &space,
                        fill_repo.then_some(caller.as_str()),
                    );
                    crate::xrpc::forward_query_to_caller_pds(state, identity, method, &query, parts)
                        .await
                }
                Some(mut json) => {
                    json["space"] = serde_json::Value::String(space);
                    crate::xrpc::forward_to_caller_pds(state, identity, method, &json, parts).await
                }
            }
        }
    };
    match send(crate::spaces::UriForm::AtSpace).await {
        Err(AppError::PdsError(status, body))
            if status == StatusCode::BAD_REQUEST && refuses_the_form(&body) =>
        {
            send(crate::spaces::UriForm::Legacy).await
        }
        other => other,
    }
}

/// Whether a PDS's 400 refuses the space URI's form, as
/// `pds_support::refuses_space_uri_form` reads one.
fn refuses_the_form(body: &[u8]) -> bool {
    crate::spaces::pds_support::refuses_space_uri_form(&AppError::Internal(
        String::from_utf8_lossy(body).into_owned(),
    ))
}

fn too_large() -> AppError {
    AppError::XrpcError {
        status: StatusCode::PAYLOAD_TOO_LARGE,
        code: "PayloadTooLarge",
        message: format!("request entity too large: at most {MAX_BODY} bytes"),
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
    fn simplespace_add_member_goes_as_put_member() {
        assert_eq!(
            forwarded_method("com.atproto.simplespace.addMember").as_deref(),
            Some("com.atproto.simplespace.putMember")
        );
    }

    #[test]
    fn the_query_gets_the_space_form_and_a_missing_repo() {
        let q = with_space_in_query(
            "space=at%3A%2F%2Fx&cid=bafk&cid=bafk2",
            "at:space/x",
            Some("did:plc:me"),
        );
        let pairs: Vec<(String, String)> = url::form_urlencoded::parse(q.as_bytes())
            .into_owned()
            .collect();
        assert_eq!(
            pairs,
            vec![
                ("space".into(), "at:space/x".into()),
                ("cid".into(), "bafk".into()),
                ("cid".into(), "bafk2".into()),
                ("repo".into(), "did:plc:me".into()),
            ]
        );
        let q = with_space_in_query("space=a&repo=did%3Aplc%3Aother", "b", Some("did:plc:me"));
        assert!(
            q.contains("repo=did%3Aplc%3Aother") && !q.contains("did%3Aplc%3Ame"),
            "{q}"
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
            space_from_body(
                &serde_json::json!({"space":"at:space/did:plc:a/com.example.t/self","x":1})
            )
            .as_deref(),
            Some("at:space/did:plc:a/com.example.t/self")
        );
        assert_eq!(space_from_body(&serde_json::json!({"x": 1})), None);
    }
}
