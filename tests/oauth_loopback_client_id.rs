//! A loopback API client's `client_id` reaches the authorization server
//! exactly as it was registered (HAP-545).
//!
//! An atproto authorization server binds every token to the `client_id` it
//! was issued to, and refuses a refresh or revocation sent under any other
//! string ("Token was not issued to this client"), deleting the token as it
//! does. A loopback `client_id` is self-describing, so a rebuilt one (with its
//! `redirect_uri` dropped, or its parameters reordered or re-encoded) names a
//! different client.

mod common;

use axum::body::Body;
use axum::http::{Request, StatusCode};
use happyview::oauth::pds_write::generate_dpop_proof;
use http_body_util::BodyExt;
use serde_json::{Value, json};
use serial_test::serial;
use tower::ServiceExt;
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

use common::app::TestApp;

/// The scope a session registers with. Anything beyond `atproto` makes
/// registration confirm the grant with a refresh of its own.
const WIDE_SCOPE: &str = "atproto transition:generic";

/// Loopback `client_id`s as apps register them. Each must reach the
/// authorization server byte for byte.
const LOOPBACK_CLIENT_IDS: &[&str] = &[
    // No parameters: the server derives the default redirect URIs and scope.
    "http://localhost",
    // The trailing-slash form the reference server also accepts.
    "http://localhost/?scope=atproto+transition%3Ageneric",
    // Scope only, as HappyView used to rebuild every loopback client_id.
    "http://localhost?scope=atproto+transition%3Ageneric",
    // The reported shape: one redirect_uri, then the scope.
    "http://localhost?redirect_uri=http%3A%2F%2F127.0.0.1%3A3000%2Fcallback&scope=atproto+transition%3Ageneric",
    // Several redirect_uris.
    "http://localhost?redirect_uri=http%3A%2F%2F127.0.0.1%3A3000%2Fcallback&redirect_uri=http%3A%2F%2F%5B%3A%3A1%5D%3A3000%2Fcallback&scope=atproto+transition%3Ageneric",
    // Scope before redirect_uri, and %20 / unescaped `:` and `/` instead of
    // `+` / `%3A` / `%2F`.
    "http://localhost?scope=atproto%20transition:generic&redirect_uri=http://127.0.0.1:8080/cb",
    // redirect_uri without a scope: the server defaults the scope.
    "http://localhost?redirect_uri=http%3A%2F%2F127.0.0.1%2Fcallback",
];

fn post_json(uri: &str, body: &Value, headers: &[(&str, &str)]) -> Request<Body> {
    let mut builder = Request::builder()
        .method("POST")
        .uri(uri)
        .header("content-type", "application/json")
        .header("host", "127.0.0.1");
    for (name, value) in headers {
        builder = builder.header(*name, *value);
    }
    builder
        .body(Body::from(serde_json::to_vec(body).unwrap()))
        .unwrap()
}

async fn response_json(resp: axum::http::Response<Body>) -> Value {
    let body = resp.into_body().collect().await.unwrap().to_bytes();
    serde_json::from_slice(&body).unwrap_or(json!(null))
}

/// The `client_id` field of a form-encoded request body.
fn form_client_id(body: &[u8]) -> Option<String> {
    url::form_urlencoded::parse(body)
        .find(|(k, _)| k == "client_id")
        .map(|(_, v)| v.into_owned())
}

/// Register a confidential API client through the admin API, which also
/// builds its OAuth client. Returns (client_key, client_secret).
async fn create_loopback_client(app: &TestApp, client_id_url: &str) -> (String, String) {
    let (name, value) = app.admin_cookie();
    let req = Request::builder()
        .method("POST")
        .uri("/admin/api-clients")
        .header(name, value)
        .header("content-type", "application/json")
        .body(Body::from(
            json!({
                "name": "Loopback App",
                "client_id_url": client_id_url,
                "client_uri": "http://localhost",
                "redirect_uris": [],
                "scopes": WIDE_SCOPE,
                "client_type": "confidential",
            })
            .to_string(),
        ))
        .unwrap();
    let resp = app.router.clone().oneshot(req).await.unwrap();
    let status = resp.status();
    let body = response_json(resp).await;
    assert_eq!(
        status,
        StatusCode::CREATED,
        "create {client_id_url}: {body}"
    );
    (
        body["client_key"].as_str().unwrap().to_string(),
        body["client_secret"].as_str().unwrap().to_string(),
    )
}

