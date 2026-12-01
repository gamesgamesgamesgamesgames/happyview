//! `com.atproto.space.listWriters`, and its G1 name `listRepos`: the writer
//! set a space host serves to syncers.

mod common;

use axum::body::Body;
use axum::http::{Request, StatusCode};
use happyview::db::now_rfc3339;
use happyview::spaces::db as spaces_db;
use happyview::spaces::types::*;
use happyview::spaces::writers;
use http_body_util::BodyExt;
use serde_json::{Value, json};
use serial_test::serial;
use tower::ServiceExt;
use uuid::Uuid;

use common::app::TestApp;

const AUTHORITY: &str = "did:plc:listrepos-authority";
const SPACE_TYPE: &str = "com.example.listrepos";

async fn enable_spaces(app: &TestApp) {
    let (name, value) = app.admin_cookie();
    let req = Request::builder()
        .method("PUT")
        .uri("/admin/settings/feature.spaces_enabled")
        .header(name, value)
        .header("content-type", "application/json")
        .body(Body::from(json!({ "value": "true" }).to_string()))
        .unwrap();
    assert!(
        app.router
            .clone()
            .oneshot(req)
            .await
            .unwrap()
            .status()
            .is_success()
    );
}

/// A space `AUTHORITY` is a member of and may list, so these tests are about
/// the listing alone.
async fn create_space(app: &TestApp) -> (String, String) {
    let now = now_rfc3339();
    let id = Uuid::new_v4().to_string();
    let skey = format!("s{}", Uuid::new_v4().simple());
    let space = Space {
        id: id.clone(),
        did: AUTHORITY.to_string(),
        authority_did: AUTHORITY.to_string(),
        creator_did: AUTHORITY.to_string(),
        type_nsid: SPACE_TYPE.to_string(),
        skey: skey.clone(),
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
        .expect("create_space failed");
    spaces_db::add_member(
        &app.state.db,
        app.state.db_backend,
        &SpaceMember {
            id: Uuid::new_v4().to_string(),
            space_id: id.clone(),
            did: AUTHORITY.to_string(),
            access: MemberAccess::READ,
            is_delegation: false,
            granted_by: Some(AUTHORITY.to_string()),
            created_at: now_rfc3339(),
        },
    )
    .await
    .expect("add_member failed");
    (id, format!("at://{AUTHORITY}/space/{SPACE_TYPE}/{skey}"))
}

/// The current time as a TID.
fn tid_now() -> String {
    const ALPHABET: &[u8; 32] = b"234567abcdefghijklmnopqrstuvwxyz";
    let micros = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_micros() as u64;
    let value = micros << 10;
    (0..13)
        .rev()
        .map(|i| ALPHABET[((value >> (i * 5)) & 31) as usize] as char)
        .collect()
}

/// Report `repo` as having written, returning the space revision it got.
async fn write(app: &TestApp, space_id: &str, repo: &str) -> String {
    let mut conn = app.state.db.acquire().await.unwrap();
    let rev = tid_now();
    match writers::record(
        &mut conn,
        app.state.db_backend,
        space_id,
        repo,
        &rev,
        &[7; 32],
    )
    .await
    .unwrap()
    {
        writers::Recorded::Advanced { space_rev, .. } => space_rev,
        writers::Recorded::Stale => panic!("a fresh rev should advance"),
    }
}

async fn list(app: &TestApp, query: &str) -> Value {
    call(app, "listRepos", query).await
}

async fn list_writers(app: &TestApp, query: &str) -> Value {
    call(app, "listWriters", query).await
}

async fn call(app: &TestApp, method: &str, query: &str) -> Value {
    let (name, value) = common::auth::admin_cookie_header(AUTHORITY, &app.state.cookie_key);
    let req = Request::builder()
        .uri(format!("/xrpc/com.atproto.space.{method}?{query}"))
        .header(name, value)
        .body(Body::empty())
        .unwrap();
    let resp = app.router.clone().oneshot(req).await.unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    serde_json::from_slice(&resp.into_body().collect().await.unwrap().to_bytes()).unwrap()
}

fn dids(body: &Value) -> Vec<String> {
    body["repos"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| r["did"].as_str().unwrap().to_string())
        .collect()
}

#[tokio::test]
#[serial]
async fn lists_each_writer_with_its_revisions_and_hash() {
    common::require_db!();
    let app = TestApp::new().await;
    enable_spaces(&app).await;
    let (space_id, space) = create_space(&app).await;
    let space_rev = write(&app, &space_id, "did:plc:alice").await;

    let body = list(&app, &format!("space={}", urlencoding::encode(&space))).await;
    let repo = &body["repos"][0];
    assert_eq!(repo["did"], json!("did:plc:alice"));
    assert!(repo["repoRev"].is_string());
    assert!(repo["data"]["$bytes"].is_string());
    // Syncers that predate proposal 0016 read `hash`.
    assert_eq!(repo["hash"], repo["data"]);
    assert_eq!(repo["spaceRev"], json!(space_rev));
    // Syncers on the alpha lexicon read `rev`. Sent until v3.
    assert_eq!(repo["rev"], repo["repoRev"]);
}

/// Writers come back in the order the space host sequenced their updates, and
/// the cursor is the space revision to resume after.
#[tokio::test]
#[serial]
async fn pages_through_writers_in_space_revision_order() {
    common::require_db!();
    let app = TestApp::new().await;
    enable_spaces(&app).await;
    let (space_id, space) = create_space(&app).await;
    for did in ["did:plc:c", "did:plc:a", "did:plc:b"] {
        write(&app, &space_id, did).await;
    }

    let space = urlencoding::encode(&space);
    let first = list(&app, &format!("space={space}&limit=2")).await;
    assert_eq!(dids(&first), ["did:plc:c", "did:plc:a"]);
    let cursor = first["cursor"]
        .as_str()
        .expect("a page with repos has a cursor");
    assert_eq!(first["repos"][1]["spaceRev"], json!(cursor));

    let second = list(&app, &format!("space={space}&limit=2&cursor={cursor}")).await;
    assert_eq!(dids(&second), ["did:plc:b"]);
    let cursor = second["cursor"]
        .as_str()
        .expect("a page with repos has a cursor");

    let third = list(&app, &format!("space={space}&limit=2&cursor={cursor}")).await;
    assert!(dids(&third).is_empty());
    assert!(third.get("cursor").is_none(), "an empty page has no cursor");
}

/// A syncer that saw a gap resumes from the last space revision it processed.
#[tokio::test]
#[serial]
async fn a_cursor_lists_only_repos_updated_after_it() {
    common::require_db!();
    let app = TestApp::new().await;
    enable_spaces(&app).await;
    let (space_id, space) = create_space(&app).await;
    write(&app, &space_id, "did:plc:early").await;
    let seen = write(&app, &space_id, "did:plc:middle").await;
    write(&app, &space_id, "did:plc:late").await;

    let body = list(
        &app,
        &format!("space={}&cursor={seen}", urlencoding::encode(&space)),
    )
    .await;
    assert_eq!(dids(&body), ["did:plc:late"]);
}

fn writer_repos(body: &Value) -> Vec<String> {
    body["repos"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| r["repo"].as_str().unwrap().to_string())
        .collect()
}

/// listWriters answers in the lexicon's shape: `#repoWrite` items with
/// `repo`, `repoRev`, `data` and `spaceRev`.
#[tokio::test]
#[serial]
async fn list_writers_answers_repo_write_items() {
    common::require_db!();
    let app = TestApp::new().await;
    enable_spaces(&app).await;
    let (space_id, space) = create_space(&app).await;
    let space_rev = write(&app, &space_id, "did:plc:alice").await;

    let body = list_writers(&app, &format!("space={}", urlencoding::encode(&space))).await;
    let repo = &body["repos"][0];
    assert_eq!(repo["$type"], json!("com.atproto.space.defs#repoWrite"));
    assert_eq!(repo["repo"], json!("did:plc:alice"));
    assert!(repo["repoRev"].is_string());
    assert_eq!(
        repo["data"]["$bytes"],
        json!("BwcHBwcHBwcHBwcHBwcHBwcHBwcHBwcHBwcHBwcHBwc")
    );
    assert_eq!(repo["spaceRev"], json!(space_rev));
    assert!(repo.get("prevSpaceRev").is_none());
    assert_eq!(body["cursor"], json!(space_rev));
}

/// The `at:space/` form of the space ref reaches the same space.
#[tokio::test]
#[serial]
async fn list_writers_takes_the_at_space_ref() {
    common::require_db!();
    let app = TestApp::new().await;
    enable_spaces(&app).await;
    let (space_id, space) = create_space(&app).await;
    write(&app, &space_id, "did:plc:alice").await;

    let at_space = space
        .replacen("at://", "at:space/", 1)
        .replacen("/space/", "/", 1);
    let body = list_writers(&app, &format!("space={}", urlencoding::encode(&at_space))).await;
    assert_eq!(writer_repos(&body), ["did:plc:alice"]);
}

/// listWriters pages in space revision order, and its cursor is the space
/// revision to resume after (exclusive).
#[tokio::test]
#[serial]
async fn list_writers_pages_and_resumes_after_a_space_revision() {
    common::require_db!();
    let app = TestApp::new().await;
    enable_spaces(&app).await;
    let (space_id, space) = create_space(&app).await;
    write(&app, &space_id, "did:plc:c").await;
    let seen = write(&app, &space_id, "did:plc:a").await;
    write(&app, &space_id, "did:plc:b").await;

    let space = urlencoding::encode(&space);
    let first = list_writers(&app, &format!("space={space}&limit=2")).await;
    assert_eq!(writer_repos(&first), ["did:plc:c", "did:plc:a"]);
    assert_eq!(first["cursor"], json!(seen));

    let second = list_writers(&app, &format!("space={space}&limit=2&cursor={seen}")).await;
    assert_eq!(writer_repos(&second), ["did:plc:b"]);
    let cursor = second["cursor"].as_str().unwrap();

    let third = list_writers(&app, &format!("space={space}&cursor={cursor}")).await;
    assert!(writer_repos(&third).is_empty());
    assert!(third.get("cursor").is_none());
}

/// An unknown space answers SpaceNotFound.
#[tokio::test]
#[serial]
async fn list_writers_answers_space_not_found_for_an_unknown_space() {
    common::require_db!();
    let app = TestApp::new().await;
    enable_spaces(&app).await;
    let (name, value) = common::auth::admin_cookie_header(AUTHORITY, &app.state.cookie_key);
    let space = format!("at:space/{AUTHORITY}/{SPACE_TYPE}/missing");
    let req = Request::builder()
        .uri(format!(
            "/xrpc/com.atproto.space.listWriters?space={}",
            urlencoding::encode(&space)
        ))
        .header(name, value)
        .body(Body::empty())
        .unwrap();
    let resp = app.router.clone().oneshot(req).await.unwrap();
    let status = resp.status();
    let body: Value =
        serde_json::from_slice(&resp.into_body().collect().await.unwrap().to_bytes()).unwrap();
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert_eq!(body["error"], json!("SpaceNotFound"));
}
