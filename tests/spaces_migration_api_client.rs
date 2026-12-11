//! A migration enqueued for an app's session writes to the user's PDS with
//! that session: its DPoP token, never HappyView's own sign-in session, and
//! the consent it checks is that session's grant.

mod common;

use std::time::Duration;

use axum::body::Body;
use axum::http::{Request, StatusCode};
use happyview::db::{adapt_sql, now_rfc3339};
use happyview::jobs::native::migrate_space_repo::{
    Enqueued, MigrationVia, enqueue_space_migration,
};
use happyview::spaces::db as spaces_db;
use happyview::spaces::types::*;
use http_body_util::BodyExt;
use serde_json::{Value, json};
use serial_test::serial;
use tower::ServiceExt;
use wiremock::matchers::{header, method as http_method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

use common::app::TestApp;
use common::workers::Workers;

const DID: &str = "did:plc:migrateapiclientuser";
const SPACE_DID: &str = "did:plc:migrateapiclientspace";
const SPACE_TYPE: &str = "com.example.gallery";
const COLLECTION: &str = "com.example.photo";
const GRANT: &str = "atproto space:com.example.gallery?authority=*&collection=*";
const TOKEN: &str = "token-for-the-app";
const OTHER_TOKEN: &str = "token-for-another-app";

async fn response_json(resp: axum::response::Response) -> Value {
    let body = resp.into_body().collect().await.unwrap().to_bytes();
    serde_json::from_slice(&body).unwrap_or(Value::Null)
}

/// An authorization server that answers every refresh with `token`.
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
            "refresh_token": format!("{token}-refresh"),
            "token_type": "DPoP",
            "expires_in": 3600,
            "sub": DID,
            "scope": GRANT,
        })))
        .mount(&server)
        .await;
    server
}

/// Register an app's session for `DID` with `token`, granted `GRANT`, and
/// answer its (api_client_id, dpop_key_id).
async fn app_session(app: &TestApp, issuer: &MockServer, token: &str) -> (String, String) {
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

    // The grant as the authorization server reported it, which the trigger
    // records before it enqueues.
    happyview::db::query(&adapt_sql(
        "UPDATE happyview_dpop_sessions SET granted_scope = ? WHERE api_client_id = ?",
        app.state.db_backend,
    ))
    .bind(GRANT)
    .bind(&client_id)
    .execute(&app.state.db)
    .await
    .unwrap();
    happyview::db::query_as(&adapt_sql(
        "SELECT api_client_id, dpop_key_id FROM happyview_dpop_sessions WHERE api_client_id = ?",
        app.state.db_backend,
    ))
    .bind(&client_id)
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

/// A HappyView app, and a PDS for `DID` that holds nothing in the space yet,
/// takes writes, and has no commit to show, so a run stops before handing
/// off. Two apps hold sessions for `DID`, each its own token; answers both.
async fn environment() -> (TestApp, (String, String), (String, String), [MockServer; 2]) {
    environment_with(true).await
}

/// [`environment`], with an account whose document names a `#atproto_kem`
/// key or not.
async fn environment_with(
    kem_key: bool,
) -> (TestApp, (String, String), (String, String), [MockServer; 2]) {
    let mut app = TestApp::new_with_encryption().await;
    app.state.config.public_url = "http://hv.test".into();
    app.rebuild_router();
    let (issuer, other_issuer) = (
        authorization_server(TOKEN).await,
        authorization_server(OTHER_TOKEN).await,
    );
    // The account is ready for spaces: its document names its PDS and a
    // `#atproto_kem` key. Ahead of the verification mock's document.
    let kem = happyview_plc::private_key_to_did_key(&[7u8; 32]).unwrap();
    Mock::given(http_method("GET"))
        .and(path(format!("/{DID}")))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "id": DID,
            "verificationMethod": if kem_key {
                json!([{
                    "id": format!("{DID}#atproto_kem"),
                    "type": "Multikey",
                    "publicKeyMultibase": kem.trim_start_matches("did:key:"),
                }])
            } else {
                json!([])
            },
            "service": [{
                "id": "#atproto_pds",
                "type": "AtprotoPersonalDataServer",
                "serviceEndpoint": format!("{}/pds/{DID}", app.mock_server.uri()),
            }],
        })))
        .with_priority(1)
        .mount(&app.mock_server)
        .await;
    app.mock_session_verification(DID, DID).await;
    Mock::given(http_method("GET"))
        .and(path(format!(
            "/pds/{DID}/.well-known/oauth-protected-resource"
        )))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "authorization_servers": [issuer.uri(), other_issuer.uri()],
        })))
        .mount(&app.mock_server)
        .await;
    Mock::given(http_method("GET"))
        .and(path(format!(
            "/pds/{DID}/xrpc/com.atproto.space.listRepoOps"
        )))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({ "ops": [] })))
        .mount(&app.mock_server)
        .await;
    // The PDS serves spaces: a space query wants auth, a made-up one isn't
    // there.
    Mock::given(http_method("GET"))
        .and(path(format!(
            "/pds/{DID}/xrpc/com.atproto.space.listSpaces"
        )))
        .respond_with(ResponseTemplate::new(401))
        .mount(&app.mock_server)
        .await;
    Mock::given(http_method("POST"))
        .and(path(format!(
            "/pds/{DID}/xrpc/com.atproto.space.applyWrites"
        )))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({})))
        .mount(&app.mock_server)
        .await;
    let other = app_session(&app, &other_issuer, OTHER_TOKEN).await;
    let named = app_session(&app, &issuer, TOKEN).await;
    (app, named, other, [issuer, other_issuer])
}

