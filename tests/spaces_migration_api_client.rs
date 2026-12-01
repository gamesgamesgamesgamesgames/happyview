//! A migration enqueued for an app's session writes to the user's PDS with
//! that session: its DPoP token, never HappyView's own sign-in session, and
//! the consent it checks is that session's grant.

mod common;

use std::time::Duration;

use axum::body::Body;
use axum::http::{Request, StatusCode};
use happyview::db::{adapt_sql, now_rfc3339};
use happyview::jobs::native::migrate_space_repo::{
    Enqueued, JOB_TYPE, MigrationVia, enqueue_space_migration,
};
use happyview::spaces::db as spaces_db;
use happyview::spaces::types::*;
use http_body_util::BodyExt;
use serde_json::{Value, json};
use serial_test::serial;
use tower::ServiceExt;
use wiremock::matchers::{method as http_method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

use common::app::TestApp;
use common::workers::Workers;

const DID: &str = "did:plc:migrateapiclientuser";
const SPACE_DID: &str = "did:plc:migrateapiclientspace";
const SPACE_TYPE: &str = "com.example.gallery";
const COLLECTION: &str = "com.example.photo";
const GRANT: &str = "atproto space:com.example.gallery?authority=*&collection=*";
const TOKEN: &str = "token-for-the-app";

async fn response_json(resp: axum::response::Response) -> Value {
    let body = resp.into_body().collect().await.unwrap().to_bytes();
    serde_json::from_slice(&body).unwrap_or(Value::Null)
}

/// An authorization server that answers every refresh with `TOKEN`.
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
    Mock::given(http_method("POST"))
        .and(path("/oauth/token"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "access_token": TOKEN,
            "refresh_token": format!("{TOKEN}-refresh"),
            "token_type": "DPoP",
            "expires_in": 3600,
            "sub": DID,
            "scope": GRANT,
        })))
        .mount(&server)
        .await;
    server
}

/// Register an app's session for `DID`, granted `GRANT`, and answer its
/// (api_client_id, dpop_key_id).
async fn app_session(app: &TestApp, issuer: &MockServer) -> (String, String) {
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
                "access_token": TOKEN,
                "refresh_token": format!("{TOKEN}-refresh"),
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

    // The grant as the authorization server reported it, which the trigger
    // records before it enqueues.
    happyview::db::query(&adapt_sql(
        "UPDATE happyview_dpop_sessions SET granted_scope = ? WHERE user_did = ?",
        app.state.db_backend,
    ))
    .bind(GRANT)
    .bind(DID)
    .execute(&app.state.db)
    .await
    .unwrap();
    happyview::db::query_as(&adapt_sql(
        "SELECT api_client_id, dpop_key_id FROM happyview_dpop_sessions WHERE user_did = ?",
        app.state.db_backend,
    ))
    .bind(DID)
    .fetch_one(&app.state.db)
    .await
    .unwrap()
}

/// A space with a DID of its own, where HappyView holds `DID`'s repo with
/// one record.
async fn polyfill_repo(app: &TestApp) -> Space {
    let now = now_rfc3339();
    let space = Space {
        id: uuid::Uuid::new_v4().to_string(),
        did: SPACE_DID.into(),
        authority_did: SPACE_DID.into(),
        creator_did: DID.into(),
        type_nsid: SPACE_TYPE.into(),
        skey: format!("s{}", &uuid::Uuid::new_v4().simple().to_string()[..8]),
        display_name: None,
        description: None,
        read_policy: Policy::MemberList,
        write_policy: Policy::MemberList,
        app_access: AppAccess::Open,
        config: SpaceConfig::default(),
        revision: None,
        created_at: now.clone(),
        updated_at: now.clone(),
    };
    spaces_db::create_space(&app.state.db, app.state.db_backend, &space)
        .await
        .unwrap();
    let mut conn = app.state.db.acquire().await.unwrap();
    spaces_db::get_or_create_repo_state(&mut conn, app.state.db_backend, &space.id, DID)
        .await
        .unwrap();
    spaces_db::upsert_space_record(
        &mut conn,
        app.state.db_backend,
        &SpaceRecord {
            uri: format!(
                "at://{SPACE_DID}/space/{SPACE_TYPE}/{}/{DID}/{COLLECTION}/r1",
                space.skey
            ),
            space_id: space.id.clone(),
            author_did: DID.into(),
            collection: COLLECTION.into(),
            rkey: "r1".into(),
            record: json!({ "$type": COLLECTION, "text": "hello" }),
            cid: "bafyreib2rxk3rh6kzwq".into(),
            indexed_at: now,
        },
    )
    .await
    .unwrap();
    space
}

