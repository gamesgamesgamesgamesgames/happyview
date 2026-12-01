//! An API-client session that may move a user's polyfill repo to their PDS
//! enqueues the migration when it is registered, and when it is used (HAP-582).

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

const DID: &str = "did:plc:migrationtriggeruser";
const TOKEN: &str = "migration-trigger-access-token";
const SPACE_TYPE: &str = "com.example.gallery";
const COLLECTION: &str = "com.example.gallery.photo";
/// A grant that lets an app create the repo's records in the space.
const GRANT: &str = "atproto space:com.example.gallery?collection=*";

async fn response_json(resp: axum::response::Response) -> Value {
    let body = resp.into_body().collect().await.unwrap().to_bytes();
    serde_json::from_slice(&body).unwrap_or(Value::Null)
}

async fn set_flag(app: &TestApp, key: &str) {
    let (name, value) = app.admin_cookie();
    let req = Request::builder()
        .method("PUT")
        .uri(format!("/admin/settings/{key}"))
        .header(name, value)
        .header("content-type", "application/json")
        .body(Body::from(json!({ "value": "true" }).to_string()))
        .unwrap();
    let status = app.router.clone().oneshot(req).await.unwrap().status();
    assert!(status.is_success(), "failed to set {key}: {status}");
}

/// An authorization server that grants `scope` on every refresh, named by
/// the mock PDS.
async fn authorization_server(app: &TestApp, scope: &str) -> MockServer {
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
            "refresh_token": "migration-trigger-refresh-rotated",
            "token_type": "DPoP",
            "expires_in": 3600,
            "sub": DID,
            "scope": scope,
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

/// Register a session granted `GRANT`, and answer its client key, DPoP key and
/// authorization server (kept so it keeps running).
async fn register_session(app: &TestApp) -> (String, Value, MockServer) {
    let issuer = authorization_server(app, GRANT).await;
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

    // The user's DID document, naming their PDS and a `#atproto_kem` key, as
    // an account ready to receive its space repos. Mounted ahead of the one
    // session verification serves, which names no key.
    let kem = {
        use p256::elliptic_curve::sec1::ToSec1Point;
        let key = p256::SecretKey::from_slice(&[0x11u8; 32]).unwrap();
        let mut bytes = vec![0x80, 0x24];
        bytes.extend_from_slice(key.public_key().to_sec1_point(true).as_bytes());
        multibase::encode(multibase::Base::Base58Btc, bytes)
    };
    Mock::given(http_method("GET"))
        .and(path(format!("/{DID}")))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "id": DID,
            "verificationMethod": [{
                "id": format!("{DID}#atproto_kem"),
                "type": "Multikey",
                "controller": DID,
                "publicKeyMultibase": kem,
            }],
            "service": [{
                "id": "#atproto_pds",
                "type": "AtprotoPersonalDataServer",
                "serviceEndpoint": pds_url(app),
            }],
        })))
        .with_priority(1)
        .mount(&app.mock_server)
        .await;
    app.mock_session_verification(DID, DID).await;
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
                "refresh_token": "migration-trigger-refresh-token",
                "expires_at": (chrono::Utc::now() + chrono::Duration::hours(1)).to_rfc3339(),
                "scopes": GRANT,
                "pds_url": pds_url(app),
                "issuer": issuer.uri(),
            }))
            .unwrap(),
        ))
        .unwrap();
    let resp = app.router.clone().oneshot(session_req).await.unwrap();
    let status = resp.status();
    let body = response_json(resp).await;
    assert_eq!(status, StatusCode::CREATED, "registration failed: {body}");
    (client_key, dpop_key, issuer)
}

fn pds_url(app: &TestApp) -> String {
    format!("{}/pds/{DID}", app.mock_server.uri())
}

