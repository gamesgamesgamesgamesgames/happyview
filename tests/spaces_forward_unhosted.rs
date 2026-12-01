//! `space.*` calls for spaces HappyView doesn't host go to the caller's own
//! PDS, authenticated as the caller, the way an unrecognised method does.
//!
//! Proposal 0016 implements the record, blob and delegation-token methods on
//! the caller's own PDS. A personal space is anchored on the user's own DID, so
//! all of it is there. HappyView used to answer `Space not found` for any space
//! it didn't host; these tests pin that it now forwards what the spec puts on
//! the user's PDS, and nothing else.

mod common;

use axum::body::Body;
use axum::http::{Request, StatusCode};
use happyview::db::now_rfc3339;
use happyview::oauth::pds_write::generate_dpop_proof;
use happyview::proxy_config::{ProxyConfig, ProxyMode, ProxyRouting};
use happyview::spaces::db as spaces_db;
use happyview::spaces::types::*;
use http_body_util::BodyExt;
use serde_json::{Value, json};
use serial_test::serial;
use std::sync::Arc;
use tower::ServiceExt;
use wiremock::matchers::{header, method as http_method, path, query_param};
use wiremock::{Mock, MockServer, ResponseTemplate};

use common::app::TestApp;

const DID: &str = "did:plc:spaceforwarduser";
const TOKEN: &str = "space-forward-access-token";
/// A personal space on the user's own DID, which HappyView doesn't host.
const PERSONAL: &str = "at:space/did:plc:spaceforwarduser/com.example.bookmarks/self";

async fn response_json(resp: axum::response::Response) -> Value {
    let body = resp.into_body().collect().await.unwrap().to_bytes();
    serde_json::from_slice(&body).unwrap_or(Value::Null)
}

fn set_routing(app: &TestApp, routing: ProxyRouting) {
    app.state.proxy_config.store(Arc::new(ProxyConfig {
        mode: ProxyMode::Open,
        nsids: vec![],
        routing,
    }));
}

async fn enable_spaces(app: &TestApp) {
    let (name, value) = app.admin_cookie();
    let req = Request::builder()
        .method("PUT")
        .uri("/admin/settings/feature.spaces_enabled")
        .header(name, value)
        .header("content-type", "application/json")
        .body(Body::from(json!({ "value": "true" }).to_string()))
        .unwrap();
    let status = app.router.clone().oneshot(req).await.unwrap().status();
    assert!(status.is_success(), "failed to enable spaces: {status}");
}

async fn authorization_server(app: &TestApp, scopes: &str) -> MockServer {
    let server = MockServer::start().await;
    let issuer = server.uri();
    Mock::given(http_method("GET"))
        .and(path("/.well-known/oauth-authorization-server"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "issuer": issuer,
            "token_endpoint": format!("{issuer}/oauth/token"),
        })))
        .mount(&server)
        .await;
    Mock::given(http_method("POST"))
        .and(path("/oauth/token"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "access_token": TOKEN,
            "refresh_token": "space-forward-refresh-token-rotated",
            "token_type": "DPoP",
            "expires_in": 3600,
            "sub": DID,
            "scope": scopes,
        })))
        .mount(&server)
        .await;
    Mock::given(http_method("GET"))
        .and(path(format!(
            "/pds/{DID}/.well-known/oauth-protected-resource"
        )))
        .respond_with(
            ResponseTemplate::new(200).set_body_json(json!({ "authorization_servers": [issuer] })),
        )
        .mount(&app.mock_server)
        .await;
    server
}

