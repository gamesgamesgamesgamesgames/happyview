//! Space blobs in a repo HappyView holds, end to end.
//!
//! Proposal 0016 stores a space blob on the authoring repo's host. For a
//! `polyfill` repo that is HappyView, so `uploadBlob` keeps a copy, a space
//! record holds it, and `getBlob` serves it, though the user's PDS never
//! will.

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
use wiremock::matchers::{header, method as http_method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

use common::app::TestApp;

const DID: &str = "did:plc:spaceblobcopyuser";
const TOKEN: &str = "space-blob-copy-access-token";
const SPACE_TYPE: &str = "com.example.gallery";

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
    let (client_key, dpop_key, issuer) = register_session(
        &app,
        "atproto transition:generic blob:*/* space:com.example.gallery?authority=*&collection=*",
    )
    .await;
    set_routing(&app, ProxyRouting::ServiceProxy);
    (app, client_key, dpop_key, issuer)
}

/// A space HappyView hosts, with the user as its authority and creator.
async fn seed_space(app: &TestApp) -> String {
    let now = now_rfc3339();
    let space = Space {
        id: uuid::Uuid::new_v4().to_string(),
        did: DID.into(),
        authority_did: DID.into(),
        creator_did: DID.into(),
        type_nsid: SPACE_TYPE.into(),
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
    format!("at:space/{DID}/{SPACE_TYPE}/main")
}

/// Upload `bytes` through HappyView. The mock PDS answers as a PDS does,
/// which is all it does with them: it never serves them back.
async fn upload(app: &TestApp, client_key: &str, dpop_key: &Value, bytes: &[u8]) -> Value {
    let cid = happyview::cid_verify::raw_cid(bytes).unwrap().to_string();
    let blob = json!({
        "$type": "blob",
        "ref": { "$link": cid },
        "mimeType": "image/png",
        "size": bytes.len(),
    });
    Mock::given(http_method("POST"))
        .and(path(format!("/pds/{DID}/xrpc/com.atproto.repo.uploadBlob")))
        .and(header("authorization", format!("DPoP {TOKEN}").as_str()))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({ "blob": blob })))
        .mount(&app.mock_server)
        .await;

    let path_only = "/xrpc/com.atproto.repo.uploadBlob";
    let proof = generate_dpop_proof(
        dpop_key,
        "POST",
        &format!("http://127.0.0.1:0{path_only}"),
        TOKEN,
        None,
    )
    .unwrap();
    let req = Request::builder()
        .method("POST")
        .uri(path_only)
        .header("host", "127.0.0.1:0")
        .header("x-client-key", client_key)
        .header("authorization", format!("DPoP {TOKEN}"))
        .header("dpop", proof)
        .header("content-type", "image/png")
        .body(Body::from(bytes.to_vec()))
        .unwrap();
    let resp = app.router.clone().oneshot(req).await.unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    response_json(resp).await["blob"].clone()
}

async fn create(
    app: &TestApp,
    client_key: &str,
    dpop_key: &Value,
    space: &str,
    record: Value,
) -> axum::response::Response {
    let body = json!({
        "space": space,
        "repo": DID,
        "collection": "com.example.photo",
        "record": record,
    });
    app.router
        .clone()
        .oneshot(dpop_request(
            "POST",
            "/xrpc/com.atproto.space.createRecord",
            client_key,
            dpop_key,
            Some(&body),
        ))
        .await
        .unwrap()
}

async fn get_blob(
    app: &TestApp,
    client_key: &str,
    dpop_key: &Value,
    space: &str,
    cid: &str,
) -> axum::response::Response {
    let uri = format!(
        "/xrpc/com.atproto.space.getBlob?space={}&repo={}&cid={cid}",
        urlencoding::encode(space),
        urlencoding::encode(DID),
    );
    app.router
        .clone()
        .oneshot(dpop_request("GET", &uri, client_key, dpop_key, None))
        .await
        .unwrap()
}

/// The blob's whole life in a polyfill repo: uploaded through HappyView,
/// referenced by a space record, and served by `getBlob` with the bytes as
/// uploaded, though nothing serves it from the PDS.
#[tokio::test]
#[serial]
async fn a_blob_uploaded_through_happyview_is_served_for_a_repo_it_holds() {
    common::require_db!();
    let (app, client_key, dpop_key, _issuer) = app_with_session().await;
    let space = seed_space(&app).await;

    // Nothing answers the PDS's public sync.getBlob for this blob.
    Mock::given(http_method("GET"))
        .and(path(format!("/pds/{DID}/xrpc/com.atproto.sync.getBlob")))
        .respond_with(ResponseTemplate::new(400).set_body_json(json!({ "error": "BlobNotFound" })))
        .expect(0)
        .mount(&app.mock_server)
        .await;

    let png: &[u8] = &[0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a, 0x00];
    let blob = upload(&app, &client_key, &dpop_key, png).await;
    let cid = blob["ref"]["$link"].as_str().unwrap().to_string();

    let resp = create(
        &app,
        &client_key,
        &dpop_key,
        &space,
        json!({ "$type": "com.example.photo", "image": blob }),
    )
    .await;
    let status = resp.status();
    assert!(
        status.is_success(),
        "{status}: {}",
        response_json(resp).await
    );

    let resp = get_blob(&app, &client_key, &dpop_key, &space, &cid).await;
    assert_eq!(resp.status(), StatusCode::OK);
    assert_eq!(resp.headers()["content-type"], "image/png");
    assert_eq!(resp.headers()["x-content-type-options"], "nosniff");
    let body = resp.into_body().collect().await.unwrap().to_bytes();
    assert_eq!(&body[..], png);
}

/// A record that references a blob over the instance's cap is refused, since
/// HappyView keeps no copy of one and could never serve it.
#[tokio::test]
#[serial]
async fn a_record_referencing_a_blob_over_the_cap_is_refused() {
    common::require_db!();
    let (app, client_key, dpop_key, _issuer) = app_with_session().await;
    let space = seed_space(&app).await;

    let big = json!({
        "$type": "blob",
        "ref": { "$link": "bafkreihdwdcefgh4dqkjv67uzcmw7ojee6xedzdetojuzjevtenxquvyku" },
        "mimeType": "video/mp4",
        "size": 2_000_001,
    });
    let resp = create(
        &app,
        &client_key,
        &dpop_key,
        &space,
        json!({ "$type": "com.example.photo", "image": big }),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::BAD_REQUEST);
    assert_eq!(response_json(resp).await["error"], "BlobTooLarge");
}
