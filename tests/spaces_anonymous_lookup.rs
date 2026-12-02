//! An anonymous request to a space method, or one carrying a credential this
//! instance never issued, gets the same answer whether the space it names
//! exists or not.

mod common;

use axum::body::Body;
use axum::http::{Request, StatusCode};
use happyview::db::now_rfc3339;
use happyview::spaces::db as spaces_db;
use happyview::spaces::types::*;
use http_body_util::BodyExt;
use serde_json::json;
use serial_test::serial;
use tower::ServiceExt;
use uuid::Uuid;

use common::app::TestApp;

const AUTHORITY: &str = "did:plc:anonlookup-authority";
const TYPE: &str = "com.example.anonlookup";

/// Every space method that names a space.
const METHODS: &[(&str, &str)] = &[
    ("GET", "com.atproto.space.listRepos"),
    ("GET", "com.atproto.space.listWriters"),
    ("POST", "com.atproto.space.authorizeSpaceSync"),
    ("POST", "com.atproto.space.getSpaceCredential"),
    ("POST", "com.atproto.space.removeWriter"),
    ("GET", "com.atproto.space.exportSpaceMeta"),
    ("POST", "com.atproto.space.importSpaceMeta"),
    ("POST", "com.atproto.space.importRepo"),
    ("POST", "dev.happyview.space.putNestedSpace"),
    ("POST", "dev.happyview.space.removeNestedSpace"),
    ("GET", "dev.happyview.space.listNestedSpaces"),
    ("POST", "com.atproto.space.applyWrites"),
    ("POST", "com.atproto.space.clearRecords"),
    ("POST", "com.atproto.space.createRecord"),
    ("POST", "com.atproto.space.deleteRecord"),
    ("POST", "com.atproto.space.putRecord"),
    ("GET", "com.atproto.space.getBlob"),
    ("GET", "com.atproto.space.getDelegationToken"),
    ("GET", "com.atproto.space.getLatestCommit"),
    ("GET", "com.atproto.space.getRecord"),
    ("GET", "com.atproto.space.getRepo"),
    ("GET", "com.atproto.space.getRepoState"),
    ("GET", "com.atproto.space.listBlobs"),
    ("GET", "com.atproto.space.listRecords"),
    ("GET", "com.atproto.space.listRepoOps"),
    ("POST", "com.atproto.space.notifyCredentialRevoked"),
    ("POST", "com.atproto.space.notifyCredentialsRevoked"),
    ("POST", "com.atproto.space.notifyRepoUpdate"),
    ("POST", "com.atproto.space.notifySpaceDeleted"),
    ("POST", "com.atproto.space.notifyWrite"),
    ("POST", "com.atproto.space.registerNotify"),
    ("POST", "com.atproto.space.unregisterNotify"),
    ("POST", "com.atproto.space.updateSpace"),
    ("GET", "com.atproto.space.getSpace"),
    ("POST", "com.atproto.space.deleteSpace"),
    ("POST", "com.atproto.memberspace.putMembers"),
    ("POST", "com.atproto.memberspace.removeMembers"),
    ("GET", "com.atproto.memberspace.listMembers"),
    ("POST", "com.atproto.memberspace.putMember"),
    ("POST", "com.atproto.memberspace.removeMember"),
    ("POST", "com.atproto.simplespace.updateSpace"),
    ("POST", "com.atproto.simplespace.deleteSpace"),
    ("GET", "com.atproto.simplespace.getSpace"),
    ("POST", "com.atproto.simplespace.putMember"),
    ("POST", "com.atproto.simplespace.removeMember"),
    ("GET", "com.atproto.simplespace.listMembers"),
    ("POST", "com.atproto.simplespace.addMember"),
    ("POST", "dev.happyview.space.acceptInvite"),
    ("POST", "dev.happyview.space.addMember"),
    ("POST", "dev.happyview.space.applyWrites"),
    ("POST", "dev.happyview.space.createInvite"),
    ("POST", "dev.happyview.space.createRecord"),
    ("POST", "dev.happyview.space.deleteRecord"),
    ("POST", "dev.happyview.space.deleteSpace"),
    ("GET", "dev.happyview.space.getBlob"),
    ("GET", "dev.happyview.space.getMemberGrant"),
    ("GET", "dev.happyview.space.getRecord"),
    ("GET", "dev.happyview.space.getSpace"),
    ("GET", "dev.happyview.space.listInvites"),
    ("GET", "dev.happyview.space.listMembers"),
    ("GET", "dev.happyview.space.listRecords"),
    ("POST", "dev.happyview.space.putMember"),
    ("POST", "dev.happyview.space.putRecord"),
    ("POST", "dev.happyview.space.removeMember"),
    ("POST", "dev.happyview.space.revokeInvite"),
    ("POST", "dev.happyview.space.updateSpace"),
];