/// Provision a DPoP key and register a session whose PDS is the mock server.
/// The authorization server is returned so it keeps running.
async fn register_session(app: &TestApp, scopes: &str) -> (String, Value, MockServer) {
    let issuer = authorization_server(app, scopes).await;
    let (client_key, client_secret, client_id) = app.create_api_client("confidential", None).await;

    let sql = happyview::db::adapt_sql(
        "UPDATE happyview_api_clients SET scopes = ? WHERE id = ?",
        app.state.db_backend,
    );
    happyview::db::query(&sql)
        .bind(scopes)
        .bind(&client_id)
        .execute(&app.state.db)
        .await
        .expect("failed to widen test client scopes");

    let key_req = Request::builder()
        .method("POST")
        .uri("/oauth/dpop-keys")
        .header("content-type", "application/json")
        .header("host", "127.0.0.1")
        .header("x-client-key", &client_key)
        .header("x-client-secret", &client_secret)
        .body(Body::from("{}"))
        .unwrap();
    let key_resp = app.router.clone().oneshot(key_req).await.unwrap();
    assert_eq!(key_resp.status(), StatusCode::CREATED);
    let key_body = response_json(key_resp).await;
    let provision_id = key_body["provision_id"].as_str().unwrap().to_string();
    let dpop_key = key_body["dpop_key"].clone();

    app.mock_session_verification(DID, DID).await;
    let pds_url = format!("{}/pds/{DID}", app.mock_server.uri());

    let session_req = Request::builder()
        .method("POST")
        .uri("/oauth/sessions")
        .header("content-type", "application/json")
        .header("host", "127.0.0.1")
        .header("x-client-key", &client_key)
        .header("x-client-secret", &client_secret)
        .body(Body::from(
            serde_json::to_vec(&json!({
                "provision_id": provision_id,
                "did": DID,
                "access_token": TOKEN,
                "refresh_token": "space-forward-refresh-token",
                "expires_at": (chrono::Utc::now() + chrono::Duration::hours(1)).to_rfc3339(),
                "scopes": scopes,
                "pds_url": pds_url,
                "issuer": issuer.uri(),
            }))
            .unwrap(),
        ))
        .unwrap();
    let session_resp = app.router.clone().oneshot(session_req).await.unwrap();
    let status = session_resp.status();
    if status != StatusCode::CREATED {
        panic!(
            "session registration failed ({status}): {}",
            response_json(session_resp).await
        );
    }

    (client_key, dpop_key, issuer)
}

fn dpop_request(
    http_verb: &str,
    uri: &str,
    client_key: &str,
    dpop_key: &Value,
    body: Option<&Value>,
) -> Request<Body> {
    let path_only = uri.split('?').next().unwrap_or(uri);
    let request_url = format!("http://127.0.0.1:0{path_only}");
    let proof = generate_dpop_proof(dpop_key, http_verb, &request_url, TOKEN, None)
        .expect("failed to generate DPoP proof");

    let builder = Request::builder()
        .method(http_verb)
        .uri(uri)
        .header("host", "127.0.0.1:0")
        .header("x-client-key", client_key)
        .header("authorization", format!("DPoP {TOKEN}"))
        .header("dpop", proof);
    match body {
        Some(body) => builder
            .header("content-type", "application/json")
            .body(Body::from(serde_json::to_vec(body).unwrap()))
            .unwrap(),
        None => builder.body(Body::empty()).unwrap(),
    }
}

async fn app_with_session() -> (TestApp, String, Value, MockServer) {
    let app = TestApp::new_with_encryption().await;
    enable_spaces(&app).await;
    let (client_key, dpop_key, issuer) = register_session(&app, "atproto transition:generic").await;
    set_routing(&app, ProxyRouting::ServiceProxy);
    (app, client_key, dpop_key, issuer)
}

fn encode(value: &str) -> String {
    urlencoding::encode(value).into_owned()
}

