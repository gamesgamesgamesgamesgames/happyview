//! A user's space data moving from HappyView to their PDS, end to end.
//!
//! Every step runs against real servers: HappyView's own `/auth/login` and
//! `/auth/callback`, a real OAuth grant with DPoP from pds.js, the migration job
//! run by the job worker, then sync and write forwarding over the resulting
//! session. The job is enqueued directly: what starts one in production, an
//! API-client session, is tested in `spaces_migration_trigger`.
//!
//! Ignored by default; it needs the pds.js stack and a test database:
//!
//!   docker compose -f docker-compose.pdsjs.yml up -d --wait
//!   TEST_DATABASE_URL=… cargo test --test spaces_migration_e2e -- --ignored --nocapture
//!   docker compose -f docker-compose.pdsjs.yml down -v
//!
//! pds.js is the PDS here for two reasons. Its OAuth issuer is the origin it is
//! reached on, so it works over plain HTTP on localhost; atproto-pds always
//! advertises an `https://` issuer. And its consent form accepts the account
//! password and returns the redirect as JSON, so approval needs no browser.
//!
//! The records are plain JSON, because pds.js derives different CIDs for
//! `$link`, `$bytes` and large integers. `spaces_pdsjs_interop` covers that.

mod common;
mod interop_support;

use std::time::Duration;

use axum::body::Body;
use axum::http::{Request, StatusCode};
use happyview::spaces::commit::verify_commit;
use happyview::spaces::host_mode::HostMode;
use happyview::spaces::lthash::{LtHashState, record_element};
use happyview::spaces::native_client::parse_signed_commit;
use happyview::spaces::native_sync::{SyncOutcome, sync_repo};
use http_body_util::BodyExt;
use serde_json::{Value, json};
use serial_test::serial;
use tower::ServiceExt;
use uuid::Uuid;

use common::app::TestApp;
use common::workers::Workers;

const PDS: &str = "http://localhost:2588";
const PLC: &str = "http://localhost:2585";
/// Matches `PDS_PASSWORD` in docker-compose.pdsjs.yml.
const PASSWORD: &str = "password123";
const SPACE_TYPE: &str = "com.example.forum";
const COLLECTION: &str = "com.example.note";

struct PdsAccount {
    did: String,
    token: String,
}

async fn pds_post(token: Option<&str>, method: &str, body: Value) -> (u16, Value) {
    let mut req = reqwest::Client::new()
        .post(format!("{PDS}/xrpc/{method}"))
        .json(&body);
    if let Some(token) = token {
        req = req.bearer_auth(token);
    }
    let resp = req
        .send()
        .await
        .expect("request to atproto-pds failed; is it running?");
    let status = resp.status().as_u16();
    (status, resp.json().await.unwrap_or(Value::Null))
}

async fn pds_get(token: &str, method: &str, params: &[(&str, &str)]) -> (u16, Value) {
    let resp = reqwest::Client::new()
        .get(format!("{PDS}/xrpc/{method}"))
        .query(params)
        .bearer_auth(token)
        .send()
        .await
        .expect("request to atproto-pds failed");
    let status = resp.status().as_u16();
    (status, resp.json().await.unwrap_or(Value::Null))
}

/// The pds.js account, signed in with a password session for direct PDS calls.
async fn pds_account() -> PdsAccount {
    let did = interop_support::ensure_pdsjs_account(PDS, PLC, PASSWORD).await;
    let (status, body) = pds_post(
        None,
        "com.atproto.server.createSession",
        json!({ "identifier": did, "password": PASSWORD }),
    )
    .await;
    assert_eq!(status, 200, "createSession failed: {body}");
    PdsAccount {
        did,
        token: body["accessJwt"].as_str().expect("accessJwt").to_string(),
    }
}

/// Send a request through HappyView's router as `did`.
async fn as_user(
    app: &TestApp,
    did: &str,
    req: axum::http::request::Builder,
    body: Body,
) -> (StatusCode, Value) {
    let (name, value) = common::auth::admin_cookie_header(did, &app.state.cookie_key);
    let resp = app
        .router
        .clone()
        .oneshot(req.header(name, value).body(body).unwrap())
        .await
        .unwrap();
    let status = resp.status();
    let bytes = resp.into_body().collect().await.unwrap().to_bytes();
    (
        status,
        serde_json::from_slice(&bytes).unwrap_or(Value::Null),
    )
}

async fn hv_post(app: &TestApp, did: &str, method: &str, body: Value) -> (StatusCode, Value) {
    as_user(
        app,
        did,
        Request::builder()
            .method("POST")
            .uri(format!("/xrpc/{method}"))
            .header("content-type", "application/json"),
        Body::from(body.to_string()),
    )
    .await
}

async fn enable_flags(app: &TestApp) {
    for flag in [
        happyview::feature_flags::FeatureFlag::SPACES_ENABLED,
        happyview::feature_flags::FeatureFlag::SPACES_PDS_MIGRATION,
    ] {
        let sql = happyview::db::adapt_sql(
            "INSERT INTO happyview_instance_settings (key, value) VALUES (?, 'true')",
            app.state.db_backend,
        );
        happyview::db::query(&sql)
            .bind(flag)
            .execute(&app.state.db)
            .await
            .expect("enable flag");
    }
}

/// The signing key the author's DID document publishes.
async fn author_key(did: &str) -> happyview::spaces::commit::SpaceVerifyingKey {
    happyview::spaces::native_client::author_signing_key(&reqwest::Client::new(), PLC, did)
        .await
        .expect("author key resolves")
}

async fn repo_host_mode(app: &TestApp, space_id: &str, did: &str) -> HostMode {
    let mut conn = app.state.db.acquire().await.unwrap();
    happyview::spaces::db::get_or_create_repo_state(&mut conn, app.state.db_backend, space_id, did)
        .await
        .unwrap()
        .host_mode
}