/// A key of the caller's own, which a self-minted credential is bound to.
fn own_key() -> p256::ecdsa::SigningKey {
    p256::ecdsa::SigningKey::from_slice(&[7u8; 32]).unwrap()
}

/// A credential for `space` that this instance never issued, bound to
/// `own_key()`, so the request signature verifies and the credential doesn't.
fn self_minted_credential(authority: &str, space: &str) -> String {
    use happyview::spaces::credential::{Confirmation, SpaceCredentialClaims};
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs();
    let claims = SpaceCredentialClaims {
        iss: authority.into(),
        sub: space.into(),
        iat: now,
        exp: now + 600,
        jti: "self-minted".into(),
        cnf: Some(Confirmation {
            kid: happyview::spaces::http_signature::did_key(own_key().verifying_key()),
        }),
    };
    happyview::spaces::credential::sign_credential_with_key(&claims, &own_key()).unwrap()
}

async fn answer(
    app: &TestApp,
    verb: &str,
    nsid: &str,
    authority: &str,
    space: &str,
    audience: Option<&str>,
) -> (StatusCode, String) {
    let repo = authority;
    let mut req = if verb == "GET" {
        Request::builder().uri(format!(
            "/xrpc/{nsid}?space={}&repo={repo}&did={repo}&collection=com.example.note&rkey=a&cid=bafkreigh2akiscaildcqabsyg3dfr6chu3fgpregiymsck7e7aqa4s52zy",
            urlencoding::encode(space)
        ))
    } else {
        Request::builder()
            .method("POST")
            .uri(format!("/xrpc/{nsid}"))
            .header("content-type", "application/json")
    };
    if let Some(audience) = audience {
        let token = self_minted_credential(authority, space);
        let signed = happyview::spaces::http_signature::sign(
            &own_key(),
            &format!("Atproto-Space-Credential {token}"),
            audience,
        );
        for (name, value) in &signed {
            req = req.header(name, value);
        }
    }
    // Every field any of these methods requires, so each request reaches the
    // handler rather than failing on its input.
    let body = if verb == "GET" {
        Body::empty()
    } else {
        Body::from(
            json!({
                "space": space, "repo": repo, "did": repo, "collection": "com.example.note",
                "rkey": "a", "record": { "$type": "com.example.note" }, "writes": [],
                "members": [], "dids": [], "credentials": ["j"], "repoRev": "3l2tkbx7225co",
                "data": { "$bytes": "AA" }, "service": "did:web:x#s", "inviteId": "x", "token": "x",
                "nested": format!("at://{authority}/space/{TYPE}/other"),
                "read": false, "write": false,
                "policy": { "$type": "com.atproto.memberspace.policy" },
                "credentialKey": happyview::spaces::http_signature::did_key(own_key().verifying_key()),
            })
            .to_string(),
        )
    };
    let resp = app
        .router
        .clone()
        .oneshot(req.body(body).unwrap())
        .await
        .unwrap();
    let status = resp.status();
    let body = resp.into_body().collect().await.unwrap().to_bytes();
    let body = String::from_utf8_lossy(&body).into_owned();
    // The request reached its handler: not an unrouted method, nor input
    // refused before the handler ran.
    assert!(
        ![404, 405, 415, 422].contains(&status.as_u16())
            && !body.contains("Failed to deserialize")
            && !body.contains("missing field"),
        "{nsid}: {status} {body}"
    );
    (status, body)
}