async fn enqueue(app: &TestApp, space: &Space, session: (String, String)) -> String {
    let Enqueued::New(job_id) = enqueue_space_migration(
        &app.state,
        &space.id,
        DID,
        MigrationVia::ApiClient {
            api_client_id: session.0,
            dpop_key_id: session.1,
        },
    )
    .await
    .unwrap() else {
        panic!("a new migration job");
    };
    job_id
}

/// Every request the PDS received, as (path, authorization header).
async fn pds_requests(app: &TestApp) -> Vec<(String, String)> {
    app.mock_server
        .received_requests()
        .await
        .unwrap()
        .into_iter()
        .filter(|r| r.url.path().contains("/xrpc/com.atproto.space."))
        .map(|r| {
            let auth = r
                .headers
                .get("authorization")
                .and_then(|v| v.to_str().ok())
                .unwrap_or_default()
                .to_string();
            (r.url.path().to_string(), auth)
        })
        .collect()
}

#[tokio::test]
#[serial]
async fn a_migration_writes_with_the_session_it_was_enqueued_for() {
    common::require_db!();
    let (app, named, _other, _issuers) = environment().await;
    let space = polyfill_repo(&app).await;
    let job_id = enqueue(&app, &space, named).await;

    let workers = Workers::one(&app.state);
    let (status, result, error) = finished(&app, &job_id).await;
    workers.stop().await;
    // No commit to show: the run fails at verification, after its writes.
    assert_eq!(status, "failed", "{result:?} {error:?}");
    assert!(
        error.as_deref().unwrap_or_default().contains("404"),
        "{error:?}"
    );

    // Every call, reads included, went with the named app's session, and
    // none with the other app's, which holds a session for the same user.
    let requests = pds_requests(&app).await;
    assert!(
        requests.iter().any(|(p, _)| p.ends_with("listRepoOps")),
        "{requests:?}"
    );
    for (p, auth) in &requests {
        // The spaces probe asks anonymously, with no session at all.
        let anonymous = p.ends_with("listSpaces") || p.ends_with("zzzProbeControlDoesNotExist");
        let expected = if anonymous {
            String::new()
        } else {
            format!("DPoP {TOKEN}")
        };
        assert_eq!(auth, &expected, "{p}");
    }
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
    assert!(writes[0].headers.contains_key("dpop"));
    let body: Value = serde_json::from_slice(&writes[0].body).unwrap();
    assert_eq!(body["repo"], DID);
    assert_eq!(body["writes"][0]["rkey"], "r1");
}

const FRESH: &str = "fresh-token";