/// Wait for the job worker to finish the account's migration job.
async fn wait_for_migration(app: &TestApp) -> (String, Value) {
    let sql = happyview::db::adapt_sql(
        "SELECT status, result FROM happyview_jobs WHERE job_type = ? ORDER BY created_at DESC",
        app.state.db_backend,
    );
    for _ in 0..120 {
        let row: Option<(String, Option<String>)> = happyview::db::query_as(&sql)
            .bind(happyview::jobs::native::migrate_space_repo::JOB_TYPE)
            .fetch_optional(&app.state.db)
            .await
            .unwrap();
        match row {
            Some((status, result)) if status == "completed" || status == "failed" => {
                let result = result
                    .and_then(|r| serde_json::from_str(&r).ok())
                    .unwrap_or(Value::Null);
                return (status, result);
            }
            _ => tokio::time::sleep(Duration::from_millis(500)).await,
        }
    }
    panic!("the migration job did not finish within 60 seconds");
}

fn query_param(url: &str, key: &str) -> String {
    let url = reqwest::Url::parse(url).expect("authorize URL parses");
    url.query_pairs()
        .find(|(k, _)| k == key)
        .map(|(_, v)| v.into_owned())
        .unwrap_or_else(|| panic!("authorize URL has no {key}: {url}"))
}