/// An authorization server that, like the reference one, honours a token
/// request only under the `client_id` its tokens were issued to.
async fn authorization_server(issued_to: &str, scope: &str, did: &str) -> MockServer {
    let server = MockServer::start().await;
    let issuer = server.uri();
    Mock::given(method("GET"))
        .and(path("/.well-known/oauth-authorization-server"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "issuer": issuer,
            "token_endpoint": format!("{issuer}/oauth/token"),
            "revocation_endpoint": format!("{issuer}/oauth/revoke"),
        })))
        .mount(&server)
        .await;

    let expected = issued_to.to_string();
    Mock::given(method("POST"))
        .and(path("/oauth/token"))
        .and(move |req: &wiremock::Request| {
            form_client_id(&req.body).as_deref() == Some(expected.as_str())
        })
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "access_token": "rotated-access-token",
            "refresh_token": "rotated-refresh-token",
            "token_type": "DPoP",
            "expires_in": 3600,
            "sub": did,
            "scope": scope,
        })))
        .with_priority(1)
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/oauth/token"))
        .respond_with(ResponseTemplate::new(400).set_body_json(json!({
            "error": "invalid_grant",
            "error_description": "Token was not issued to this client",
        })))
        .mount(&server)
        .await;

    let expected = issued_to.to_string();
    Mock::given(method("POST"))
        .and(path("/oauth/revoke"))
        .and(move |req: &wiremock::Request| {
            form_client_id(&req.body).as_deref() == Some(expected.as_str())
        })
        .respond_with(ResponseTemplate::new(200))
        .with_priority(1)
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/oauth/revoke"))
        .respond_with(ResponseTemplate::new(400).set_body_json(json!({
            "error": "invalid_grant",
            "error_description": "Token was not issued to this client",
        })))
        .mount(&server)
        .await;

    server
}

/// The `client_id` of every request HappyView sent to `endpoint`.
async fn sent_client_ids(server: &MockServer, endpoint: &str) -> Vec<Option<String>> {
    server
        .received_requests()
        .await
        .unwrap()
        .into_iter()
        .filter(|r| r.url.path() == endpoint)
        .map(|r| form_client_id(&r.body))
        .collect()
}

struct Registered {
    client_key: String,
    dpop_key: Value,
    status: StatusCode,
    body: Value,
}

/// Provision a DPoP key for the client and register a session for `did`
/// whose tokens `auth_server` issued.
async fn register_session(
    app: &TestApp,
    client_key: &str,
    client_secret: &str,
    did: &str,
    scopes: &str,
    auth_server: &MockServer,
) -> Registered {
    let headers = [
        ("x-client-key", client_key),
        ("x-client-secret", client_secret),
    ];
    let resp = app
        .router
        .clone()
        .oneshot(post_json("/oauth/dpop-keys", &json!({}), &headers))
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::CREATED);
    let key = response_json(resp).await;

    app.mock_session_verification(did, did).await;
    app.mock_pds_names_issuer(did, &auth_server.uri()).await;

    let resp = app
        .router
        .clone()
        .oneshot(post_json(
            "/oauth/sessions",
            &json!({
                "provision_id": key["provision_id"],
                "did": did,
                "access_token": "original-access-token",
                "refresh_token": "original-refresh-token",
                "scopes": scopes,
                "issuer": auth_server.uri(),
            }),
            &headers,
        ))
        .await
        .unwrap();
    let status = resp.status();
    Registered {
        client_key: client_key.to_string(),
        dpop_key: key["dpop_key"].clone(),
        status,
        body: response_json(resp).await,
    }
}

/// The reported failure: registering a session whose scope HappyView must
/// confirm refreshes the session's token, and that refresh has to go out
/// under the registered `client_id`, for every loopback shape.
#[tokio::test]
#[serial]
async fn session_registration_refreshes_under_the_registered_loopback_client_id() {
    common::require_db!();
    let app = TestApp::new_with_encryption().await;

    for (i, client_id_url) in LOOPBACK_CLIENT_IDS.iter().enumerate() {
        let did = format!("did:plc:loopbackgrant{i}");
        let auth_server = authorization_server(client_id_url, WIDE_SCOPE, &did).await;
        let (client_key, client_secret) = create_loopback_client(&app, client_id_url).await;

        let registered = register_session(
            &app,
            &client_key,
            &client_secret,
            &did,
            WIDE_SCOPE,
            &auth_server,
        )
        .await;

        assert_eq!(
            sent_client_ids(&auth_server, "/oauth/token").await,
            vec![Some(client_id_url.to_string())],
            "{client_id_url}: the grant check's refresh must carry the registered client_id \
             (registration answered {}: {})",
            registered.status,
            registered.body
        );
        assert_eq!(
            registered.status,
            StatusCode::CREATED,
            "{client_id_url}: {}",
            registered.body
        );
    }
}