/// Run a migration whose token lapses: the PDS refuses the old token on
/// every read but, when `first_read_taken`, the run's first `listRepoOps`.
/// Answers every request the PDS received.
async fn run_with_a_lapsed_token(first_read_taken: bool) -> Vec<(String, String)> {
    let (app, named, _other, [issuer, _]) = environment().await;
    Mock::given(http_method("POST"))
        .and(path("/oauth/token"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "access_token": FRESH,
            "refresh_token": format!("{FRESH}-refresh"),
            "token_type": "DPoP",
            "expires_in": 3600,
            "sub": DID,
            "scope": GRANT,
        })))
        .with_priority(1)
        .mount(&issuer)
        .await;
    let refused = || {
        ResponseTemplate::new(401)
            .insert_header("www-authenticate", r#"DPoP error="invalid_token""#)
            .set_body_json(json!({ "error": "invalid_token", "message": "token expired" }))
    };
    let old = format!("DPoP {TOKEN}");
    if first_read_taken {
        Mock::given(http_method("GET"))
            .and(path(format!(
                "/pds/{DID}/xrpc/com.atproto.space.listRepoOps"
            )))
            .and(header("authorization", old.as_str()))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({ "ops": [] })))
            .up_to_n_times(1)
            .with_priority(1)
            .mount(&app.mock_server)
            .await;
    }
    for method in ["listRepoOps", "getLatestCommit"] {
        Mock::given(http_method("GET"))
            .and(path(format!("/pds/{DID}/xrpc/com.atproto.space.{method}")))
            .and(header("authorization", old.as_str()))
            .respond_with(refused())
            .with_priority(2)
            .mount(&app.mock_server)
            .await;
    }
    let space = polyfill_repo(&app).await;
    let job_id = enqueue(&app, &space, named).await;

    let workers = Workers::one(&app.state);
    let (status, result, error) = finished(&app, &job_id).await;
    workers.stop().await;
    // The run reaches verification with the fresh token, where this PDS has
    // no commit to show: the same end as a run whose token never lapsed.
    assert_eq!(status, "failed", "{result:?} {error:?}");
    assert!(
        error.as_deref().unwrap_or_default().contains("404"),
        "{error:?}"
    );
    let requests = pds_requests(&app).await;
    assert!(
        requests
            .iter()
            .any(|(p, auth)| p.ends_with("getLatestCommit") && auth == &format!("DPoP {FRESH}")),
        "{requests:?}"
    );
    requests
}

/// A token that lapses partway through a run is refreshed for the job's
/// commit read, as it is for its writes: the PDS takes the first read, then
/// refuses the old token, and the run goes on with a fresh one.
#[tokio::test]
#[serial]
async fn a_migration_whose_token_lapses_mid_run_reads_with_a_fresh_one() {
    common::require_db!();
    run_with_a_lapsed_token(true).await;
}

/// A token refused at the run's first read of the PDS's oplog is refreshed
/// there too.
#[tokio::test]
#[serial]
async fn a_migration_whose_token_lapses_before_its_first_read_reads_with_a_fresh_one() {
    common::require_db!();
    let requests = run_with_a_lapsed_token(false).await;
    let old = format!("DPoP {TOKEN}");
    let fresh = format!("DPoP {FRESH}");
    let first = requests
        .iter()
        .position(|(p, _)| p.ends_with("listRepoOps"))
        .expect("an oplog read");
    assert_eq!(requests[first].1, old, "{requests:?}");
    assert_eq!(
        requests.get(first + 1),
        Some(&(requests[first].0.clone(), fresh)),
        "the refused oplog read is retried with the fresh token: {requests:?}"
    );
}

/// A session whose app was deactivated writes nothing: the run skips for
/// want of authorization and leaves the repo on HappyView.
#[tokio::test]
#[serial]
async fn a_migration_for_an_inactive_apps_session_writes_nothing() {
    common::require_db!();
    let (app, named, _other, _issuers) = environment().await;
    happyview::db::query(&adapt_sql(
        "UPDATE happyview_api_clients SET is_active = 0 WHERE id = ?",
        app.state.db_backend,
    ))
    .bind(&named.0)
    .execute(&app.state.db)
    .await
    .unwrap();
    let space = polyfill_repo(&app).await;
    let job_id = enqueue(&app, &space, named).await;

    let workers = Workers::one(&app.state);
    let (status, result, _) = finished(&app, &job_id).await;
    workers.stop().await;
    assert_eq!(status, "completed");
    let result: Value = serde_json::from_str(&result.unwrap()).unwrap();
    assert_eq!(result["reason"], "awaiting_authorization", "{result}");
    assert!(pds_requests(&app).await.is_empty());
    let mut conn = app.state.db.acquire().await.unwrap();
    let repo = spaces_db::get_or_create_repo_state(&mut conn, app.state.db_backend, &space.id, DID)
        .await
        .unwrap();
    assert_eq!(
        repo.host_mode,
        happyview::spaces::host_mode::HostMode::Polyfill
    );
}