#[tokio::test]
#[ignore]
#[serial]
async fn a_users_space_moves_to_their_pds_and_keeps_it_in_sync() {
    common::require_db!();
    // Server-side errors surface only in logs; `--nocapture` shows them.
    let _ = tracing_subscriber::fmt()
        .with_test_writer()
        .with_env_filter("happyview=debug,atrium_oauth=debug,warn")
        .try_init();

    let account = pds_account().await;
    // Each space has a DID of its own, created with the space, so the grant
    // names any authority: a bare `space:` scope covers only the user's own DID.
    let scope = format!("space:{SPACE_TYPE}?authority=*&collection={COLLECTION}");

    let mut app = TestApp::new().await;
    app.point_at_real_identity(PLC, &["atproto", &scope]);
    enable_flags(&app).await;

    // --- The user's space and records start on HappyView -------------------

    let skey = format!("mig{}", &Uuid::new_v4().simple().to_string()[..10]);
    let (status, body) = hv_post(
        &app,
        &account.did,
        "com.atproto.space.createSpace",
        json!({ "spaceType": SPACE_TYPE, "skey": skey, "policy": { "$type": "com.atproto.memberspace.policy" } }),
    )
    .await;
    assert!(
        status.is_success(),
        "createSpace on HappyView failed ({status}): {body}"
    );
    let space_uri = body["uri"].as_str().expect("space uri").to_string();

    for text in ["first", "second"] {
        let (status, body) = hv_post(
            &app,
            &account.did,
            "com.atproto.space.createRecord",
            json!({
                "space": space_uri,
                "collection": COLLECTION,
                "record": { "$type": COLLECTION, "text": text },
            }),
        )
        .await;
        assert!(
            status.is_success(),
            "createRecord on HappyView failed ({status}): {body}"
        );
    }

    // The space has a DID of its own, which its uri names.
    let space_did = space_uri
        .trim_start_matches("at://")
        .split('/')
        .next()
        .expect("a space did")
        .to_string();
    let space = happyview::spaces::db::get_space_by_address(
        &app.state.db,
        app.state.db_backend,
        &space_did,
        SPACE_TYPE,
        &skey,
    )
    .await
    .unwrap()
    .expect("space exists on HappyView");
    assert_eq!(
        repo_host_mode(&app, &space.id, &account.did).await,
        HostMode::Polyfill
    );

    // --- Sign in through HappyView -----------------------------------------

    let (status, body) = as_user(
        &app,
        &account.did,
        Request::builder().uri(format!(
            "/auth/login?handle={}&scope={}",
            urlencoding::encode(&account.did),
            urlencoding::encode(&format!("atproto {scope}")),
        )),
        Body::empty(),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "login failed: {body}");
    let authorize_url = body["url"].as_str().expect("authorize url");

    let resp = reqwest::Client::new()
        .post(format!("{PDS}/oauth/authorize"))
        .header("accept", "application/json")
        .form(&[
            ("request_uri", query_param(authorize_url, "request_uri")),
            ("client_id", query_param(authorize_url, "client_id")),
            ("password", PASSWORD.to_string()),
            ("action", "approve".to_string()),
        ])
        .send()
        .await
        .expect("authorize request");
    let status = resp.status();
    let approval: Value = resp.json().await.unwrap_or(Value::Null);
    assert!(
        status.is_success(),
        "authorize failed ({status}): {approval}"
    );
    let redirect = approval["redirect"].as_str().expect("redirect");
    let grant = json!({
        "code": query_param(redirect, "code"),
        "state": query_param(redirect, "state"),
        "iss": query_param(redirect, "iss"),
    });

    let (status, body) = as_user(
        &app,
        &account.did,
        Request::builder().uri(format!(
            "/auth/callback?code={}&state={}&iss={}",
            urlencoding::encode(grant["code"].as_str().expect("code")),
            urlencoding::encode(grant["state"].as_str().expect("state")),
            urlencoding::encode(grant["iss"].as_str().expect("iss")),
        )),
        Body::empty(),
    )
    .await;
    assert!(
        status.is_redirection() || status.is_success(),
        "callback failed ({status}): {body}"
    );

    let granted =
        happyview::jobs::native::migrate_space_repo::granted_scope(&app.state, &account.did)
            .await
            .unwrap()
            .expect("the callback stores an OAuth session");
    assert!(
        granted.split_whitespace().any(|s| s.starts_with("space:")),
        "the PDS granted no space: scope: {granted}"
    );

    // --- The migration job moves the repo ---------------------------------

    // HappyView's own sign-in doesn't start a migration: an API-client
    // session does (`spaces::migration_trigger`, tested on its own). The job
    // is enqueued here as one started for this session would be.
    let enqueued = happyview::jobs::native::migrate_space_repo::enqueue_space_migration(
        &app.state,
        &space.id,
        &account.did,
        happyview::jobs::native::migrate_space_repo::MigrationVia::OAuthSession,
    )
    .await
    .expect("the migration is enqueued");
    assert!(matches!(
        enqueued,
        happyview::jobs::native::migrate_space_repo::Enqueued::New(_)
    ));

    let workers = Workers::one(&app.state);
    let (status, result) = wait_for_migration(&app).await;
    workers.stop().await;
    assert_eq!(status, "completed", "migration job failed: {result}");
    assert_eq!(
        result["status"], "migrated",
        "migration did not move the repo: {result}"
    );
    assert_eq!(
        repo_host_mode(&app, &space.id, &account.did).await,
        HostMode::Native
    );

    let (status, listed) = pds_get(
        &account.token,
        "com.atproto.space.listRecords",
        &[
            ("space", &space_uri),
            ("repo", &account.did),
            ("collection", COLLECTION),
        ],
    )
    .await;
    assert_eq!(status, 200, "listRecords on the PDS failed: {listed}");
    assert_eq!(
        listed["records"].as_array().map(Vec::len),
        Some(2),
        "{listed}"
    );

    let (status, latest) = pds_get(
        &account.token,
        "com.atproto.space.getLatestCommit",
        &[("space", &space_uri), ("repo", &account.did)],
    )
    .await;
    assert_eq!(status, 200, "getLatestCommit on the PDS failed: {latest}");
    let commit = parse_signed_commit(&latest["commit"]).expect("commit parses");
    verify_commit(
        &commit,
        &space_uri,
        &account.did,
        &author_key(&account.did).await,
    )
    .expect("the PDS's commit verifies");

    let records = happyview::spaces::db::list_all_space_records(
        &app.state.db,
        app.state.db_backend,
        &space.id,
        &account.did,
    )
    .await
    .unwrap();
    let mut fold = LtHashState::new();
    for r in &records {
        fold.add(&record_element(&r.collection, &r.rkey, &r.cid));
    }
    assert_eq!(
        commit.hash,
        fold.hash(),
        "the PDS holds a different record set"
    );

    // --- A write on the PDS reaches HappyView's index ---------------------

    let (status, written) = pds_post(
        Some(&account.token),
        "com.atproto.space.createRecord",
        json!({
            "space": space_uri,
            "repo": account.did,
            "collection": COLLECTION,
            "record": { "$type": COLLECTION, "text": "written on the PDS" },
        }),
    )
    .await;
    assert!(
        status < 300,
        "createRecord on the PDS failed ({status}): {written}"
    );

    let outcome = sync_repo(&app.state, &space, &account.did)
        .await
        .expect("sync runs");
    assert!(
        matches!(outcome, SyncOutcome::Applied { .. }),
        "sync did not apply the PDS write: {outcome:?}"
    );
    let synced = happyview::spaces::db::get_space_record(
        &app.state.db,
        app.state.db_backend,
        written["uri"].as_str().expect("uri"),
    )
    .await
    .unwrap();
    assert!(
        synced.is_some(),
        "HappyView did not index the record written on the PDS"
    );

    // --- A write sent to HappyView lands on the PDS -----------------------

    let (status, forwarded) = hv_post(
        &app,
        &account.did,
        "com.atproto.space.createRecord",
        json!({
            "space": space_uri,
            "collection": COLLECTION,
            "record": { "$type": COLLECTION, "text": "sent to HappyView" },
        }),
    )
    .await;
    assert!(
        status.is_success(),
        "HappyView did not forward the write ({status}): {forwarded}"
    );

    let rkey = forwarded["uri"]
        .as_str()
        .and_then(|uri| uri.rsplit('/').next())
        .expect("forwarded record uri")
        .to_string();
    assert_eq!(
        pds_record_text(&account, &space_uri, &rkey)
            .await
            .as_deref(),
        Some("sent to HappyView"),
        "the forwarded create is not on the PDS"
    );

    let (status, body) = hv_post(
        &app,
        &account.did,
        "com.atproto.space.putRecord",
        json!({
            "space": space_uri,
            "collection": COLLECTION,
            "rkey": rkey,
            "record": { "$type": COLLECTION, "text": "updated through HappyView" },
        }),
    )
    .await;
    assert!(
        status.is_success(),
        "HappyView did not forward the update ({status}): {body}"
    );
    assert_eq!(
        pds_record_text(&account, &space_uri, &rkey)
            .await
            .as_deref(),
        Some("updated through HappyView"),
        "the forwarded update is not on the PDS"
    );

    let (status, body) = hv_post(
        &app,
        &account.did,
        "com.atproto.space.deleteRecord",
        json!({ "space": space_uri, "collection": COLLECTION, "rkey": rkey }),
    )
    .await;
    assert!(
        status.is_success(),
        "HappyView did not forward the delete ({status}): {body}"
    );
    assert_eq!(
        pds_record_text(&account, &space_uri, &rkey).await,
        None,
        "the forwarded delete did not remove the record from the PDS"
    );
}

/// The `text` of a record on the PDS, or `None` when it is not there.
async fn pds_record_text(account: &PdsAccount, space_uri: &str, rkey: &str) -> Option<String> {
    let (status, listed) = pds_get(
        &account.token,
        "com.atproto.space.listRecords",
        &[
            ("space", space_uri),
            ("repo", &account.did),
            ("collection", COLLECTION),
        ],
    )
    .await;
    assert_eq!(status, 200, "listRecords on the PDS failed: {listed}");
    listed["records"]
        .as_array()
        .expect("records")
        .iter()
        .find(|r| r["rkey"] == rkey)
        .and_then(|r| r["value"]["text"].as_str())
        .map(str::to_string)
}

