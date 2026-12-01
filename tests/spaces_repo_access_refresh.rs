//! A read through an app's session for a migration refreshes its tokens when
//! they lapse, as a write does; a sync read never does.

mod common;

use axum::body::Body;
use axum::http::{Request, StatusCode};
use happyview::db::{adapt_sql, now_rfc3339};
use happyview::spaces::repo_access::RepoAccess;
use happyview::spaces::types::*;
use http_body_util::BodyExt;
use serde_json::{Value, json};
use serial_test::serial;
use tower::ServiceExt;
use wiremock::matchers::{header, method as http_method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

use common::app::TestApp;

const DID: &str = "did:plc:repoaccessrefresh";
const GRANT: &str = "atproto space:com.example.gallery?authority=*&collection=*";
/// The token registration's own refresh hands out.
const FIRST: &str = "token-first";
/// The token a later refresh hands out.
const SECOND: &str = "token-second";

async fn response_json(resp: axum::response::Response) -> Value {
    let body = resp.into_body().collect().await.unwrap().to_bytes();
    serde_json::from_slice(&body).unwrap_or(Value::Null)
}

/// An authorization server whose first refresh answers `FIRST` and every
/// later one `SECOND`.
async fn authorization_server() -> MockServer {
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
    for (token, times) in [(FIRST, Some(1)), (SECOND, None)] {
        let mock = Mock::given(http_method("POST"))
            .and(path("/oauth/token"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "access_token": token,
                "refresh_token": format!("{token}-refresh"),
                "token_type": "DPoP",
                "expires_in": 3600,
                "sub": DID,
                "scope": GRANT,
            })));
        match times {
            Some(n) => mock.up_to_n_times(n).with_priority(1).mount(&server).await,
            None => mock.with_priority(2).mount(&server).await,
        }
    }
    server
}

/// Register an app's session for `DID`, and answer its client id and key id.
async fn register(app: &TestApp, issuer: &MockServer) -> (String, String) {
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
    let key = response_json(resp).await;
    let resp = app
        .router
        .clone()
        .oneshot(post(
            "/oauth/sessions",
            json!({
                "provision_id": key["provision_id"],
                "did": DID,
                "access_token": "token-registered",
                "refresh_token": "token-registered-refresh",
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
    let (dpop_key_id,): (String,) = happyview::db::query_as(&adapt_sql(
        "SELECT dpop_key_id FROM happyview_dpop_sessions WHERE api_client_id = ? AND user_did = ?",
        app.state.db_backend,
    ))
    .bind(&client_id)
    .bind(DID)
    .fetch_one(&app.state.db)
    .await
    .unwrap();
    (client_id, dpop_key_id)
}

fn space() -> Space {
    let now = now_rfc3339();
    Space {
        id: "sp-refresh".into(),
        did: DID.into(),
        authority_did: DID.into(),
        creator_did: DID.into(),
        type_nsid: "com.example.gallery".into(),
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
    }
}

async fn set_expiry(app: &TestApp, dpop_key_id: &str, expires_at: Option<&str>) {
    happyview::db::query(&adapt_sql(
        "UPDATE happyview_dpop_sessions SET token_expires_at = ? WHERE dpop_key_id = ?",
        app.state.db_backend,
    ))
    .bind(expires_at)
    .bind(dpop_key_id)
    .execute(&app.state.db)
    .await
    .unwrap();
}

#[tokio::test]
#[serial]
async fn a_lapsed_token_is_refreshed_for_a_migrations_read() {
    common::require_db!();
    let app = TestApp::new_with_encryption().await;
    let issuer = authorization_server().await;
    app.mock_session_verification(DID, DID).await;
    Mock::given(http_method("GET"))
        .and(path(format!(
            "/pds/{DID}/.well-known/oauth-protected-resource"
        )))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_json(json!({ "authorization_servers": [issuer.uri()] })),
        )
        .mount(&app.mock_server)
        .await;
    // The PDS takes only the refreshed token.
    let list = format!("/pds/{DID}/xrpc/com.atproto.space.listRepoOps");
    Mock::given(http_method("GET"))
        .and(path(list.clone()))
        .and(header("authorization", format!("DPoP {SECOND}").as_str()))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({ "ops": [] })))
        .with_priority(1)
        .mount(&app.mock_server)
        .await;
    Mock::given(http_method("GET"))
        .and(path(list))
        .respond_with(
            ResponseTemplate::new(401)
                .set_body_json(json!({ "error": "ExpiredToken", "message": "expired" })),
        )
        .with_priority(2)
        .mount(&app.mock_server)
        .await;

    let (api_client_id, dpop_key_id) = register(&app, &issuer).await;
    let access = RepoAccess::ApiClient {
        api_client_id,
        dpop_key_id: dpop_key_id.clone(),
        pds: format!("{}/pds/{DID}", app.mock_server.uri()),
    };
    let params = [
        ("space", "at:space/x".to_string()),
        ("repo", DID.to_string()),
    ];
    let read = |refreshing: bool| {
        let (access, space, params) = (&access, space(), &params);
        let state = &app.state;
        async move {
            if refreshing {
                access
                    .get_json_refreshing(
                        state,
                        &space,
                        DID,
                        "com.atproto.space.listRepoOps",
                        params,
                        Vec::new(),
                    )
                    .await
            } else {
                access
                    .get_json(
                        state,
                        &space,
                        DID,
                        "com.atproto.space.listRepoOps",
                        params,
                        Vec::new(),
                    )
                    .await
            }
        }
    };

    // A sync read never refreshes: the lapsed token is refused.
    assert!(read(false).await.is_err());

    // Refused by the PDS though its expiry hasn't passed: refreshed, and
    // read again.
    let (body, _) = read(true).await.expect("refreshed and read");
    assert_eq!(body, json!({ "ops": [] }));

    // Past its expiry, or with none on record: refreshed before the read.
    for expiry in [Some("2020-01-01T00:00:00+00:00"), None] {
        set_expiry(&app, &dpop_key_id, expiry).await;
        let (body, _) = read(true).await.expect("refreshed and read");
        assert_eq!(body, json!({ "ops": [] }));
        let (expires_at,): (Option<String>,) = happyview::db::query_as(&adapt_sql(
            "SELECT token_expires_at FROM happyview_dpop_sessions WHERE dpop_key_id = ?",
            app.state.db_backend,
        ))
        .bind(&dpop_key_id)
        .fetch_one(&app.state.db)
        .await
        .unwrap();
        let expires_at = chrono::DateTime::parse_from_rfc3339(&expires_at.unwrap()).unwrap();
        assert!(
            expires_at > chrono::Utc::now(),
            "the refresh recorded a new expiry"
        );
    }
}