/// An account whose DID document names no `#atproto_kem` key isn't ready:
/// the run skips, writes nothing, and leaves the repo on HappyView.
#[tokio::test]
#[serial]
async fn a_migration_for_an_account_without_a_kem_key_writes_nothing() {
    common::require_db!();
    let (app, named, _other, _issuers) = environment_with(false).await;
    let space = polyfill_repo(&app).await;
    let job_id = enqueue(&app, &space, named).await;

    let workers = Workers::one(&app.state);
    let (status, result, _) = finished(&app, &job_id).await;
    workers.stop().await;
    assert_eq!(status, "completed");
    let result: Value = serde_json::from_str(&result.unwrap()).unwrap();
    assert_eq!(result["reason"], "no_kem_key", "{result}");
    assert!(
        !pds_requests(&app)
            .await
            .iter()
            .any(|(p, _)| p.ends_with("applyWrites") || p.ends_with("listRepoOps")),
        "nothing is read or written"
    );
    let mut conn = app.state.db.acquire().await.unwrap();
    let repo = spaces_db::get_or_create_repo_state(&mut conn, app.state.db_backend, &space.id, DID)
        .await
        .unwrap();
    assert_eq!(
        repo.host_mode,
        happyview::spaces::host_mode::HostMode::Polyfill
    );
}

/// A cleanup deletes from the PDS only what a migration listed and the PDS
/// still holds at that version, with the session it names: a record changed
/// on the PDS since, and one no migration sent, stay, and so does the repo's
/// copy marker while the PDS holds them.
#[tokio::test]
#[serial]
async fn a_cleanup_removes_only_what_a_migration_sent() {
    common::require_db!();
    let (app, named, _other, _issuers) = environment().await;
    let space = polyfill_repo(&app).await;
    // The PDS: the record as sent, one rewritten there since, and one no
    // migration sent. Ahead of the empty oplog.
    let op = |rkey: &str, cid: &str, rev: &str| json!({ "rev": rev, "collection": COLLECTION, "rkey": rkey, "cid": cid, "prev": null });
    Mock::given(http_method("GET"))
        .and(path(format!(
            "/pds/{DID}/xrpc/com.atproto.space.listRepoOps"
        )))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "ops": [
                op("r1", "bafysent", "3a"),
                op("r2", "bafyrewritten", "3b"),
                op("r3", "bafytheirs", "3c"),
            ],
        })))
        .with_priority(1)
        .mount(&app.mock_server)
        .await;
    for (rkey, cid) in [("r1", "bafysent"), ("r2", "bafyassent")] {
        happyview::db::query(&adapt_sql(
            "INSERT INTO happyview_space_migration_sent (space_id, author_did, collection, rkey, cid) \
             VALUES (?, ?, ?, ?, ?)",
            app.state.db_backend,
        ))
        .bind(&space.id)
        .bind(DID)
        .bind(COLLECTION)
        .bind(rkey)
        .bind(cid)
        .execute(&app.state.db)
        .await
        .unwrap();
    }
    happyview::db::query(&adapt_sql(
        "UPDATE happyview_space_repo_state SET remote_copy_at = ? WHERE space_id = ?",
        app.state.db_backend,
    ))
    .bind(now_rfc3339())
    .bind(&space.id)
    .execute(&app.state.db)
    .await
    .unwrap();

    let Enqueued::New(job_id) = happyview::jobs::native::migrate_space_repo::enqueue_space_cleanup(
        &app.state,
        &space.id,
        DID,
        MigrationVia::ApiClient {
            api_client_id: named.0,
            dpop_key_id: named.1,
        },
    )
    .await
    .unwrap() else {
        panic!("a cleanup job");
    };
    let workers = Workers::one(&app.state);
    let (status, result, error) = finished(&app, &job_id).await;
    workers.stop().await;
    assert_eq!(status, "completed", "{result:?} {error:?}");
    let result: Value = serde_json::from_str(&result.unwrap()).unwrap();
    assert_eq!(result["status"], "cleaned_up", "{result}");
    assert_eq!(result["records_removed"], 1, "{result}");

    let writes: Vec<Value> = app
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
        .map(|r| {
            assert_eq!(
                r.headers.get("authorization").and_then(|v| v.to_str().ok()),
                Some(format!("DPoP {TOKEN}").as_str())
            );
            serde_json::from_slice(&r.body).unwrap()
        })
        .collect();
    assert_eq!(writes.len(), 1, "{writes:?}");
    let ops = writes[0]["writes"].as_array().unwrap();
    assert_eq!(ops.len(), 1, "{ops:?}");
    assert_eq!(ops[0]["$type"], "com.atproto.space.applyWrites#delete");
    assert_eq!(ops[0]["rkey"], "r1");

    let (listed,): (i64,) = happyview::db::query_as(&adapt_sql(
        "SELECT COUNT(*) FROM happyview_space_migration_sent WHERE space_id = ?",
        app.state.db_backend,
    ))
    .bind(&space.id)
    .fetch_one(&app.state.db)
    .await
    .unwrap();
    assert_eq!(listed, 0);
    let (marker,): (Option<String>,) = happyview::db::query_as(&adapt_sql(
        "SELECT remote_copy_at FROM happyview_space_repo_state WHERE space_id = ?",
        app.state.db_backend,
    ))
    .bind(&space.id)
    .fetch_one(&app.state.db)
    .await
    .unwrap();
    // The PDS still holds records of the space (one rewritten there, one
    // never sent): its revocations must keep reaching it.
    assert!(marker.is_some());
}