/// A read of the user's own repo in a personal space reaches their PDS with
/// their authorization, and the PDS's answer comes back.
#[tokio::test]
#[serial]
async fn a_personal_space_read_reaches_the_users_pds() {
    common::require_db!();
    let (app, client_key, dpop_key, _issuer) = app_with_session().await;

    Mock::given(http_method("GET"))
        .and(path(format!("/pds/{DID}/xrpc/com.atproto.space.getRecord")))
        .and(query_param("space", PERSONAL))
        .and(query_param("rkey", "a"))
        .and(header("authorization", format!("DPoP {TOKEN}").as_str()))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "uri": format!("{PERSONAL}/{DID}/com.example.bookmark/a"),
            "cid": "bafyreiabc",
            "value": { "url": "https://example.com" },
        })))
        .expect(1)
        .mount(&app.mock_server)
        .await;

    let uri = format!(
        "/xrpc/com.atproto.space.getRecord?space={}&repo={}&collection=com.example.bookmark&rkey=a",
        encode(PERSONAL),
        encode(DID),
    );
    let resp = app
        .router
        .clone()
        .oneshot(dpop_request("GET", &uri, &client_key, &dpop_key, None))
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    assert_eq!(response_json(resp).await["cid"], "bafyreiabc");
}

/// A write is forwarded with its body, as the caller.
#[tokio::test]
#[serial]
async fn a_write_to_an_unhosted_space_reaches_the_users_pds() {
    common::require_db!();
    let (app, client_key, dpop_key, _issuer) = app_with_session().await;

    Mock::given(http_method("POST"))
        .and(path(format!(
            "/pds/{DID}/xrpc/com.atproto.space.createRecord"
        )))
        .and(header("authorization", format!("DPoP {TOKEN}").as_str()))
        .and(wiremock::matchers::body_partial_json(json!({
            "space": PERSONAL,
            "collection": "com.example.bookmark",
        })))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "uri": format!("{PERSONAL}/{DID}/com.example.bookmark/b"),
            "cid": "bafyreidef",
        })))
        .expect(1)
        .mount(&app.mock_server)
        .await;

    let body = json!({
        "space": PERSONAL,
        "repo": DID,
        "collection": "com.example.bookmark",
        "record": { "url": "https://example.com" },
    });
    let resp = app
        .router
        .clone()
        .oneshot(dpop_request(
            "POST",
            "/xrpc/com.atproto.space.createRecord",
            &client_key,
            &dpop_key,
            Some(&body),
        ))
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    assert_eq!(response_json(resp).await["cid"], "bafyreidef");
}

/// A forwarded blob keeps its bytes, its media type and the guards the PDS
/// put on it, rather than being relabelled as JSON.
#[tokio::test]
#[serial]
async fn a_forwarded_blob_keeps_its_type_and_guards() {
    common::require_db!();
    let (app, client_key, dpop_key, _issuer) = app_with_session().await;

    let png: &[u8] = &[0x89, b'P', b'N', b'G', 0x00, 0xff];
    Mock::given(http_method("GET"))
        .and(path(format!("/pds/{DID}/xrpc/com.atproto.space.getBlob")))
        .and(query_param("cid", "bafkreiblob"))
        .respond_with(
            ResponseTemplate::new(200)
                .insert_header("content-type", "image/png")
                .insert_header("x-content-type-options", "nosniff")
                .insert_header("content-security-policy", "default-src 'none'; sandbox")
                .set_body_bytes(png.to_vec()),
        )
        .expect(1)
        .mount(&app.mock_server)
        .await;

    let uri = format!(
        "/xrpc/com.atproto.space.getBlob?space={}&repo={}&cid=bafkreiblob",
        encode(PERSONAL),
        encode(DID),
    );
    let resp = app
        .router
        .clone()
        .oneshot(dpop_request("GET", &uri, &client_key, &dpop_key, None))
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    assert_eq!(resp.headers()["content-type"], "image/png");
    assert_eq!(resp.headers()["x-content-type-options"], "nosniff");
    assert_eq!(
        resp.headers()["content-security-policy"],
        "default-src 'none'; sandbox"
    );
    let body = resp.into_body().collect().await.unwrap().to_bytes();
    assert_eq!(&body[..], png);
}