/// Every record on the PDS in `COLLECTION`, as rkey → text, paged.
async fn pds_texts(
    account: &PdsAccount,
    space_uri: &str,
) -> std::collections::BTreeMap<String, String> {
    let mut out = std::collections::BTreeMap::new();
    let mut cursor: Option<String> = None;
    loop {
        let mut params = vec![
            ("space", space_uri.to_string()),
            ("repo", account.did.clone()),
            ("collection", COLLECTION.to_string()),
            ("limit", "100".to_string()),
        ];
        if let Some(c) = &cursor {
            params.push(("cursor", c.clone()));
        }
        let params: Vec<(&str, &str)> = params.iter().map(|(k, v)| (*k, v.as_str())).collect();
        let (status, listed) =
            pds_get(&account.token, "com.atproto.space.listRecords", &params).await;
        assert_eq!(status, 200, "listRecords on the PDS failed: {listed}");
        let records = listed["records"].as_array().expect("records");
        for r in records {
            let rkey = r["rkey"]
                .as_str()
                .map(str::to_string)
                .or_else(|| {
                    r["uri"]
                        .as_str()
                        .and_then(|u| u.rsplit('/').next())
                        .map(str::to_string)
                })
                .expect("rkey");
            out.insert(
                rkey,
                r["value"]["text"].as_str().unwrap_or_default().to_string(),
            );
        }
        match listed["cursor"].as_str() {
            Some(c) if !records.is_empty() && cursor.as_deref() != Some(c) => {
                cursor = Some(c.to_string())
            }
            _ => break,
        }
    }
    out
}

/// Sign in through HappyView with `scope` and return once the callback ran.
async fn sign_in(app: &TestApp, account: &PdsAccount, scope: &str) {
    let (status, body) = as_user(
        app,
        &account.did,
        Request::builder().uri(format!(
            "/auth/login?handle={}&scope={}",
            urlencoding::encode(&account.did),
            urlencoding::encode(&format!("atproto {scope}")),
        )),
        Body::empty(),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "login failed: {body}");
    let authorize_url = body["url"].as_str().expect("authorize url");
    let resp = reqwest::Client::new()
        .post(format!("{PDS}/oauth/authorize"))
        .header("accept", "application/json")
        .form(&[
            ("request_uri", query_param(authorize_url, "request_uri")),
            ("client_id", query_param(authorize_url, "client_id")),
            ("password", PASSWORD.to_string()),
            ("action", "approve".to_string()),
        ])
        .send()
        .await
        .expect("authorize request");
    let approval: Value = resp.json().await.unwrap_or(Value::Null);
    let redirect = approval["redirect"].as_str().expect("redirect");
    let (status, body) = as_user(
        app,
        &account.did,
        Request::builder().uri(format!(
            "/auth/callback?code={}&state={}&iss={}",
            urlencoding::encode(&query_param(redirect, "code")),
            urlencoding::encode(&query_param(redirect, "state")),
            urlencoding::encode(&query_param(redirect, "iss")),
        )),
        Body::empty(),
    )
    .await;
    assert!(
        status.is_redirection() || status.is_success(),
        "callback failed ({status}): {body}"
    );
}

/// A HappyView app with the flags on, and a space of the pds.js account's
/// holding `n` records (`pre00000`…), still on HappyView.
async fn space_with_records(
    n: usize,
) -> (
    TestApp,
    PdsAccount,
    String,
    happyview::spaces::types::Space,
    String,
) {
    let account = pds_account().await;
    let scope = format!("space:{SPACE_TYPE}?authority=*&collection={COLLECTION}");
    let mut app = TestApp::new().await;
    app.point_at_real_identity(PLC, &["atproto", &scope]);
    enable_flags(&app).await;
    let skey = format!("mw{}", &Uuid::new_v4().simple().to_string()[..10]);
    let (status, body) = hv_post(
        &app,
        &account.did,
        "com.atproto.space.createSpace",
        json!({ "spaceType": SPACE_TYPE, "skey": skey, "policy": { "$type": "com.atproto.memberspace.policy" } }),
    )
    .await;
    assert!(status.is_success(), "createSpace failed ({status}): {body}");
    let space_uri = body["uri"].as_str().expect("space uri").to_string();
    for i in 0..n {
        let (status, body) = hv_post(
            &app,
            &account.did,
            "com.atproto.space.createRecord",
            json!({ "space": space_uri, "collection": COLLECTION, "rkey": format!("pre{i:05}"),
                    "record": { "$type": COLLECTION, "text": format!("pre {i}") } }),
        )
        .await;
        assert!(
            status.is_success(),
            "createRecord failed ({status}): {body}"
        );
    }
    let space_did = space_uri
        .trim_start_matches("at://")
        .trim_start_matches("at:space/")
        .split('/')
        .next()
        .expect("a space did")
        .to_string();
    let space = happyview::spaces::db::get_space_by_address(
        &app.state.db,
        app.state.db_backend,
        &space_did,
        SPACE_TYPE,
        &skey,
    )
    .await
    .unwrap()
    .expect("space");
    (app, account, space_uri, space, scope)
}