/// The PDS hears the space's revoked credentials before it is sent
/// anything. When this instance can't sign them, nothing is sent at all: the
/// run skips, and the repo stays on HappyView.
#[tokio::test]
#[serial]
async fn a_migration_that_cant_announce_revocations_sends_nothing() {
    common::require_db!();
    let (app, named, _other, _issuers) = environment().await;
    let space = polyfill_repo(&app).await;
    // A revoked credential still unexpired, for a space whose authority this
    // instance doesn't hold.
    happyview::db::query(&adapt_sql(
        "INSERT INTO happyview_space_credentials \
         (id, space_id, issued_to, token_hash, expires_at, created_at, revoked_at, jti) \
         VALUES (?, ?, ?, ?, ?, ?, ?, ?)",
        app.state.db_backend,
    ))
    .bind(uuid::Uuid::new_v4().to_string())
    .bind(&space.id)
    .bind("did:plc:someoneelse")
    .bind("hash")
    .bind((chrono::Utc::now() + chrono::Duration::hours(1)).to_rfc3339())
    .bind(now_rfc3339())
    .bind(now_rfc3339())
    .bind("jti-revoked")
    .execute(&app.state.db)
    .await
    .unwrap();
    let job_id = enqueue(&app, &space, named).await;

    let workers = Workers::one(&app.state);
    let (status, result, _) = finished(&app, &job_id).await;
    workers.stop().await;
    assert_eq!(status, "completed");
    let result: Value = serde_json::from_str(&result.unwrap()).unwrap();
    assert_eq!(result["reason"], "cannot_sign_revocations", "{result}");
    assert!(
        !pds_requests(&app)
            .await
            .iter()
            .any(|(p, _)| p.ends_with("applyWrites") || p.ends_with("listRepoOps")),
        "nothing is read or written"
    );
    let mut conn = app.state.db.acquire().await.unwrap();
    let repo = spaces_db::get_or_create_repo_state(&mut conn, app.state.db_backend, &space.id, DID)
        .await
        .unwrap();
    assert_eq!(
        repo.host_mode,
        happyview::spaces::host_mode::HostMode::Polyfill
    );
}