/// HappyView's own name for the delegation token is forwarded under the
/// protocol name, since the PDS knows only that one.
#[tokio::test]
#[serial]
async fn a_legacy_name_is_forwarded_as_the_protocol_method() {
    common::require_db!();
    let (app, client_key, dpop_key, _issuer) = app_with_session().await;

    Mock::given(http_method("GET"))
        .and(path(format!(
            "/pds/{DID}/xrpc/com.atproto.space.getDelegationToken"
        )))
        .and(query_param("space", PERSONAL))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({ "token": "tok" })))
        .expect(1)
        .mount(&app.mock_server)
        .await;

    let uri = format!(
        "/xrpc/dev.happyview.space.getMemberGrant?space={}",
        encode(PERSONAL)
    );
    let resp = app
        .router
        .clone()
        .oneshot(dpop_request("GET", &uri, &client_key, &dpop_key, None))
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    assert_eq!(response_json(resp).await["token"], "tok");
}

/// Forwarding goes to the caller's PDS under either routing: the spec puts
/// these methods there, whatever this instance does with unknown NSIDs.
#[tokio::test]
#[serial]
async fn forwarding_ignores_the_unknown_method_routing() {
    common::require_db!();
    let (app, client_key, dpop_key, _issuer) = app_with_session().await;
    set_routing(&app, ProxyRouting::Authority);

    Mock::given(http_method("GET"))
        .and(path(format!(
            "/pds/{DID}/xrpc/com.atproto.space.listRecords"
        )))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({ "records": [] })))
        .expect(1)
        .mount(&app.mock_server)
        .await;

    let uri = format!(
        "/xrpc/com.atproto.space.listRecords?space={}&repo={}&collection=com.example.bookmark",
        encode(PERSONAL),
        encode(DID),
    );
    let resp = app
        .router
        .clone()
        .oneshot(dpop_request("GET", &uri, &client_key, &dpop_key, None))
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
}

/// A space HappyView hosts is still answered by HappyView: nothing reaches
/// the PDS.
#[tokio::test]
#[serial]
async fn a_hosted_space_is_not_forwarded() {
    common::require_db!();
    let (app, client_key, dpop_key, _issuer) = app_with_session().await;

    let now = now_rfc3339();
    let space = Space {
        id: uuid::Uuid::new_v4().to_string(),
        did: DID.into(),
        authority_did: DID.into(),
        creator_did: DID.into(),
        type_nsid: "com.example.hosted".into(),
        skey: "main".into(),
        display_name: None,
        description: None,
        read_policy: Policy::MemberList,
        write_policy: Policy::MemberList,
        app_access: AppAccess::Open,
        config: SpaceConfig::default(),
        revision: None,
        created_at: now.clone(),
        updated_at: now,
    };
    spaces_db::create_space(&app.state.db, app.state.db_backend, &space)
        .await
        .expect("seed space");

    Mock::given(http_method("GET"))
        .and(path(format!("/pds/{DID}/xrpc/com.atproto.space.getRecord")))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({})))
        .expect(0)
        .mount(&app.mock_server)
        .await;

    let hosted = format!("at:space/{DID}/com.example.hosted/main");
    let uri = format!(
        "/xrpc/com.atproto.space.getRecord?space={}&repo={}&collection=com.example.note&rkey=missing",
        encode(&hosted),
        encode(DID),
    );
    let resp = app
        .router
        .clone()
        .oneshot(dpop_request("GET", &uri, &client_key, &dpop_key, None))
        .await
        .unwrap();
    // The local handler answers; the record doesn't exist.
    assert_ne!(resp.status(), StatusCode::OK);
}