/// A loopback session registered earlier (no refresh at registration) keeps
/// refreshing once its access token lapses.
#[tokio::test]
#[serial]
async fn an_existing_loopback_session_refreshes_under_the_registered_client_id() {
    common::require_db!();
    let app = TestApp::new_with_encryption().await;
    let client_id_url = LOOPBACK_CLIENT_IDS[3];
    let did = "did:plc:loopbackexisting";

    let auth_server = authorization_server(client_id_url, "atproto", did).await;
    let (client_key, client_secret) = create_loopback_client(&app, client_id_url).await;
    let registered = register_session(
        &app,
        &client_key,
        &client_secret,
        did,
        "atproto",
        &auth_server,
    )
    .await;
    assert_eq!(
        registered.status,
        StatusCode::CREATED,
        "{}",
        registered.body
    );
    assert!(
        sent_client_ids(&auth_server, "/oauth/token")
            .await
            .is_empty(),
        "an atproto-only registration needs no refresh"
    );

    let (api_client_id, dpop_key_id): (String, String) =
        happyview::db::query_as(&happyview::db::adapt_sql(
            "SELECT api_client_id, dpop_key_id FROM happyview_dpop_sessions WHERE user_did = ?",
            app.state.db_backend,
        ))
        .bind(did)
        .fetch_one(&app.state.db)
        .await
        .unwrap();
    // The access token has lapsed, and no grant is on record.
    happyview::db::query(&happyview::db::adapt_sql(
        "UPDATE happyview_dpop_sessions SET token_expires_at = ?, granted_scope = NULL WHERE user_did = ?",
        app.state.db_backend,
    ))
    .bind((chrono::Utc::now() - chrono::Duration::minutes(5)).to_rfc3339())
    .bind(did)
    .execute(&app.state.db)
    .await
    .unwrap();

    let granted = happyview::oauth::pds_write::verified_granted_scope(
        &app.state.http,
        &app.state.db,
        app.state.db_backend,
        &app.state.config.keyring().unwrap(),
        &app.state.oauth,
        &app.state.config.plc_url,
        &api_client_id,
        did,
        &dpop_key_id,
    )
    .await
    .expect("the refresh should succeed");
    assert_eq!(granted, "atproto");
    assert_eq!(
        sent_client_ids(&auth_server, "/oauth/token").await,
        vec![Some(client_id_url.to_string())]
    );
}

/// Logging out revokes the session's token under the registered `client_id`.
#[tokio::test]
#[serial]
async fn logout_revokes_under_the_registered_loopback_client_id() {
    common::require_db!();
    let app = TestApp::new_with_encryption().await;
    let client_id_url = LOOPBACK_CLIENT_IDS[4];
    let did = "did:plc:loopbackrevoke";

    let auth_server = authorization_server(client_id_url, "atproto", did).await;
    let (client_key, client_secret) = create_loopback_client(&app, client_id_url).await;
    let registered = register_session(
        &app,
        &client_key,
        &client_secret,
        did,
        "atproto",
        &auth_server,
    )
    .await;
    assert_eq!(
        registered.status,
        StatusCode::CREATED,
        "{}",
        registered.body
    );

    let access_token = "original-access-token";
    let request_url = format!("http://127.0.0.1/oauth/sessions/{did}");
    let proof = generate_dpop_proof(
        &registered.dpop_key,
        "DELETE",
        &request_url,
        access_token,
        None,
    )
    .unwrap();
    let req = Request::builder()
        .method("DELETE")
        .uri(format!("/oauth/sessions/{did}"))
        .header("host", "127.0.0.1")
        .header("x-client-key", &registered.client_key)
        .header("authorization", format!("DPoP {access_token}"))
        .header("dpop", proof)
        .body(Body::empty())
        .unwrap();
    let resp = app.router.clone().oneshot(req).await.unwrap();
    assert_eq!(resp.status(), StatusCode::NO_CONTENT);

    assert_eq!(
        sent_client_ids(&auth_server, "/oauth/revoke").await,
        vec![Some(client_id_url.to_string())]
    );
}