/// The user's PDS, detected as serving spaces.
async fn pds_with_spaces(app: &TestApp) {
    happyview::db::query(&adapt_sql(
        "INSERT INTO happyview_space_pds_verdicts (pds_endpoint, did, verdict, checked_at) VALUES (?, '', 'present', ?)",
        app.state.db_backend,
    ))
    .bind(pds_url(app))
    .bind(now_rfc3339())
    .execute(&app.state.db)
    .await
    .unwrap();
}

/// A space the user is the authority of, where HappyView holds their repo
/// (`polyfill`) with one record.
async fn seed_polyfill_repo(app: &TestApp) -> Space {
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
            uri: format!("at://{DID}/space/{SPACE_TYPE}/main/{DID}/{COLLECTION}/r1"),
            space_id: space.id.clone(),
            author_did: DID.into(),
            collection: COLLECTION.into(),
            rkey: "r1".into(),
            record: json!({ "$type": COLLECTION }),
            cid: "bafyreib2rxk3rh6kzwq".into(),
            indexed_at: now,
        },
    )
    .await
    .unwrap();
    space
}

/// The migration jobs for the user, with the session they carry, once at
/// least `want` are there or a few seconds have passed: the check runs in
/// the background.
async fn jobs(app: &TestApp, want: usize) -> Vec<(Option<String>, Option<String>)> {
    let sql = adapt_sql(
        "SELECT api_client_id, dpop_key_id FROM happyview_jobs WHERE job_type = ? AND created_by = ?",
        app.state.db_backend,
    );
    let mut found = Vec::new();
    for _ in 0..50 {
        found = happyview::db::query_as(&sql)
            .bind(happyview::jobs::native::migrate_space_repo::JOB_TYPE)
            .bind(DID)
            .fetch_all(&app.state.db)
            .await
            .unwrap();
        if found.len() >= want {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
    found
}

async fn new_app() -> TestApp {
    let mut app = TestApp::new_with_encryption().await;
    app.state.config.public_url = "http://hv.test".into();
    app.rebuild_router();
    set_flag(&app, "feature.spaces_enabled").await;
    set_flag(&app, "feature.spaces_pds_migration").await;
    app
}

#[tokio::test]
#[serial]
async fn registering_a_session_that_may_migrate_enqueues_the_migration() {
    common::require_db!();
    let app = new_app().await;
    seed_polyfill_repo(&app).await;
    pds_with_spaces(&app).await;

    let (_client_key, _dpop_key, _issuer) = register_session(&app).await;

    let found = jobs(&app, 1).await;
    assert_eq!(found.len(), 1, "one migration for the one polyfill repo");
    assert!(
        found[0].0.is_some() && found[0].1.is_some(),
        "the job carries the session"
    );
}

#[tokio::test]
#[serial]
async fn using_a_session_checks_it_again() {
    common::require_db!();
    let app = new_app().await;
    let (client_key, dpop_key, _issuer) = register_session(&app).await;
    // Nothing to move at registration.
    assert!(jobs(&app, 1).await.is_empty());

    // The user's PDS gains spaces, with their repo still here.
    seed_polyfill_repo(&app).await;
    pds_with_spaces(&app).await;
    happyview::spaces::migration_trigger::forget_checks();

    let request_url = "http://127.0.0.1:0/xrpc/com.example.test.getStuff";
    let proof = generate_dpop_proof(&dpop_key, "GET", request_url, TOKEN, None).unwrap();
    let req = Request::builder()
        .method("GET")
        .uri("/xrpc/com.example.test.getStuff")
        .header("host", "127.0.0.1:0")
        .header("x-client-key", &client_key)
        .header("authorization", format!("DPoP {TOKEN}"))
        .header("dpop", proof)
        .body(Body::empty())
        .unwrap();
    let resp = app.router.clone().oneshot(req).await.unwrap();
    assert_ne!(resp.status(), StatusCode::UNAUTHORIZED);

    assert_eq!(jobs(&app, 1).await.len(), 1);
}