/// With nobody signed in there is no PDS to forward to, so the call is
/// answered as it always was.
#[tokio::test]
#[serial]
async fn an_anonymous_call_is_not_forwarded() {
    common::require_db!();
    let app = TestApp::new_with_encryption().await;
    enable_spaces(&app).await;
    set_routing(&app, ProxyRouting::ServiceProxy);

    Mock::given(http_method("GET"))
        .and(path(format!("/pds/{DID}/xrpc/com.atproto.space.getRecord")))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({})))
        .expect(0)
        .mount(&app.mock_server)
        .await;

    let uri = format!(
        "/xrpc/com.atproto.space.getRecord?space={}&repo={}&collection=com.example.bookmark&rkey=a",
        encode(PERSONAL),
        encode(DID),
    );
    let req = Request::builder()
        .method("GET")
        .uri(uri)
        .header("host", "127.0.0.1:0")
        .body(Body::empty())
        .unwrap();
    let resp = app.router.clone().oneshot(req).await.unwrap();
    assert_ne!(resp.status(), StatusCode::OK);
}

/// A dashboard session is answered by the handler as before: HappyView may
/// hold no PDS session for the account.
#[tokio::test]
#[serial]
async fn a_cookie_session_is_answered_as_before() {
    common::require_db!();
    let app = TestApp::new_with_encryption().await;
    enable_spaces(&app).await;
    set_routing(&app, ProxyRouting::ServiceProxy);

    let uri = format!(
        "/xrpc/com.atproto.space.getRecord?space={}&repo={}&collection=com.example.bookmark&rkey=a",
        encode(PERSONAL),
        encode(DID),
    );
    let (name, value) = common::auth::admin_cookie_header(DID, &app.state.cookie_key);
    let req = Request::builder()
        .method("GET")
        .uri(uri)
        .header("host", "127.0.0.1:0")
        .header(name, value)
        .body(Body::empty())
        .unwrap();
    let resp = app.router.clone().oneshot(req).await.unwrap();
    let status = resp.status();
    let body = response_json(resp).await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{body}");
    assert_eq!(body["error"], "Space not found", "{body}");
}

/// A space-host method isn't the caller's PDS's to answer, so it isn't
/// forwarded even for a signed-in caller.
#[tokio::test]
#[serial]
async fn a_space_host_method_is_not_forwarded() {
    common::require_db!();
    let (app, client_key, dpop_key, _issuer) = app_with_session().await;

    Mock::given(http_method("POST"))
        .and(path(format!(
            "/pds/{DID}/xrpc/com.atproto.space.authorizeSpaceSync"
        )))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({})))
        .expect(0)
        .mount(&app.mock_server)
        .await;

    let body = json!({ "space": PERSONAL, "credentialKey": "did:key:zDnaexample" });
    let resp = app
        .router
        .clone()
        .oneshot(dpop_request(
            "POST",
            "/xrpc/com.atproto.space.authorizeSpaceSync",
            &client_key,
            &dpop_key,
            Some(&body),
        ))
        .await
        .unwrap();
    assert_ne!(resp.status(), StatusCode::OK);
}

/// A space named in the `at://` form is sent in the `at:space/` form first,
/// and in its own form once if the PDS refuses that one as malformed.
#[tokio::test]
#[serial]
async fn a_legacy_space_uri_is_sent_in_the_form_the_pds_takes() {
    common::require_db!();
    let (app, client_key, dpop_key, _issuer) = app_with_session().await;
    let legacy = format!("at://{DID}/space/com.example.bookmarks/self");

    Mock::given(http_method("GET"))
        .and(path(format!("/pds/{DID}/xrpc/com.atproto.space.getRecord")))
        .and(query_param("space", PERSONAL))
        .respond_with(ResponseTemplate::new(400).set_body_json(json!({
            "error": "InvalidRequest",
            "message": "Invalid space uri: params/space must be a valid space-ref",
        })))
        .expect(1)
        .mount(&app.mock_server)
        .await;
    Mock::given(http_method("GET"))
        .and(path(format!("/pds/{DID}/xrpc/com.atproto.space.getRecord")))
        .and(query_param("space", legacy.as_str()))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({ "cid": "bafyreilegacy" })))
        .expect(1)
        .mount(&app.mock_server)
        .await;

    let uri = format!(
        "/xrpc/com.atproto.space.getRecord?space={}&repo={}&collection=com.example.bookmark&rkey=a",
        encode(&legacy),
        encode(DID),
    );
    let resp = app
        .router
        .clone()
        .oneshot(dpop_request("GET", &uri, &client_key, &dpop_key, None))
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    assert_eq!(response_json(resp).await["cid"], "bafyreilegacy");
}