async fn finished(app: &TestApp, id: &str) -> (String, Option<String>, Option<String>) {
    let sql = adapt_sql(
        "SELECT status, result, error FROM happyview_jobs WHERE id = ?",
        app.state.db_backend,
    );
    for _ in 0..120 {
        let row: (String, Option<String>, Option<String>) = happyview::db::query_as(&sql)
            .bind(id)
            .fetch_one(&app.state.db)
            .await
            .unwrap();
        if matches!(row.0.as_str(), "completed" | "failed") {
            return row;
        }
        tokio::time::sleep(Duration::from_millis(250)).await;
    }
    panic!("the migration job did not finish");
}

#[tokio::test]
#[serial]
async fn a_migration_writes_with_the_session_it_was_enqueued_for() {
    common::require_db!();
    let mut app = TestApp::new_with_encryption().await;
    app.state.config.public_url = "http://hv.test".into();
    app.rebuild_router();
    let issuer = authorization_server().await;
    app.mock_session_verification(DID, DID).await;
    Mock::given(http_method("GET"))
        .and(path(format!(
            "/pds/{DID}/.well-known/oauth-protected-resource"
        )))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "authorization_servers": [issuer.uri()],
        })))
        .mount(&app.mock_server)
        .await;
    // The PDS: holds nothing in the space yet, takes writes, and has no
    // commit to show, so the run stops before handing off.
    Mock::given(http_method("GET"))
        .and(path(format!(
            "/pds/{DID}/xrpc/com.atproto.space.listRepoOps"
        )))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({ "ops": [] })))
        .mount(&app.mock_server)
        .await;
    Mock::given(http_method("POST"))
        .and(path(format!(
            "/pds/{DID}/xrpc/com.atproto.space.applyWrites"
        )))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({})))
        .mount(&app.mock_server)
        .await;

    let (api_client_id, dpop_key_id) = app_session(&app, &issuer).await;
    let space = polyfill_repo(&app).await;
    let Enqueued::New(job_id) = enqueue_space_migration(
        &app.state,
        &space.id,
        DID,
        MigrationVia::ApiClient {
            api_client_id,
            dpop_key_id,
        },
    )
    .await
    .unwrap() else {
        panic!("a new migration job");
    };

    let workers = Workers::one(&app.state);
    let (status, result, error) = finished(&app, &job_id).await;
    workers.stop().await;
    // No commit to verify: the run fails after its writes. Not for want of a
    // HappyView sign-in session, which this user has none of.
    assert_eq!(status, "failed", "{result:?} {error:?}");
    assert!(
        !error
            .as_deref()
            .unwrap_or_default()
            .contains("awaiting_authorization"),
        "{error:?}"
    );

    let writes: Vec<_> = app
        .mock_server
        .received_requests()
        .await
        .unwrap()
        .into_iter()
        .filter(|r| {
            r.url
                .path()
                .ends_with("/xrpc/com.atproto.space.applyWrites")
        })
        .collect();
    assert_eq!(writes.len(), 1, "one batch for the one record");
    let auth = writes[0]
        .headers
        .get("authorization")
        .and_then(|v| v.to_str().ok())
        .unwrap_or_default()
        .to_string();
    assert_eq!(auth, format!("DPoP {TOKEN}"));
    assert!(writes[0].headers.contains_key("dpop"));
    let body: Value = serde_json::from_slice(&writes[0].body).unwrap();
    assert_eq!(body["repo"], DID);
    assert_eq!(body["writes"][0]["rkey"], "r1");
    let _ = JOB_TYPE;
}
