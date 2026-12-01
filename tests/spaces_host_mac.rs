//! MACs on the reads HappyView serves as a repo host (proposal 0016,
//! #commit-authenticity). HappyView holds the `#atproto_kem` key of each space
//! DID it creates, so it MACs that DID's own repo: the published policy and
//! member list. A syncer reads it with a space credential and checks the MAC
//! against the key the DID publishes.

mod common;

use axum::body::Body;
use axum::http::{HeaderName, HeaderValue, Request, StatusCode};
use happyview::spaces::{http_signature, space_mac};
use http_body_util::BodyExt;
use p256::ecdsa::SigningKey;
use serde_json::{Value, json};
use serial_test::serial;
use tower::ServiceExt;
use uuid::Uuid;

use common::app::TestApp;

const CREATOR: &str = "did:plc:hostmac-creator";
const MEMBER: &str = "did:plc:hostmac-member";
const POLICY: &str = "com.atproto.space.policy";

fn cookie_for(app: &TestApp, did: &str) -> (HeaderName, HeaderValue) {
    common::auth::admin_cookie_header(did, &app.state.cookie_key)
}

async fn json_of(resp: axum::http::Response<Body>) -> Value {
    let body = resp.into_body().collect().await.unwrap().to_bytes();
    serde_json::from_slice(&body).unwrap_or(json!(null))
}

async fn call(app: &TestApp, req: Request<Body>) -> axum::http::Response<Body> {
    app.router.clone().oneshot(req).await.unwrap()
}

fn post_as(app: &TestApp, did: &str, nsid: &str, body: Value) -> Request<Body> {
    let (name, value) = cookie_for(app, did);
    Request::builder()
        .method("POST")
        .uri(format!("/xrpc/{nsid}"))
        .header(name, value)
        .header("content-type", "application/json")
        .body(Body::from(body.to_string()))
        .unwrap()
}

fn key() -> SigningKey {
    use rand::Rng;
    let mut bytes = [0u8; 32];
    rand::rng().fill_bytes(&mut bytes);
    SigningKey::from_slice(&bytes).unwrap()
}

struct Fixture {
    /// The space, as createSpace named it.
    space: String,
    /// Its authority: a space DID this instance holds.
    authority: String,
    /// The authority's `#atproto_kem` key, as its DID publishes it.
    authority_kem: p256::PublicKey,
    /// `MEMBER`'s credential, bound to `key`.
    credential: String,
    key: SigningKey,
}

fn policy(publish: bool) -> Value {
    json!({ "$type": "com.atproto.memberspace.policy", "publishPolicy": publish })
}

/// A memberspace that publishes its policy into its authority's repo, with
/// `MEMBER` as a reader who has written a record, and `MEMBER`'s credential.
async fn setup(app: &mut TestApp) -> Fixture {
    app.setup_did_web().await;
    let (name, value) = app.admin_cookie();
    let enable = Request::builder()
        .method("PUT")
        .uri("/admin/settings/feature.spaces_enabled")
        .header(name, value)
        .header("content-type", "application/json")
        .body(Body::from(json!({ "value": "true" }).to_string()))
        .unwrap();
    assert!(call(app, enable).await.status().is_success());

    let created = call(
        app,
        post_as(
            app,
            CREATOR,
            "com.atproto.space.createSpace",
            json!({
                "spaceType": "com.example.hostmac",
                "skey": format!("s{}", Uuid::new_v4().simple()),
                "policy": policy(true),
            }),
        ),
    )
    .await;
    assert!(created.status().is_success(), "createSpace failed");
    let space = json_of(created).await["uri"].as_str().unwrap().to_string();
    let authority = space
        .strip_prefix("at://")
        .unwrap()
        .split('/')
        .next()
        .unwrap()
        .to_string();

    let put = call(
        app,
        post_as(
            app,
            CREATOR,
            "com.atproto.simplespace.putMember",
            json!({ "space": space, "did": MEMBER, "read": true, "write": true }),
        ),
    )
    .await;
    assert!(put.status().is_success(), "putMember failed");
    let wrote = call(
        app,
        post_as(
            app,
            MEMBER,
            "com.atproto.space.createRecord",
            json!({
                "space": space,
                "collection": "com.example.note",
                "record": { "$type": "com.example.note", "text": "hi" },
            }),
        ),
    )
    .await;
    assert_eq!(wrote.status(), StatusCode::CREATED);

    let key = key();
    let credential = credential_for(app, MEMBER, &space, &key).await;
    let authority_kem = published_kem_key(app, &authority).await;
    Fixture {
        space,
        authority,
        authority_kem,
        credential,
        key,
    }
}