/// HappyView's `getBlob` took no `repo`; the caller's own is the one their
/// PDS serves them, so it is filled in.
#[tokio::test]
#[serial]
async fn a_legacy_get_blob_without_a_repo_names_the_callers() {
    common::require_db!();
    let (app, client_key, dpop_key, _issuer) = app_with_session().await;

    Mock::given(http_method("GET"))
        .and(path(format!("/pds/{DID}/xrpc/com.atproto.space.getBlob")))
        .and(query_param("repo", DID))
        .and(query_param("cid", "bafkreiblob"))
        .respond_with(
            ResponseTemplate::new(200)
                .insert_header("content-type", "text/html")
                .set_body_string("<script>alert(1)</script>"),
        )
        .expect(1)
        .mount(&app.mock_server)
        .await;

    let uri = format!(
        "/xrpc/dev.happyview.space.getBlob?space={}&cid=bafkreiblob",
        encode(PERSONAL)
    );
    let resp = app
        .router
        .clone()
        .oneshot(dpop_request("GET", &uri, &client_key, &dpop_key, None))
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    // A non-JSON answer is never sniffed or run, whatever the PDS sent.
    assert_eq!(resp.headers()["x-content-type-options"], "nosniff");
    assert_eq!(
        resp.headers()["content-security-policy"],
        "default-src 'none'; sandbox"
    );
}

/// A body too large to read its `space` from is refused as one.
#[tokio::test]
#[serial]
async fn an_oversized_body_is_payload_too_large() {
    common::require_db!();
    let (app, client_key, dpop_key, _issuer) = app_with_session().await;
    let body = json!({
        "space": PERSONAL,
        "repo": DID,
        "collection": "com.example.bookmark",
        "record": { "text": "x".repeat(3 * 1024 * 1024) },
    });
    let resp = app
        .router
        .clone()
        .oneshot(dpop_request(
            "POST",
            "/xrpc/com.atproto.space.createRecord",
            &client_key,
            &dpop_key,
            Some(&body),
        ))
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::PAYLOAD_TOO_LARGE);
}

/// The methods HappyView doesn't implement are still forwarded for a space it
/// doesn't host, under either routing.
#[tokio::test]
#[serial]
async fn an_unserved_method_is_forwarded_for_an_unhosted_space() {
    common::require_db!();
    let (app, client_key, dpop_key, _issuer) = app_with_session().await;
    set_routing(&app, ProxyRouting::Authority);

    Mock::given(http_method("POST"))
        .and(path(format!(
            "/pds/{DID}/xrpc/com.atproto.space.removeWriter"
        )))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({})))
        .expect(1)
        .mount(&app.mock_server)
        .await;
    Mock::given(http_method("GET"))
        .and(path(format!(
            "/pds/{DID}/xrpc/com.atproto.space.exportSpaceMeta"
        )))
        .and(query_param("space", PERSONAL))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({ "ok": true })))
        .expect(1)
        .mount(&app.mock_server)
        .await;

    let body = json!({ "space": PERSONAL, "repo": DID });
    let resp = app
        .router
        .clone()
        .oneshot(dpop_request(
            "POST",
            "/xrpc/com.atproto.space.removeWriter",
            &client_key,
            &dpop_key,
            Some(&body),
        ))
        .await
        .unwrap();
    let status = resp.status();
    let got = response_json(resp).await;
    assert_eq!(status, StatusCode::OK, "{got}");

    let uri = format!(
        "/xrpc/com.atproto.space.exportSpaceMeta?space={}",
        encode(PERSONAL)
    );
    let resp = app
        .router
        .clone()
        .oneshot(dpop_request("GET", &uri, &client_key, &dpop_key, None))
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
}