/// Writes HappyView accepts while the repo is `migrating` reach the PDS, and
/// the PDS ends up holding exactly what HappyView does. Creates, updates and
/// deletes are sent throughout the move, as a user active at sign-in would.
/// A write may be turned away (a held catch-up, or the repo flipping under
/// it), but none is acknowledged and then lost.
#[tokio::test]
#[ignore]
#[serial]
async fn writes_accepted_while_a_repo_migrates_reach_the_pds() {
    common::require_db!();
    let _ = tracing_subscriber::fmt()
        .with_test_writer()
        .with_env_filter("happyview=info,warn")
        .try_init();
    let (app, account, space_uri, space, scope) = space_with_records(300).await;
    sign_in(&app, &account, &scope).await;
    start_migration(&app, &space.id, &account.did).await;
    let workers = Workers::one(&app.state);

    // rkey → text after each acknowledged write; `None` once deleted.
    let mut acknowledged: std::collections::BTreeMap<String, Option<String>> = Default::default();
    let mut refused = 0usize;
    let mut seen_migrating = false;
    for i in 0..5000 {
        let mode = repo_host_mode(&app, &space.id, &account.did).await;
        if mode == HostMode::Migrating {
            seen_migrating = true;
        } else if seen_migrating {
            break;
        } else {
            tokio::time::sleep(Duration::from_millis(10)).await;
            continue;
        }
        let (method, rkey, body) = match i % 3 {
            0 => {
                let rkey = format!("during{i:05}");
                let text = format!("created while migrating {i}");
                (
                    "com.atproto.space.createRecord",
                    (rkey.clone(), Some(text.clone())),
                    json!({ "space": space_uri, "collection": COLLECTION, "rkey": rkey,
                            "record": { "$type": COLLECTION, "text": text } }),
                )
            }
            1 => {
                let rkey = format!("pre{:05}", (i * 7) % 300);
                let text = format!("updated while migrating {i}");
                (
                    "com.atproto.space.putRecord",
                    (rkey.clone(), Some(text.clone())),
                    json!({ "space": space_uri, "collection": COLLECTION, "rkey": rkey,
                            "record": { "$type": COLLECTION, "text": text } }),
                )
            }
            _ => {
                let rkey = format!("pre{:05}", (i * 13) % 300);
                (
                    "com.atproto.space.deleteRecord",
                    (rkey.clone(), None),
                    json!({ "space": space_uri, "collection": COLLECTION, "rkey": rkey }),
                )
            }
        };
        let (status, resp) = hv_post(&app, &account.did, method, body).await;
        // Acknowledged, whichever path served it, the write must be on the
        // PDS at the end.
        if status.is_success() {
            acknowledged.insert(rkey.0, rkey.1);
        } else if status == StatusCode::SERVICE_UNAVAILABLE || status == StatusCode::CONFLICT {
            refused += 1;
        } else if status == StatusCode::NOT_FOUND || status == StatusCode::BAD_REQUEST {
            // A delete of a record already deleted, or the like.
        } else {
            panic!("{method} {} answered {status}: {resp}", rkey.0);
        }
    }
    assert!(seen_migrating, "the repo never reached migrating");

    let (status, result) = wait_for_migration(&app).await;
    workers.stop().await;
    assert_eq!(status, "completed", "{result}");
    assert_eq!(result["status"], "migrated", "{result}");
    assert_eq!(
        repo_host_mode(&app, &space.id, &account.did).await,
        HostMode::Native
    );
    println!(
        "writes acknowledged while migrating: {}, turned away: {refused}",
        acknowledged.len()
    );
    assert!(
        !acknowledged.is_empty(),
        "no write landed during the migration, so this test showed nothing"
    );

    let on_pds = pds_texts(&account, &space_uri).await;
    for (rkey, text) in &acknowledged {
        assert_eq!(
            on_pds.get(rkey),
            text.as_ref(),
            "an acknowledged write to {rkey} is not on the PDS"
        );
    }
    // A write acknowledged after the hand-off was forwarded to the PDS, and
    // reaches HappyView's index by sync, as for any native repo.
    sync_repo(&app.state, &space, &account.did)
        .await
        .expect("sync after the hand-off");
    let here: std::collections::BTreeMap<String, String> =
        happyview::spaces::db::list_all_space_records(
            &app.state.db,
            app.state.db_backend,
            &space.id,
            &account.did,
        )
        .await
        .unwrap()
        .into_iter()
        .map(|r| {
            (
                r.rkey,
                r.record["text"].as_str().unwrap_or_default().to_string(),
            )
        })
        .collect();
    assert_eq!(
        on_pds, here,
        "the PDS and HappyView disagree after the hand-off"
    );

    // Native sync carries on from the hand-off.
    let (s, w) = pds_post(
        Some(&account.token),
        "com.atproto.space.createRecord",
        json!({ "space": space_uri, "repo": account.did, "collection": COLLECTION,
                "record": { "$type": COLLECTION, "text": "later on PDS" } }),
    )
    .await;
    assert!(s < 300, "a later PDS write failed: {w}");
    let outcome = sync_repo(&app.state, &space, &account.did).await;
    assert!(
        matches!(outcome, Ok(SyncOutcome::Applied { .. })),
        "{outcome:?}"
    );
}

async fn set_mode(app: &TestApp, space_id: &str, did: &str, mode: HostMode) {
    let mut conn = app.state.db.acquire().await.unwrap();
    let mut st = happyview::spaces::db::get_or_create_repo_state(
        &mut conn,
        app.state.db_backend,
        space_id,
        did,
    )
    .await
    .unwrap();
    st.host_mode = mode;
    happyview::spaces::db::update_repo_state(&mut *conn, app.state.db_backend, &st)
        .await
        .unwrap();
}

/// HappyView's copy of the repo, as rkey → text.
async fn texts_here(
    app: &TestApp,
    space: &happyview::spaces::types::Space,
    did: &str,
) -> std::collections::BTreeMap<String, String> {
    happyview::spaces::db::list_all_space_records(
        &app.state.db,
        app.state.db_backend,
        &space.id,
        did,
    )
    .await
    .unwrap()
    .into_iter()
    .map(|r| {
        (
            r.rkey,
            r.record["text"].as_str().unwrap_or_default().to_string(),
        )
    })
    .collect()
}

/// The latest migration job's status and result, once it finished.
async fn latest_migration(app: &TestApp) -> (String, Value) {
    wait_for_migration(app).await
}

