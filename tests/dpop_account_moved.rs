mod common;

use axum::body::Body;
use axum::http::{Request, StatusCode};
use http_body_util::BodyExt;
use serde_json::json;
use serial_test::serial;
use tower::ServiceExt;
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

use happyview::error::AppError;

fn post_json_with_headers(
    uri: &str,
    body: &serde_json::Value,
    headers: Vec<(&str, &str)>,
) -> Request<Body> {
    let mut builder = Request::builder()
        .method("POST")
        .uri(uri)
        .header("content-type", "application/json")
        .header("host", "127.0.0.1");
    for (name, value) in headers {
        builder = builder.header(name, value);
    }
    builder
        .body(Body::from(serde_json::to_vec(body).unwrap()))
        .unwrap()
}

fn account_deactivated() -> ResponseTemplate {
    ResponseTemplate::new(401).set_body_json(json!({
        "error": "AccountDeactivated",
        "message": "Account is deactivated",
    }))
}

/// A session registered for `did`, whose DID document names the PDS
/// [`common::app::TestApp::mock_session_verification`] mocks. Answers the API
/// client's id and the session's DPoP key id.
async fn registered_session(app: &common::app::TestApp, did: &str) -> (String, String) {
    let (client_key, client_secret, client_id) = app.create_api_client("confidential", None).await;
    let auth_server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/.well-known/oauth-authorization-server"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "issuer": auth_server.uri(),
            "token_endpoint": format!("{}/oauth/token", auth_server.uri()),
        })))
        .mount(&auth_server)
        .await;

    let key_resp = app
        .router
        .clone()
        .oneshot(post_json_with_headers(
            "/oauth/dpop-keys",
            &json!({}),
            vec![
                ("x-client-key", &client_key),
                ("x-client-secret", &client_secret),
            ],
        ))
        .await
        .unwrap();
    assert_eq!(key_resp.status(), StatusCode::CREATED);
    let body = key_resp.into_body().collect().await.unwrap().to_bytes();
    let body: serde_json::Value = serde_json::from_slice(&body).unwrap();
    let provision_id = body["provision_id"].as_str().unwrap().to_string();

    app.mock_session_verification(did, did).await;
    app.mock_pds_names_issuer(did, &auth_server.uri()).await;

    let session_resp = app
        .router
        .clone()
        .oneshot(post_json_with_headers(
            "/oauth/sessions",
            &json!({
                "provision_id": provision_id,
                "did": did,
                "access_token": "access-token",
                "refresh_token": "refresh-token",
                "scopes": "atproto",
                "issuer": auth_server.uri(),
            }),
            vec![
                ("x-client-key", &client_key),
                ("x-client-secret", &client_secret),
            ],
        ))
        .await
        .unwrap();
    let status = session_resp.status();
    let body = session_resp.into_body().collect().await.unwrap().to_bytes();
    assert_eq!(
        status,
        StatusCode::CREATED,
        "{}",
        String::from_utf8_lossy(&body)
    );

    let (dpop_key_id,): (String,) = happyview::db::query_as(&happyview::db::adapt_sql(
        "SELECT dpop_key_id FROM happyview_dpop_sessions WHERE user_did = ?",
        app.state.db_backend,
    ))
    .bind(did)
    .fetch_one(&app.state.db)
    .await
    .unwrap();
    (client_id, dpop_key_id)
}

async fn create_record(
    app: &common::app::TestApp,
    did: &str,
    client_id: &str,
    dpop_key_id: &str,
) -> Result<reqwest::Response, AppError> {
    let keyring = happyview::plugin::encryption::Keyring::from(
        app.state.config.token_encryption_key.unwrap(),
    );
    happyview::oauth::pds_write::dpop_pds_post(
        &app.state.http,
        &app.state.db,
        app.state.db_backend,
        &keyring,
        &app.state.oauth,
        &app.state.config.plc_url,
        client_id,
        did,
        dpop_key_id,
        "com.atproto.repo.createRecord",
        &json!({"repo": did, "collection": "com.example.note", "record": {}}),
    )
    .await
}

/// The session's PDS deactivated the account after it moved, and the DID
/// document names the new one: the write is refused as a move, so the caller
/// knows to sign in again rather than retry.
#[tokio::test]
#[serial]
async fn a_write_to_the_pds_an_account_left_is_refused_as_a_move() {
    common::require_db!();
    let app = common::app::TestApp::new_with_encryption().await;
    let did = "did:plc:movedsubject";
    let (client_id, dpop_key_id) = registered_session(&app, did).await;

    let old_pds = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/xrpc/com.atproto.repo.createRecord"))
        .respond_with(account_deactivated())
        .mount(&old_pds)
        .await;
    happyview::db::query(&happyview::db::adapt_sql(
        "UPDATE happyview_dpop_sessions SET pds_url = ? WHERE user_did = ?",
        app.state.db_backend,
    ))
    .bind(old_pds.uri())
    .bind(did)
    .execute(&app.state.db)
    .await
    .unwrap();

    match create_record(&app, did, &client_id, &dpop_key_id).await {
        Err(AppError::XrpcError { status, code, .. }) => {
            assert_eq!(status, StatusCode::UNAUTHORIZED);
            assert_eq!(code, happyview::oauth::pds_write::ACCOUNT_MOVED);
        }
        Err(other) => panic!("expected AccountMoved, got {other}"),
        Ok(resp) => panic!("expected AccountMoved, got HTTP {}", resp.status()),
    }
}

/// An account deactivated at the PDS its DID document still names has not
/// moved, so the PDS's own answer reaches the caller unchanged.
#[tokio::test]
#[serial]
async fn a_deactivated_account_that_has_not_moved_gets_the_pds_answer() {
    common::require_db!();
    let app = common::app::TestApp::new_with_encryption().await;
    let did = "did:plc:deactivatedsubject";
    let (client_id, dpop_key_id) = registered_session(&app, did).await;

    Mock::given(method("POST"))
        .and(path(format!(
            "/pds/{did}/xrpc/com.atproto.repo.createRecord"
        )))
        .respond_with(account_deactivated())
        .mount(&app.mock_server)
        .await;

    let resp = create_record(&app, did, &client_id, &dpop_key_id)
        .await
        .expect("the PDS's answer is relayed");
    assert_eq!(resp.status(), reqwest::StatusCode::UNAUTHORIZED);
    let body: serde_json::Value = resp.json().await.unwrap();
    assert_eq!(body["error"], "AccountDeactivated");
}
