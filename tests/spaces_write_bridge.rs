//! A write to a repo that lives on its author's PDS is forwarded there with
//! the calling app's own session for the author, never another app's
//! (HAP-583).

mod common;

use axum::body::Body;
use axum::http::{Request, StatusCode};
use happyview::db::{adapt_sql, now_rfc3339};
use happyview::oauth::pds_write::generate_dpop_proof;
use happyview::spaces::db as spaces_db;
use happyview::spaces::types::*;
use http_body_util::BodyExt;
use serde_json::{Value, json};
use serial_test::serial;
use tower::ServiceExt;
use wiremock::matchers::{method as http_method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

use common::app::TestApp;

const DID: &str = "did:plc:writebridgeuser";
const SPACE_TYPE: &str = "com.example.gallery";
const GRANT: &str = "atproto space:com.example.gallery?authority=*&collection=*";

async fn response_json(resp: axum::response::Response) -> Value {
    let body = resp.into_body().collect().await.unwrap().to_bytes();
    serde_json::from_slice(&body).unwrap_or(Value::Null)
}

/// An authorization server that answers every refresh with `token`, granting
/// `GRANT`.
async fn authorization_server(token: &str) -> MockServer {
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
            "access_token": token,
            "refresh_token": format!("{token}-refresh-rotated"),
            "token_type": "DPoP",
            "expires_in": 3600,
            "sub": DID,
            "scope": GRANT,
        })))
        .mount(&server)
        .await;
    server
}

/// An app with a session for `DID` granted `GRANT`, using `token`. Answers
/// its client key and DPoP key.
async fn app_session(app: &TestApp, issuer: &MockServer, token: &str) -> (String, Value) {
    let (client_key, client_secret, client_id) = app.create_api_client("confidential", None).await;
    happyview::db::query(&adapt_sql(
        "UPDATE happyview_api_clients SET scopes = ? WHERE id = ?",
        app.state.db_backend,
    ))
    .bind(GRANT)
    .bind(&client_id)
    .execute(&app.state.db)
    .await
    .unwrap();
    let post = |uri: &str, body: Value| {
        Request::builder()
            .method("POST")
            .uri(uri)
            .header("content-type", "application/json")
            .header("host", "127.0.0.1")
            .header("x-client-key", &client_key)
            .header("x-client-secret", &client_secret)
            .body(Body::from(body.to_string()))
            .unwrap()
    };
    let resp = app
        .router
        .clone()
        .oneshot(post("/oauth/dpop-keys", json!({})))
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::CREATED);
    let key_body = response_json(resp).await;
    let resp = app
        .router
        .clone()
        .oneshot(post(
            "/oauth/sessions",
            json!({
                "provision_id": key_body["provision_id"],
                "did": DID,
                "access_token": token,
                "refresh_token": format!("{token}-refresh"),
                "expires_at": (chrono::Utc::now() + chrono::Duration::hours(1)).to_rfc3339(),
                "scopes": GRANT,
                "pds_url": format!("{}/pds/{DID}", app.mock_server.uri()),
                "issuer": issuer.uri(),
            }),
        ))
        .await
        .unwrap();
    let status = resp.status();
    let body = response_json(resp).await;
    assert_eq!(status, StatusCode::CREATED, "registration failed: {body}");
    (client_key, key_body["dpop_key"].clone())
}

/// A space the user is the authority of, whose repo lives on their PDS.
async fn native_space(app: &TestApp) -> Space {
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
        .unwrap();
    let mut conn = app.state.db.acquire().await.unwrap();
    let mut repo =
        spaces_db::get_or_create_repo_state(&mut conn, app.state.db_backend, &space.id, DID)
            .await
            .unwrap();
    repo.host_mode = happyview::spaces::host_mode::HostMode::Native;
    spaces_db::update_repo_state(&mut *conn, app.state.db_backend, &repo)
        .await
        .unwrap();
    space
}

#[tokio::test]
#[serial]
async fn an_apps_write_goes_out_with_its_own_session() {
    common::require_db!();
    let mut app = TestApp::new_with_encryption().await;
    app.state.config.public_url = "http://hv.test".into();
    app.rebuild_router();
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

    let (issuer_a, issuer_b) = (
        authorization_server("token-app-a").await,
        authorization_server("token-app-b").await,
    );
    app.mock_session_verification(DID, DID).await;
    Mock::given(http_method("GET"))
        .and(path(format!(
            "/pds/{DID}/.well-known/oauth-protected-resource"
        )))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "authorization_servers": [issuer_a.uri(), issuer_b.uri()],
        })))
        .mount(&app.mock_server)
        .await;
    Mock::given(http_method("POST"))
        .and(path(format!(
            "/pds/{DID}/xrpc/com.atproto.space.createRecord"
        )))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "uri": format!("at://{DID}/space/{SPACE_TYPE}/main/{DID}/com.example.photo/r1"),
            "cid": "bafyreib2rxk3rh6kzwq",
        })))
        .mount(&app.mock_server)
        .await;

    // App B calls; app A holds the newer session, which a choice by recency
    // would take.
    let (client_key_b, dpop_b) = app_session(&app, &issuer_b, "token-app-b").await;
    tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    let (_key_a, _dpop_a) = app_session(&app, &issuer_a, "token-app-a").await;
    native_space(&app).await;

    let body = json!({
        "space": format!("at:space/{DID}/{SPACE_TYPE}/main"),
        "repo": DID,
        "collection": "com.example.photo",
        "record": { "$type": "com.example.photo", "text": "hi" },
    });
    let request_url = "http://127.0.0.1:0/xrpc/com.atproto.space.createRecord";
    let proof = generate_dpop_proof(&dpop_b, "POST", request_url, "token-app-b", None).unwrap();
    let req = Request::builder()
        .method("POST")
        .uri("/xrpc/com.atproto.space.createRecord")
        .header("host", "127.0.0.1:0")
        .header("x-client-key", &client_key_b)
        .header("authorization", "DPoP token-app-b")
        .header("dpop", proof)
        .header("content-type", "application/json")
        .body(Body::from(body.to_string()))
        .unwrap();
    let resp = app.router.clone().oneshot(req).await.unwrap();
    let status = resp.status();
    let answer = response_json(resp).await;
    assert!(status.is_success(), "{status}: {answer}");

    let writes: Vec<_> = app
        .mock_server
        .received_requests()
        .await
        .unwrap()
        .into_iter()
        .filter(|r| {
            r.url
                .path()
                .ends_with("/xrpc/com.atproto.space.createRecord")
        })
        .collect();
    assert!(!writes.is_empty(), "the write reaches the PDS");
    for write in writes {
        assert_eq!(
            write
                .headers
                .get("authorization")
                .unwrap()
                .to_str()
                .unwrap(),
            "DPoP token-app-b",
            "the write goes out with the calling app's session"
        );
    }
}