/// The `#atproto_kem` key in a space DID's genesis operation, as a syncer
/// resolving the DID would find it.
async fn published_kem_key(app: &TestApp, did: &str) -> p256::PublicKey {
    let sql = happyview::db::adapt_sql(
        "SELECT genesis_op FROM happyview_space_authorities WHERE did = ?",
        app.state.db_backend,
    );
    let (op,): (String,) = happyview::db::query_as(&sql)
        .bind(did)
        .fetch_one(&app.state.db)
        .await
        .unwrap();
    let op: Value = serde_json::from_str(&op).unwrap();
    let did_key = op["verificationMethods"]["atproto_kem"].as_str().unwrap();
    let (_, bytes) = multibase::decode(did_key.strip_prefix("did:key:").unwrap()).unwrap();
    assert_eq!(&bytes[..2], [0x80, 0x24], "a P-256 key");
    p256::PublicKey::from_sec1_bytes(&bytes[2..]).unwrap()
}

async fn credential_for(app: &TestApp, did: &str, space: &str, key: &SigningKey) -> String {
    let (name, value) = cookie_for(app, did);
    let delegation = call(
        app,
        Request::builder()
            .uri(format!(
                "/xrpc/com.atproto.space.getDelegationToken?space={}",
                urlencoding::encode(space)
            ))
            .header(name, value)
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(delegation.status(), StatusCode::OK);
    let token = json_of(delegation).await["token"]
        .as_str()
        .unwrap()
        .to_string();
    let minted = call(
        app,
        Request::builder()
            .method("POST")
            .uri("/xrpc/com.atproto.space.getSpaceCredential")
            .header("content-type", "application/json")
            .body(Body::from(
                json!({
                    "space": space,
                    "credentialKid": http_signature::did_key(key.verifying_key()),
                    "delegationToken": token,
                })
                .to_string(),
            ))
            .unwrap(),
    )
    .await;
    assert_eq!(minted.status(), StatusCode::OK);
    json_of(minted).await["credential"]
        .as_str()
        .unwrap()
        .to_string()
}

/// A credential-authenticated GET of `path`, addressed to `audience`, with
/// extra request headers.
fn read(f: &Fixture, path: &str, audience: &str, extra: &[(&str, String)]) -> Request<Body> {
    let signed = http_signature::sign(
        &f.key,
        &format!("Atproto-Space-Credential {}", f.credential),
        audience,
    );
    let mut req = Request::builder().uri(path);
    for (name, value) in &signed {
        req = req.header(name, value);
    }
    for (name, value) in extra {
        req = req.header(*name, value);
    }
    req.body(Body::empty()).unwrap()
}

fn path(method: &str, space: &str, query: &[(&str, &str)]) -> String {
    let mut out = format!(
        "/xrpc/com.atproto.space.{method}?space={}",
        urlencoding::encode(space)
    );
    for (k, v) in query {
        out.push_str(&format!("&{k}={}", urlencoding::encode(v)));
    }
    out
}

/// The Nov 12 request for a commit MAC.
fn accept_signature(exchange: &space_mac::Encapsulation) -> (&'static str, String) {
    (
        "accept-signature",
        space_mac::accept_signature_header(&exchange.key_share).unwrap(),
    )
}

/// The Oct 29 request for a commit MAC.
fn want_mac(exchange: &space_mac::Encapsulation) -> (&'static str, String) {
    (
        "atproto-space-want-mac",
        space_mac::want_mac_header(&exchange.key_share).unwrap(),
    )
}

fn vary(resp: &axum::http::Response<Body>) -> Vec<String> {
    resp.headers()
        .get_all("vary")
        .iter()
        .map(|v| v.to_str().unwrap().to_ascii_lowercase())
        .collect()
}

fn has_mac(resp: &axum::http::Response<Body>) -> bool {
    [
        "atproto-space-commit",
        "atproto-space-record",
        "signature-input",
        "signature",
        "atproto-space-mac",
    ]
    .iter()
    .any(|h| resp.headers().contains_key(*h))
}

/// Verify a commit response's MAC as a syncer would: the commit from the
/// body, the repo and space asked for, the key share sent.
fn verify_commit(
    f: &Fixture,
    resp_headers: &axum::http::HeaderMap,
    commit: &Value,
    exchange: &space_mac::Encapsulation,
) -> space_mac::Commit {
    let commit = happyview::spaces::native_client::parse_mac_commit(commit).unwrap();
    space_mac::verify_commit_response(&commit, &f.space, &f.authority, exchange, resp_headers)
        .expect("the commit MAC verifies against the authority's published KEM key");
    commit
}

#[tokio::test]
#[serial]
async fn get_latest_commit_answers_both_revisions_of_the_mac() {
    common::require_db!();
    let mut app = TestApp::new_with_encryption().await;
    let f = setup(&mut app).await;
    let p = path("getLatestCommit", &f.space, &[("repo", &f.authority)]);

    // Nov 12, beside an Oct 29 request, as HappyView's own syncer asks.
    let exchange = space_mac::encapsulate(&f.authority_kem);
    let resp = call(
        &app,
        read(
            &f,
            &p,
            &f.authority,
            &[accept_signature(&exchange), want_mac(&exchange)],
        ),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK);
    assert!(vary(&resp).contains(&"accept-signature".to_string()));
    let exposed = resp.headers()["access-control-expose-headers"]
        .to_str()
        .unwrap()
        .to_string();
    assert!(exposed.contains("atproto-space-commit") && exposed.contains("signature"));
    let headers = resp.headers().clone();
    let body = json_of(resp).await;
    let commit = verify_commit(&f, &headers, &body["commit"], &exchange);
    assert_eq!(commit.repo, f.authority);

    // Oct 29 alone.
    let exchange = space_mac::encapsulate(&f.authority_kem);
    let resp = call(&app, read(&f, &p, &f.authority, &[want_mac(&exchange)])).await;
    assert_eq!(resp.status(), StatusCode::OK);
    assert!(!resp.headers().contains_key("atproto-space-commit"));
    assert!(resp.headers().contains_key("atproto-space-mac"));
    let headers = resp.headers().clone();
    let body = json_of(resp).await;
    verify_commit(&f, &headers, &body["commit"], &exchange);

    // The space named in the other form: the MAC covers the commit as served.
    let at_space = happyview::spaces::UriForm::AtSpace.write(&f.space);
    let exchange = space_mac::encapsulate(&f.authority_kem);
    let resp = call(
        &app,
        read(
            &f,
            &path("getLatestCommit", &at_space, &[("repo", &f.authority)]),
            &f.authority,
            &[accept_signature(&exchange)],
        ),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK);
    let headers = resp.headers().clone();
    let body = json_of(resp).await;
    assert_eq!(body["commit"]["space"], json!(at_space));
    verify_commit(&f, &headers, &body["commit"], &exchange);
}

#[tokio::test]
#[serial]
async fn a_mac_for_another_key_share_does_not_verify() {
    common::require_db!();
    let mut app = TestApp::new_with_encryption().await;
    let f = setup(&mut app).await;
    let p = path("getLatestCommit", &f.space, &[("repo", &f.authority)]);
    let exchange = space_mac::encapsulate(&f.authority_kem);
    let resp = call(
        &app,
        read(&f, &p, &f.authority, &[accept_signature(&exchange)]),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK);
    let headers = resp.headers().clone();
    let body = json_of(resp).await;
    let commit = happyview::spaces::native_client::parse_mac_commit(&body["commit"]).unwrap();
    let other = space_mac::encapsulate(&f.authority_kem);
    assert!(
        space_mac::verify_commit_response(&commit, &f.space, &f.authority, &other, &headers)
            .is_err()
    );
}

#[tokio::test]
#[serial]
async fn every_list_repo_ops_page_carries_a_mac() {
    common::require_db!();
    let mut app = TestApp::new_with_encryption().await;
    let f = setup(&mut app).await;
    // Each change to the policy rewrites the published record: more ops.
    for publish_members in [true, false] {
        let updated = call(
            &app,
            post_as(
                &app,
                CREATOR,
                "com.atproto.space.updateSpace",
                json!({
                    "space": f.space,
                    "policy": {
                        "$type": "com.atproto.memberspace.policy",
                        "publishPolicy": true,
                        "publishMembers": publish_members,
                    },
                }),
            ),
        )
        .await;
        assert!(updated.status().is_success());
    }

    let mut cursor: Option<String> = None;
    let mut pages = 0;
    loop {
        let mut query = vec![("repo", f.authority.as_str()), ("limit", "1")];
        if let Some(c) = cursor.as_deref() {
            query.push(("cursor", c));
        }
        let exchange = space_mac::encapsulate(&f.authority_kem);
        let resp = call(
            &app,
            read(
                &f,
                &path("listRepoOps", &f.space, &query),
                &f.authority,
                &[accept_signature(&exchange)],
            ),
        )
        .await;
        assert_eq!(resp.status(), StatusCode::OK);
        let headers = resp.headers().clone();
        let body = json_of(resp).await;
        verify_commit(&f, &headers, &body["commit"], &exchange);
        pages += 1;
        match body["cursor"].as_str() {
            Some(c) if !c.is_empty() => cursor = Some(c.to_string()),
            _ => break,
        }
        assert!(pages < 50, "runaway paging");
    }
    assert!(pages >= 2, "paged {pages} time(s)");
}

#[tokio::test]
#[serial]
async fn get_repo_macs_the_archives_commit() {
    common::require_db!();
    let mut app = TestApp::new_with_encryption().await;
    let f = setup(&mut app).await;

    let latest = call(
        &app,
        read(
            &f,
            &path("getLatestCommit", &f.space, &[("repo", &f.authority)]),
            &f.authority,
            &[],
        ),
    )
    .await;
    let commit = json_of(latest).await["commit"].clone();

    let exchange = space_mac::encapsulate(&f.authority_kem);
    let resp = call(
        &app,
        read(
            &f,
            &path("getRepo", &f.space, &[("repo", &f.authority)]),
            &f.authority,
            &[accept_signature(&exchange)],
        ),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK);
    assert_eq!(
        resp.headers()["content-type"],
        happyview::spaces::star_repo::MEDIA_TYPE
    );
    let headers = resp.headers().clone();
    verify_commit(&f, &headers, &commit, &exchange);
}

#[tokio::test]
#[serial]
async fn get_record_macs_the_record_it_returns() {
    common::require_db!();
    let mut app = TestApp::new_with_encryption().await;
    let f = setup(&mut app).await;
    let exchange = space_mac::encapsulate(&f.authority_kem);
    let request = format!(
        r#"mac=("atproto-space-record";sf);keyid="{}";tag="atproto-space-record""#,
        exchange.key_share
    );
    let resp = call(
        &app,
        read(
            &f,
            &path(
                "getRecord",
                &f.space,
                &[
                    ("repo", &f.authority),
                    ("collection", POLICY),
                    ("rkey", "self"),
                ],
            ),
            &f.authority,
            &[("accept-signature", request.clone())],
        ),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK);
    let headers = resp.headers().clone();
    let body = json_of(resp).await;

    // The covered header names the record the body returned.
    let covered = headers["atproto-space-record"].to_str().unwrap();
    assert_eq!(
        covered,
        format!(
            r#"uri="{}", cid="{}""#,
            body["uri"].as_str().unwrap(),
            body["cid"].as_str().unwrap()
        )
    );
    assert_eq!(headers["signature-input"].to_str().unwrap(), request);

    // The syncer's check: an HMAC under the exported secret.
    use base64::Engine;
    use hmac::{Hmac, KeyInit, Mac};
    let base = format!(
        "\"atproto-space-record\";sf: {covered}\n\"@signature-params\": {}",
        request.strip_prefix("mac=").unwrap()
    );
    let mut mac = <Hmac<sha2::Sha256> as KeyInit>::new_from_slice(&exchange.export_secret).unwrap();
    mac.update(base.as_bytes());
    let expected = base64::engine::general_purpose::STANDARD.encode(mac.finalize().into_bytes());
    assert_eq!(
        headers["signature"].to_str().unwrap(),
        format!("mac=:{expected}:")
    );
}

#[tokio::test]
#[serial]
async fn a_malformed_mac_request_is_refused() {
    common::require_db!();
    let mut app = TestApp::new_with_encryption().await;
    let f = setup(&mut app).await;
    let p = path("getLatestCommit", &f.space, &[("repo", &f.authority)]);
    let good = space_mac::encapsulate(&f.authority_kem).key_share;
    for (note, name, header) in [
        (
            "an unterminated inner list",
            "accept-signature",
            format!(r#"mac=("atproto-space-commit";sf;keyid="{good}""#),
        ),
        (
            "two requests with the tag",
            "accept-signature",
            format!(
                r#"a=("atproto-space-commit";sf);keyid="{good}";tag="atproto-space-commit", b=("atproto-space-commit";sf);keyid="{good}";tag="atproto-space-commit""#
            ),
        ),
        (
            "an extra parameter",
            "accept-signature",
            format!(
                r#"mac=("atproto-space-commit";sf);keyid="{good}";tag="atproto-space-commit";nonce="x""#
            ),
        ),
        (
            "a keyid that is not a did:key",
            "accept-signature",
            r#"mac=("atproto-space-commit";sf);keyid="did:key:znotakey";tag="atproto-space-commit""#
                .to_string(),
        ),
        (
            "an Oct 29 request for a record on a commit read",
            "atproto-space-want-mac",
            format!(r#"type="atproto-space-record", ver=1, key_share="{good}""#),
        ),
    ] {
        let resp = call(&app, read(&f, &p, &f.authority, &[(name, header)])).await;
        assert_eq!(resp.status(), StatusCode::BAD_REQUEST, "{note}");
        assert_eq!(json_of(resp).await["error"], json!("InvalidSpaceMac"), "{note}");
    }

    // Unauthenticated, it's the auth that's refused, not the request.
    let resp = call(
        &app,
        Request::builder()
            .uri(&p)
            .header("accept-signature", "???")
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);
}

/// A member's repo HappyView hosts as a polyfill: it doesn't hold the
/// member's KEM key, so it can't MAC it.
#[tokio::test]
#[serial]
async fn a_repo_without_a_held_kem_key_refuses_a_credential_mac_request() {
    common::require_db!();
    let mut app = TestApp::new_with_encryption().await;
    let f = setup(&mut app).await;
    let p = path("getLatestCommit", &f.space, &[("repo", MEMBER)]);
    // Any P-256 key will do as the share: the host refuses before using it.
    let exchange = space_mac::encapsulate(&f.authority_kem);

    for header in [accept_signature(&exchange), want_mac(&exchange)] {
        let resp = call(&app, read(&f, &p, MEMBER, &[header])).await;
        assert_eq!(resp.status(), StatusCode::BAD_REQUEST);
        assert_eq!(json_of(resp).await["error"], json!("InvalidSpaceMac"));
    }

    // Asking for none, the read is served as before, without a MAC.
    let resp = call(&app, read(&f, &p, MEMBER, &[])).await;
    assert_eq!(resp.status(), StatusCode::OK);
    assert!(!has_mac(&resp));
    assert!(vary(&resp).contains(&"accept-signature".to_string()));

    // The member reading their own repo with their session needs no MAC.
    let (name, value) = cookie_for(&app, MEMBER);
    let resp = call(
        &app,
        Request::builder()
            .uri(&p)
            .header(name, value)
            .header("accept-signature", accept_signature(&exchange).1)
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK);
    assert!(!has_mac(&resp));
}

#[tokio::test]
#[serial]
async fn a_credential_read_that_asks_for_no_mac_is_served_without_one() {
    common::require_db!();
    let mut app = TestApp::new_with_encryption().await;
    let f = setup(&mut app).await;
    for method in ["getLatestCommit", "listRepoOps", "getRepo"] {
        let resp = call(
            &app,
            read(
                &f,
                &path(method, &f.space, &[("repo", &f.authority)]),
                &f.authority,
                &[],
            ),
        )
        .await;
        assert_eq!(resp.status(), StatusCode::OK, "{method}");
        assert!(!has_mac(&resp), "{method}");
        assert!(
            vary(&resp).contains(&"accept-signature".to_string()),
            "{method}"
        );
    }
    let resp = call(
        &app,
        read(
            &f,
            &path(
                "getRecord",
                &f.space,
                &[
                    ("repo", &f.authority),
                    ("collection", POLICY),
                    ("rkey", "self"),
                ],
            ),
            &f.authority,
            &[],
        ),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK);
    assert!(!has_mac(&resp));
}

/// A `did` request gets the commit model its repo's state holds. The
/// authority's repo holds a signed commit, which a MAC doesn't cover.
#[tokio::test]
#[serial]
async fn a_did_request_for_a_signed_commit_gets_it_unmaced() {
    common::require_db!();
    let mut app = TestApp::new_with_encryption().await;
    let f = setup(&mut app).await;
    let exchange = space_mac::encapsulate(&f.authority_kem);
    let resp = call(
        &app,
        read(
            &f,
            &path("getLatestCommit", &f.space, &[("did", &f.authority)]),
            &f.authority,
            &[accept_signature(&exchange)],
        ),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK);
    assert!(!has_mac(&resp));
    let body = json_of(resp).await;
    assert!(body["commit"]["sig"].is_object(), "{body}");
}

/// The auth checks come first: a read refused for its auth is refused for
/// that, whatever MAC it asked for.
#[tokio::test]
#[serial]
async fn get_record_refuses_auth_before_judging_a_mac_request() {
    common::require_db!();
    let mut app = TestApp::new_with_encryption().await;
    let f = setup(&mut app).await;
    let p = path(
        "getRecord",
        &f.space,
        &[
            ("repo", &f.authority),
            ("collection", POLICY),
            ("rkey", "self"),
        ],
    );
    // Addressed to the member, reading the authority's repo.
    let resp = call(
        &app,
        read(&f, &p, MEMBER, &[("accept-signature", "???".to_string())]),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);
    assert!(vary(&resp).contains(&"accept-signature".to_string()));
    assert_eq!(json_of(resp).await["error"], json!("BadSpaceAudience"));

    // Addressed rightly, the same request is refused as malformed, and the
    // refusal varies with it.
    let resp = call(
        &app,
        read(
            &f,
            &p,
            &f.authority,
            &[("accept-signature", "???".to_string())],
        ),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::BAD_REQUEST);
    assert!(vary(&resp).contains(&"accept-signature".to_string()));
    assert_eq!(json_of(resp).await["error"], json!("InvalidSpaceMac"));
}

/// The Oct 29 record MAC:
/// `HMAC(shared_secret, "atproto-space-record-v1" || u16be(len(uri)) || uri || cid)`.
#[tokio::test]
#[serial]
async fn get_record_answers_an_oct_29_record_mac() {
    common::require_db!();
    let mut app = TestApp::new_with_encryption().await;
    let f = setup(&mut app).await;
    let exchange = space_mac::encapsulate(&f.authority_kem);
    let request = format!(
        r#"type="atproto-space-record", ver=1, key_share="{}""#,
        exchange.key_share
    );
    let resp = call(
        &app,
        read(
            &f,
            &path(
                "getRecord",
                &f.space,
                &[
                    ("repo", &f.authority),
                    ("collection", POLICY),
                    ("rkey", "self"),
                ],
            ),
            &f.authority,
            &[("atproto-space-want-mac", request)],
        ),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK);
    assert!(!resp.headers().contains_key("atproto-space-record"));
    let header = resp.headers()["atproto-space-mac"]
        .to_str()
        .unwrap()
        .to_string();
    let body = json_of(resp).await;

    let uri = body["uri"].as_str().unwrap();
    let cid = cid::Cid::try_from(body["cid"].as_str().unwrap()).unwrap();
    let mut message = b"atproto-space-record-v1".to_vec();
    message.extend_from_slice(&(uri.len() as u16).to_be_bytes());
    message.extend_from_slice(uri.as_bytes());
    message.extend_from_slice(&cid.to_bytes());
    use base64::Engine;
    use hmac::{Hmac, KeyInit, Mac};
    let mut mac = <Hmac<sha2::Sha256> as KeyInit>::new_from_slice(&exchange.shared_secret).unwrap();
    mac.update(&message);
    let expected = base64::engine::general_purpose::STANDARD.encode(mac.finalize().into_bytes());
    assert_eq!(
        header,
        format!(r#"type="atproto-space-record", ver=1, mac=:{expected}:"#)
    );
}

/// A session reader of a repo whose key is held gets a MAC when it asks.
#[tokio::test]
#[serial]
async fn a_session_read_of_a_held_repo_gets_the_mac_it_asks_for() {
    common::require_db!();
    let mut app = TestApp::new_with_encryption().await;
    let f = setup(&mut app).await;
    let exchange = space_mac::encapsulate(&f.authority_kem);
    let (name, value) = cookie_for(&app, CREATOR);
    let resp = call(
        &app,
        Request::builder()
            .uri(path("getLatestCommit", &f.space, &[("repo", &f.authority)]))
            .header(name, value)
            .header("accept-signature", accept_signature(&exchange).1)
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK);
    let headers = resp.headers().clone();
    let body = json_of(resp).await;
    verify_commit(&f, &headers, &body["commit"], &exchange);
}

/// The KEM key is looked up only for a repo that exists: a MAC request for a
/// repo never written here is answered RepoNotFound, as without one.
#[tokio::test]
#[serial]
async fn a_mac_request_for_a_missing_repo_is_answered_not_found() {
    common::require_db!();
    let mut app = TestApp::new_with_encryption().await;
    let f = setup(&mut app).await;
    let nobody = "did:plc:hostmac-nobody";
    let exchange = space_mac::encapsulate(&f.authority_kem);
    for method in ["getLatestCommit", "getRepo", "listRepoOps"] {
        let resp = call(
            &app,
            read(
                &f,
                &path(method, &f.space, &[("repo", nobody)]),
                nobody,
                &[accept_signature(&exchange)],
            ),
        )
        .await;
        assert_eq!(resp.status(), StatusCode::BAD_REQUEST, "{method}");
        assert_eq!(
            json_of(resp).await["error"],
            json!("RepoNotFound"),
            "{method}"
        );
    }
}

/// Rewrite the authority's repo state as a repo holding only its hash, as a
/// repo whose commits HappyView doesn't sign does (and, with `rev` cleared, an
/// incomplete one).
async fn make_hash_only(app: &TestApp, f: &Fixture, clear_rev: bool) {
    let uri = happyview::spaces::SpaceUri::parse(&f.space).unwrap();
    let space = happyview::spaces::db::get_space_by_address(
        &app.state.db,
        app.state.db_backend,
        &uri.did,
        &uri.type_nsid,
        &uri.skey,
    )
    .await
    .unwrap()
    .unwrap();
    let sql = happyview::db::adapt_sql(
        &format!(
            "UPDATE happyview_space_repo_state SET ikm = NULL, sig = NULL, mac = NULL{} \
             WHERE space_id = ? AND author_did = ?",
            if clear_rev { ", rev = NULL" } else { "" }
        ),
        app.state.db_backend,
    );
    let done = happyview::db::query(&sql)
        .bind(&space.id)
        .bind(&f.authority)
        .execute(&app.state.db)
        .await
        .unwrap();
    assert_eq!(done.rows_affected(), 1);
}

/// A `did` request for a repo holding only its hash gets a 0016 commit, and
/// its MAC.
#[tokio::test]
#[serial]
async fn a_did_request_for_a_hash_only_repo_is_maced() {
    common::require_db!();
    let mut app = TestApp::new_with_encryption().await;
    let f = setup(&mut app).await;
    make_hash_only(&app, &f, false).await;

    for method in ["getLatestCommit", "listRepoOps"] {
        let exchange = space_mac::encapsulate(&f.authority_kem);
        let resp = call(
            &app,
            read(
                &f,
                &path(method, &f.space, &[("did", &f.authority)]),
                &f.authority,
                &[accept_signature(&exchange)],
            ),
        )
        .await;
        assert_eq!(resp.status(), StatusCode::OK, "{method}");
        let headers = resp.headers().clone();
        let body = json_of(resp).await;
        verify_commit(&f, &headers, &body["commit"], &exchange);
    }

    // The CAR carries the same commit as getLatestCommit.
    let latest = call(
        &app,
        read(
            &f,
            &path("getLatestCommit", &f.space, &[("did", &f.authority)]),
            &f.authority,
            &[],
        ),
    )
    .await;
    let commit = json_of(latest).await["commit"].clone();
    let exchange = space_mac::encapsulate(&f.authority_kem);
    let resp = call(
        &app,
        read(
            &f,
            &path("getRepo", &f.space, &[("did", &f.authority)]),
            &f.authority,
            &[accept_signature(&exchange)],
        ),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK);
    assert_eq!(resp.headers()["content-type"], "application/vnd.ipld.car");
    let headers = resp.headers().clone();
    verify_commit(&f, &headers, &commit, &exchange);

    // Without its rev, there's no whole commit to MAC.
    make_hash_only(&app, &f, true).await;
    let resp = call(
        &app,
        read(
            &f,
            &path("getLatestCommit", &f.space, &[("did", &f.authority)]),
            &f.authority,
            &[accept_signature(&exchange)],
        ),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::BAD_REQUEST);
    assert_eq!(json_of(resp).await["error"], json!("InvalidSpaceMac"));
}

/// A cross-origin read keeps the MAC headers in `Vary` beside `origin`, and
/// exposes the MAC to the page.
#[tokio::test]
#[serial]
async fn a_cross_origin_read_varies_with_the_mac_request_and_origin() {
    common::require_db!();
    let mut app = TestApp::new_with_encryption().await;
    let f = setup(&mut app).await;
    let exchange = space_mac::encapsulate(&f.authority_kem);
    let resp = call(
        &app,
        read(
            &f,
            &path("getLatestCommit", &f.space, &[("repo", &f.authority)]),
            &f.authority,
            &[
                accept_signature(&exchange),
                ("origin", "https://app.example".to_string()),
            ],
        ),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK);
    assert_eq!(
        resp.headers()["access-control-allow-origin"],
        "https://app.example"
    );
    let listed = vary(&resp);
    for name in ["accept-signature", "atproto-space-want-mac", "origin"] {
        assert!(listed.contains(&name.to_string()), "{name} in {listed:?}");
    }
    let exposed = resp.headers()["access-control-expose-headers"]
        .to_str()
        .unwrap()
        .to_string();
    for name in ["atproto-space-commit", "signature-input", "signature"] {
        assert!(exposed.contains(name), "{name} in {exposed:?}");
    }
    let headers = resp.headers().clone();
    let body = json_of(resp).await;
    verify_commit(&f, &headers, &body["commit"], &exchange);
}