/// A repo whose records the PDS already holds (here, from a finished move
/// the repo was then taken back from) can be migrated again: the next run
/// sends only the difference and hands off.
#[tokio::test]
#[ignore]
#[serial]
async fn a_migration_that_ended_partway_can_be_run_again() {
    common::require_db!();
    let (app, account, space_uri, space, scope) = space_with_records(60).await;
    sign_in(&app, &account, &scope).await;
    start_migration(&app, &space.id, &account.did).await;
    let workers = Workers::one(&app.state);
    let (status, result) = latest_migration(&app).await;
    assert_eq!(status, "completed", "{result}");
    assert_eq!(result["status"], "migrated", "{result}");

    // What a run that stopped after replaying leaves: the PDS holds the
    // records, and the repo is HappyView's again. Then the user writes.
    set_mode(&app, &space.id, &account.did, HostMode::Polyfill).await;
    for (method, body) in [
        (
            "com.atproto.space.createRecord",
            json!({ "space": space_uri, "collection": COLLECTION, "rkey": "afterwards",
                    "record": { "$type": COLLECTION, "text": "written after the first run" } }),
        ),
        (
            "com.atproto.space.putRecord",
            json!({ "space": space_uri, "collection": COLLECTION, "rkey": "pre00001",
                    "record": { "$type": COLLECTION, "text": "changed after the first run" } }),
        ),
    ] {
        let (status, resp) = hv_post(&app, &account.did, method, body).await;
        assert!(status.is_success(), "{method} ({status}): {resp}");
    }

    // A second, distinct job: the first one is finished.
    tokio::time::sleep(Duration::from_millis(1100)).await;
    let enqueued = happyview::jobs::native::migrate_space_repo::enqueue_space_migration(
        &app.state,
        &space.id,
        &account.did,
        happyview::jobs::native::migrate_space_repo::MigrationVia::OAuthSession,
    )
    .await
    .unwrap();
    assert!(matches!(
        enqueued,
        happyview::jobs::native::migrate_space_repo::Enqueued::New(_)
    ));
    let (status, result) = latest_migration(&app).await;
    workers.stop().await;
    assert_eq!(status, "completed", "{result}");
    assert_eq!(result["status"], "migrated", "{result}");
    assert_eq!(
        repo_host_mode(&app, &space.id, &account.did).await,
        HostMode::Native
    );
    assert_eq!(
        pds_texts(&account, &space_uri).await,
        texts_here(&app, &space, &account.did).await
    );
}

/// A run whose worker died partway (the PDS took some batches; the run never
/// recorded them) is taken over once its lease runs out, and the run that
/// takes it picks up from what the PDS holds.
#[tokio::test]
#[ignore]
#[serial]
async fn a_migration_whose_worker_died_is_resumed() {
    common::require_db!();
    let (app, account, space_uri, space, scope) = space_with_records(130).await;
    // Sign in with the flag off, so login enqueues nothing; this test makes
    // the job itself.
    let sql = happyview::db::adapt_sql(
        "DELETE FROM happyview_instance_settings WHERE key = ?",
        app.state.db_backend,
    );
    happyview::db::query(&sql)
        .bind(happyview::feature_flags::FeatureFlag::SPACES_PDS_MIGRATION)
        .execute(&app.state.db)
        .await
        .unwrap();
    sign_in(&app, &account, &scope).await;
    let sql = happyview::db::adapt_sql(
        "INSERT INTO happyview_instance_settings (key, value) VALUES (?, 'true')",
        app.state.db_backend,
    );
    happyview::db::query(&sql)
        .bind(happyview::feature_flags::FeatureFlag::SPACES_PDS_MIGRATION)
        .execute(&app.state.db)
        .await
        .unwrap();

    // The dead run: it claimed the job, moved the repo to migrating, and the
    // PDS took its first two batches before the process went away.
    let enqueued = happyview::jobs::native::migrate_space_repo::enqueue_space_migration(
        &app.state,
        &space.id,
        &account.did,
        happyview::jobs::native::migrate_space_repo::MigrationVia::OAuthSession,
    )
    .await
    .unwrap();
    let happyview::jobs::native::migrate_space_repo::Enqueued::New(job_id) = enqueued else {
        panic!("a new job");
    };
    let sql = happyview::db::adapt_sql(
        "UPDATE happyview_jobs SET status = 'running', started_at = ?, attempt = 1, \
         claimed_by = 'a-worker-that-died', lease_until = ? WHERE id = ?",
        app.state.db_backend,
    );
    happyview::db::query(&sql)
        .bind(happyview::db::now_rfc3339())
        .bind(chrono::Utc::now().timestamp_millis() + 60_000)
        .bind(&job_id)
        .execute(&app.state.db)
        .await
        .unwrap();
    set_mode(&app, &space.id, &account.did, HostMode::Migrating).await;
    let records = happyview::spaces::db::list_all_space_records(
        &app.state.db,
        app.state.db_backend,
        &space.id,
        &account.did,
    )
    .await
    .unwrap();
    for mut body in happyview::jobs::native::migrate_space_repo::replay_batches(
        &space_uri,
        &account.did,
        &records,
    )
    .into_iter()
    .take(2)
    {
        body["space"] = json!(space_uri);
        let (status, resp) =
            pds_post(Some(&account.token), "com.atproto.space.applyWrites", body).await;
        assert!(status < 300, "the dead run's batch ({status}): {resp}");
    }

    // Its lease runs out, and recovery queues the job again.
    let sql = happyview::db::adapt_sql(
        "UPDATE happyview_jobs SET lease_until = 0 WHERE id = ?",
        app.state.db_backend,
    );
    happyview::db::query(&sql)
        .bind(&job_id)
        .execute(&app.state.db)
        .await
        .unwrap();
    happyview::jobs::worker::recover(&app.state).await;

    let workers = Workers::one(&app.state);
    let (status, result) = latest_migration(&app).await;
    workers.stop().await;
    assert_eq!(status, "completed", "{result}");
    assert_eq!(result["status"], "migrated", "{result}");
    assert_eq!(
        pds_texts(&account, &space_uri).await,
        texts_here(&app, &space, &account.did).await
    );
}