#[tokio::test]
#[serial]
async fn an_anonymous_request_gets_one_answer_whether_the_space_exists() {
    common::require_db!();
    let app = TestApp::new_with_encryption().await;
    let (name, value) = app.admin_cookie();
    let enable = Request::builder()
        .method("PUT")
        .uri("/admin/settings/feature.spaces_enabled")
        .header(name, value)
        .header("content-type", "application/json")
        .body(Body::from(json!({ "value": "true" }).to_string()))
        .unwrap();
    assert!(
        app.router
            .clone()
            .oneshot(enable)
            .await
            .unwrap()
            .status()
            .is_success()
    );
    let now = now_rfc3339();
    spaces_db::create_space(
        &app.state.db,
        app.state.db_backend,
        &Space {
            id: Uuid::new_v4().to_string(),
            did: AUTHORITY.into(),
            authority_did: AUTHORITY.into(),
            creator_did: AUTHORITY.into(),
            type_nsid: TYPE.into(),
            skey: "here".into(),
            display_name: None,
            description: None,
            read_policy: Policy::MemberList,
            write_policy: Policy::MemberList,
            app_access: AppAccess::Open,
            config: SpaceConfig::default(),
            revision: None,
            created_at: now.clone(),
            updated_at: now,
        },
    )
    .await
    .unwrap();

    // A space on its own DID, created as any is, so it holds a real signing
    // key and a self-minted credential fails on its signature.
    let (name, value) =
        common::auth::admin_cookie_header("did:plc:anonlookup-creator", &app.state.cookie_key);
    let created = app
        .router
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/xrpc/com.atproto.space.createSpace")
                .header(name, value)
                .header("content-type", "application/json")
                .body(Body::from(
                    json!({
                        "spaceType": TYPE,
                        "skey": "here",
                        "policy": { "$type": "com.atproto.memberspace.policy" },
                    })
                    .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert!(
        created.status().is_success(),
        "createSpace: {}",
        created.status()
    );
    let created: serde_json::Value =
        serde_json::from_slice(&created.into_body().collect().await.unwrap().to_bytes()).unwrap();
    let own_did = created["uri"]
        .as_str()
        .unwrap()
        .trim_start_matches("at://")
        .split('/')
        .next()
        .unwrap()
        .to_string();

    let mut differ = Vec::new();
    // A space seeded with no signing key, and one with its own; each asked
    // anonymously, then with a self-minted credential addressed to the
    // space's authority and to another DID.
    for authority in [AUTHORITY, own_did.as_str()] {
        for credential in [None, Some(authority), Some("did:plc:anonlookup-elsewhere")] {
            for (verb, nsid) in METHODS {
                let here = answer(
                    &app,
                    verb,
                    nsid,
                    authority,
                    &format!("at://{authority}/space/{TYPE}/here"),
                    credential,
                )
                .await;
                let gone = answer(
                    &app,
                    verb,
                    nsid,
                    authority,
                    &format!("at://{authority}/space/{TYPE}/gone"),
                    credential,
                )
                .await;
                expect_refusal(nsid, credential.is_some(), &here);
                if here != gone {
                    differ.push(format!(
                        "{authority} {} {verb} {nsid}: {} {} | {} {}",
                        credential.unwrap_or("anonymous"),
                        here.0,
                        here.1,
                        gone.0,
                        gone.1
                    ));
                }
            }
        }
    }
    assert!(differ.is_empty(), "\n{}", differ.join("\n"));
}

/// The methods a credential reads with: a credential this instance never
/// issued is refused as one that doesn't verify.
const CREDENTIAL_READS: &[&str] = &[
    "com.atproto.space.getRecord",
    "com.atproto.space.listRecords",
    "com.atproto.space.getLatestCommit",
    "com.atproto.space.getRepoState",
    "com.atproto.space.getRepo",
    "com.atproto.space.listRepoOps",
    "com.atproto.space.listWriters",
    "com.atproto.space.listRepos",
    "com.atproto.space.getBlob",
    "com.atproto.space.listBlobs",
    "com.atproto.space.getSpace",
];

/// Each answer is a refusal that says nothing about the space: the caller
/// isn't signed in, its credential doesn't verify or isn't taken there, the
/// method needs service auth or isn't implemented, or the method answers
/// every refusal as a space that doesn't exist.
fn expect_refusal(nsid: &str, with_credential: bool, (status, body): &(StatusCode, String)) {
    let error = serde_json::from_str::<serde_json::Value>(body).unwrap()["error"]
        .as_str()
        .unwrap_or_default()
        .to_string();
    if with_credential && CREDENTIAL_READS.contains(&nsid) {
        assert_eq!(
            (status.as_u16(), error.as_str()),
            (401, "invalid space credential"),
            "{nsid}"
        );
        return;
    }
    let allowed = match status.as_u16() {
        401 => {
            error == "This endpoint requires authentication"
                || error.starts_with("service auth from the")
                || (with_credential
                    && (error == "invalid space credential"
                        || error == "space credentials are only accepted on space routes"))
        }
        400 => error == "SpaceNotFound",
        501 => error == "MethodNotImplemented",
        _ => false,
    };
    assert!(allowed, "{nsid}: {status} {body}");
}