async fn ledger_rows(app: &TestApp, space_id: &str) -> i64 {
    let sql = happyview::db::adapt_sql(
        "SELECT COUNT(*) FROM happyview_space_migration_sent WHERE space_id = ?",
        app.state.db_backend,
    );
    let (n,): (i64,) = happyview::db::query_as(&sql)
        .bind(space_id)
        .fetch_one(&app.state.db)
        .await
        .unwrap();
    n
}

/// A migration paused partway resumes from what the PDS holds, including
/// changes made on HappyView while it waited: a record it had sent and
/// HappyView then deleted is deleted on the PDS too.
#[tokio::test]
#[ignore]
#[serial]
async fn a_paused_migration_resumes_from_what_the_pds_holds() {
    common::require_db!();
    let (app, account, space_uri, space, scope) = space_with_records(400).await;
    sign_in(&app, &account, &scope).await;
    start_migration(&app, &space.id, &account.did).await;
    let workers = Workers::one(&app.state);

    let sql = happyview::db::adapt_sql(
        "SELECT status, progress FROM happyview_jobs WHERE job_type = ?",
        app.state.db_backend,
    );
    let read = || async {
        let (status, progress): (String, String) = happyview::db::query_as(&sql)
            .bind(happyview::jobs::native::migrate_space_repo::JOB_TYPE)
            .fetch_one(&app.state.db)
            .await
            .unwrap();
        let written = serde_json::from_str::<Value>(&progress)
            .ok()
            .and_then(|p| p["records_written"].as_u64())
            .unwrap_or(0);
        (status, written)
    };
    let mut paused = false;
    for _ in 0..600 {
        let (status, written) = read().await;
        if status == "running" && written > 0 {
            set_job_status(&app, "running", "pausing").await;
            paused = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(paused, "the replay never got going");
    for _ in 0..240 {
        if read().await.0 != "pausing" {
            break;
        }
        tokio::time::sleep(Duration::from_millis(250)).await;
    }
    assert_eq!(read().await.0, "paused");
    assert_eq!(
        repo_host_mode(&app, &space.id, &account.did).await,
        HostMode::Polyfill
    );
    let partial = pds_texts(&account, &space_uri).await;
    assert!(
        partial.contains_key("pre00001"),
        "the first batch is on the PDS"
    );
    assert!(partial.len() < 400, "the pause stopped the replay");

    for (method, body) in [
        (
            "com.atproto.space.createRecord",
            json!({ "space": space_uri, "collection": COLLECTION, "rkey": "whilepaused",
                    "record": { "$type": COLLECTION, "text": "written while paused" } }),
        ),
        (
            "com.atproto.space.putRecord",
            json!({ "space": space_uri, "collection": COLLECTION, "rkey": "pre00000",
                    "record": { "$type": COLLECTION, "text": "changed while paused" } }),
        ),
        (
            "com.atproto.space.deleteRecord",
            json!({ "space": space_uri, "collection": COLLECTION, "rkey": "pre00001" }),
        ),
    ] {
        let (status, resp) = hv_post(&app, &account.did, method, body).await;
        assert!(status.is_success(), "{method} ({status}): {resp}");
    }

    set_job_status(&app, "paused", "pending").await;
    let (status, result) = latest_migration(&app).await;
    workers.stop().await;
    assert_eq!(status, "completed", "{result}");
    assert_eq!(result["status"], "migrated", "{result}");
    assert_eq!(
        pds_texts(&account, &space_uri).await,
        texts_here(&app, &space, &account.did).await
    );
}

async fn set_job_status(app: &TestApp, from: &str, to: &str) {
    let sql = happyview::db::adapt_sql(
        "UPDATE happyview_jobs SET status = ? WHERE job_type = ? AND status = ?",
        app.state.db_backend,
    );
    happyview::db::query(&sql)
        .bind(to)
        .bind(happyview::jobs::native::migrate_space_repo::JOB_TYPE)
        .bind(from)
        .execute(&app.state.db)
        .await
        .unwrap();
}

/// A migration cancelled partway removes from the PDS what it sent.
#[tokio::test]
#[ignore]
#[serial]
async fn a_cancelled_migration_leaves_nothing_on_the_pds() {
    common::require_db!();
    let (app, account, space_uri, space, scope) = space_with_records(400).await;
    sign_in(&app, &account, &scope).await;
    start_migration(&app, &space.id, &account.did).await;
    let workers = Workers::one(&app.state);

    // Cancel once the PDS has taken some of the repo.
    let sql = happyview::db::adapt_sql(
        "SELECT progress FROM happyview_jobs WHERE job_type = ? AND status = 'running'",
        app.state.db_backend,
    );
    let mut cancelled = false;
    for _ in 0..600 {
        let row: Option<(String,)> = happyview::db::query_as(&sql)
            .bind(happyview::jobs::native::migrate_space_repo::JOB_TYPE)
            .fetch_optional(&app.state.db)
            .await
            .unwrap();
        let written = row
            .and_then(|(p,)| serde_json::from_str::<Value>(&p).ok())
            .and_then(|p| p["records_written"].as_u64())
            .unwrap_or(0);
        if written > 0 {
            set_job_status(&app, "running", "cancelling").await;
            cancelled = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(cancelled, "the replay never got going");

    let sql = happyview::db::adapt_sql(
        "SELECT status, result FROM happyview_jobs WHERE job_type = ?",
        app.state.db_backend,
    );
    let mut outcome = None;
    for _ in 0..240 {
        let (status, result): (String, Option<String>) = happyview::db::query_as(&sql)
            .bind(happyview::jobs::native::migrate_space_repo::JOB_TYPE)
            .fetch_one(&app.state.db)
            .await
            .unwrap();
        if status == "cancelled" || status == "completed" || status == "failed" {
            outcome = Some((status, result));
            break;
        }
        tokio::time::sleep(Duration::from_millis(250)).await;
    }
    workers.stop().await;
    let (status, _) = outcome.expect("the job finished");
    assert_eq!(status, "cancelled");
    assert_eq!(
        repo_host_mode(&app, &space.id, &account.did).await,
        HostMode::Polyfill
    );
    assert!(
        pds_texts(&account, &space_uri).await.is_empty(),
        "the cancelled run's records are still on the PDS"
    );
    assert_eq!(ledger_rows(&app, &space.id).await, 0);
}

/// Start a migration of a repo of `n` records and pause it once the PDS has
/// taken some of it. Returns once the job is paused.
async fn pause_partway(app: &TestApp) {
    let sql = happyview::db::adapt_sql(
        "SELECT status, progress FROM happyview_jobs WHERE job_type = ?",
        app.state.db_backend,
    );
    let read = || async {
        let (status, progress): (String, String) = happyview::db::query_as(&sql)
            .bind(happyview::jobs::native::migrate_space_repo::JOB_TYPE)
            .fetch_one(&app.state.db)
            .await
            .unwrap();
        let written = serde_json::from_str::<Value>(&progress)
            .ok()
            .and_then(|p| p["records_written"].as_u64())
            .unwrap_or(0);
        (status, written)
    };
    let mut asked = false;
    for _ in 0..600 {
        let (status, written) = read().await;
        if status == "running" && written > 0 {
            set_job_status(app, "running", "pausing").await;
            asked = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(asked, "the replay never got going");
    for _ in 0..240 {
        if read().await.0 != "pausing" {
            break;
        }
        tokio::time::sleep(Duration::from_millis(250)).await;
    }
    assert_eq!(read().await.0, "paused");
}

/// A failed run removes what migrations sent and is still there as sent,
/// and only that: a record in the space HappyView never sent stays, and so
/// does a record it sent that was changed on the PDS since.
#[tokio::test]
#[ignore]
#[serial]
async fn a_failed_migration_removes_what_it_sent_and_nothing_else() {
    common::require_db!();
    let (app, account, space_uri, space, scope) = space_with_records(400).await;
    sign_in(&app, &account, &scope).await;
    start_migration(&app, &space.id, &account.did).await;
    let workers = Workers::one(&app.state);
    pause_partway(&app).await;
    assert!(ledger_rows(&app, &space.id).await > 0);

    // On the PDS meanwhile: a record HappyView never sent, and one it sent,
    // changed.
    for body in [
        json!({ "space": space_uri, "repo": account.did, "collection": COLLECTION, "rkey": "stranger",
                "record": { "$type": COLLECTION, "text": "not from HappyView" } }),
        json!({ "space": space_uri, "repo": account.did, "collection": COLLECTION, "rkey": "pre00000",
                "record": { "$type": COLLECTION, "text": "changed on the PDS" } }),
    ] {
        let (s, w) = pds_post(Some(&account.token), "com.atproto.space.putRecord", body).await;
        assert!(s < 300, "{w}");
    }

    // Resumed, the run finds the stranger and fails.
    set_job_status(&app, "paused", "pending").await;
    let (status, result) = latest_migration(&app).await;
    workers.stop().await;
    assert_eq!(status, "failed", "{result}");
    let left: Vec<String> = pds_texts(&account, &space_uri).await.into_keys().collect();
    assert_eq!(left, vec!["pre00000".to_string(), "stranger".to_string()]);
    assert_eq!(ledger_rows(&app, &space.id).await, 0);
    assert_eq!(
        repo_host_mode(&app, &space.id, &account.did).await,
        HostMode::Polyfill
    );
}

/// A migration cancelled while paused gets a run of its own that removes
/// what it sent.
#[tokio::test]
#[ignore]
#[serial]
async fn a_migration_cancelled_while_waiting_is_cleaned_up() {
    common::require_db!();
    let (app, account, space_uri, space, scope) = space_with_records(400).await;
    sign_in(&app, &account, &scope).await;
    start_migration(&app, &space.id, &account.did).await;
    let workers = Workers::one(&app.state);
    pause_partway(&app).await;
    let sent = ledger_rows(&app, &space.id).await;
    assert!(sent > 0);
    assert!(!pds_texts(&account, &space_uri).await.is_empty());

    let sql = happyview::db::adapt_sql(
        "SELECT id FROM happyview_jobs WHERE job_type = ? AND status = 'paused'",
        app.state.db_backend,
    );
    let (job_id,): (String,) = happyview::db::query_as(&sql)
        .bind(happyview::jobs::native::migrate_space_repo::JOB_TYPE)
        .fetch_one(&app.state.db)
        .await
        .unwrap();
    let resp = app
        .router
        .clone()
        .oneshot(
            app.authed_request()
                .method("POST")
                .uri(format!("/admin/jobs/{job_id}/cancel"))
                .header("content-type", "application/json")
                .body(Body::from("{}"))
                .unwrap(),
        )
        .await
        .unwrap();
    assert!(resp.status().is_success(), "cancel: {}", resp.status());

    let (status, result) = latest_migration(&app).await;
    workers.stop().await;
    assert_eq!(status, "completed", "{result}");
    assert_eq!(result["status"], "cleaned_up", "{result}");
    assert_eq!(result["records_removed"], sent, "{result}");
    assert!(pds_texts(&account, &space_uri).await.is_empty());
    assert_eq!(ledger_rows(&app, &space.id).await, 0);
}
/// Enqueue the repo's migration, as the trigger does for a session that may
/// write it.
async fn start_migration(app: &TestApp, space_id: &str, did: &str) {
    let enqueued = happyview::jobs::native::migrate_space_repo::enqueue_space_migration(
        &app.state,
        space_id,
        did,
        happyview::jobs::native::migrate_space_repo::MigrationVia::OAuthSession,
    )
    .await
    .expect("the migration is enqueued");
    assert!(
        matches!(
            enqueued,
            happyview::jobs::native::migrate_space_repo::Enqueued::New(_)
        ),
        "{enqueued:?}"
    );
}
