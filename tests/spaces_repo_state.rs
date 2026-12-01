mod common;

use axum::body::Body;
use axum::http::{HeaderName, HeaderValue, Request, StatusCode};
use happyview::db::now_rfc3339;
use happyview::spaces::db as spaces_db;
use happyview::spaces::types::*;
use http_body_util::BodyExt;
use serde_json::{Value, json};
use serial_test::serial;
use tower::ServiceExt;
use uuid::Uuid;

use common::app::TestApp;

const TYPE_NSID: &str = "com.example.repostate";
const COLLECTION: &str = "com.example.item";

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

fn rand_did(label: &str) -> String {
    format!("did:plc:{label}{}", Uuid::new_v4().simple())
}

fn rand_skey(label: &str) -> String {
    format!("{label}{}", Uuid::new_v4().simple())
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
    assert!(
        app.router
            .clone()
            .oneshot(req)
            .await
            .unwrap()
            .status()
            .is_success(),
        "failed to enable spaces"
    );
}

fn cookie_for(app: &TestApp, did: &str) -> (HeaderName, HeaderValue) {
    common::auth::admin_cookie_header(did, &app.state.cookie_key)
}

async fn json_of(resp: axum::http::Response<Body>) -> Value {
    let body = resp.into_body().collect().await.unwrap().to_bytes();
    serde_json::from_slice(&body).unwrap_or(json!(null))
}

async fn create_space(app: &TestApp, authority: &str, skey: &str) -> (String, String) {
    let now = now_rfc3339();
    let id = Uuid::new_v4().to_string();
    let space = Space {
        id: id.clone(),
        did: authority.to_string(),
        authority_did: authority.to_string(),
        creator_did: authority.to_string(),
        type_nsid: TYPE_NSID.to_string(),
        skey: skey.to_string(),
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
    let uri = format!("at://{authority}/space/{TYPE_NSID}/{skey}");
    (id, uri)
}

async fn add_member(app: &TestApp, space_id: &str, did: &str, access: MemberAccess) {
    spaces_db::add_member(
        &app.state.db,
        app.state.db_backend,
        &SpaceMember {
            id: Uuid::new_v4().to_string(),
            space_id: space_id.to_string(),
            did: did.to_string(),
            access,
            is_delegation: false,
            granted_by: None,
            created_at: now_rfc3339(),
        },
    )
    .await
    .expect("add_member failed");
}

async fn setup(label: &str) -> (TestApp, String, String, String) {
    let app = TestApp::new().await;
    enable_spaces(&app).await;
    let authority = rand_did(label);
    let (space_id, space_uri) = create_space(&app, &authority, &rand_skey(label)).await;
    add_member(&app, &space_id, &authority, MemberAccess::WRITE).await;
    (app, space_id, space_uri, authority)
}

async fn create_record(app: &TestApp, space_uri: &str, did: &str, body: Value) -> Value {
    let (name, value) = cookie_for(app, did);
    let req = Request::builder()
        .method("POST")
        .uri("/xrpc/com.atproto.space.createRecord")
        .header("content-type", "application/json")
        .header(name, value)
        .body(Body::from(
            json!({ "space": space_uri, "collection": COLLECTION, "record": body }).to_string(),
        ))
        .unwrap();
    let resp = app.router.clone().oneshot(req).await.unwrap();
    assert!(
        resp.status().is_success(),
        "createRecord failed: {}",
        resp.status()
    );
    json_of(resp).await
}

async fn get_repo_state(app: &TestApp, space_uri: &str, did: &str) -> Value {
    let (name, value) = cookie_for(app, did);
    let req = Request::builder()
        .method("GET")
        .uri(format!(
            "/xrpc/com.atproto.space.getRepoState?space={}&did={}",
            urlencoding::encode(space_uri),
            urlencoding::encode(did)
        ))
        .header(name, value)
        .body(Body::empty())
        .unwrap();
    let resp = app.router.clone().oneshot(req).await.unwrap();
    assert_eq!(resp.status(), StatusCode::OK, "getRepoState failed");
    json_of(resp).await
}

async fn list_repo_ops(app: &TestApp, space_uri: &str, did: &str, extra: &str) -> Value {
    let (name, value) = cookie_for(app, did);
    let req = Request::builder()
        .method("GET")
        .uri(format!(
            "/xrpc/com.atproto.space.listRepoOps?space={}&did={}{extra}",
            urlencoding::encode(space_uri),
            urlencoding::encode(did)
        ))
        .header(name, value)
        .body(Body::empty())
        .unwrap();
    let resp = app.router.clone().oneshot(req).await.unwrap();
    assert_eq!(resp.status(), StatusCode::OK, "listRepoOps failed");
    json_of(resp).await
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[tokio::test]
#[serial]
async fn write_populates_commit() {
    common::require_db!();
    let (app, _space_id, space_uri, did) = setup("commit").await;

    // No writes yet: no commit exists.
    let before = get_repo_state(&app, &space_uri, &did).await;
    assert!(
        before["commit"].is_null(),
        "a repo with no writes must have no commit, got {before}"
    );

    create_record(&app, &space_uri, &did, json!({ "text": "hello" })).await;

    let after = get_repo_state(&app, &space_uri, &did).await;
    let commit = &after["commit"];
    assert!(!commit.is_null(), "commit must exist after a write");
    assert_eq!(commit["ver"], 1);
    // Byte fields are lexicon `bytes`: {"$bytes": "<standard base64>"}, not
    // bare strings, which other implementations cannot parse.
    for field in ["hash", "ikm", "sig", "mac"] {
        assert!(
            commit[field]["$bytes"].as_str().is_some(),
            "{field} must be a lexicon bytes value, got {}",
            commit[field]
        );
    }
    assert!(commit["rev"].as_str().is_some(), "rev must be set");
    assert!(after["rev"].as_str().is_some());
}

#[tokio::test]
#[serial]
async fn commit_carries_a_deniable_signature() {
    common::require_db!();
    let (app, _space_id, space_uri, did) = setup("sig").await;
    create_record(&app, &space_uri, &did, json!({ "text": "hi" })).await;

    let state = get_repo_state(&app, &space_uri, &did).await;
    let commit = state["commit"].as_object().expect("commit must exist");

    // See `SignedCommit::sig` for what the signature covers and why.
    assert!(
        commit.contains_key("sig"),
        "commits must carry a signature, got {commit:?}"
    );
    for field in ["ver", "hash", "ikm", "sig", "mac", "rev"] {
        assert!(
            commit.contains_key(field),
            "signedCommit is missing {field}: {commit:?}"
        );
    }
    assert_eq!(commit["ver"], json!(1));
}

#[tokio::test]
#[serial]
async fn lthash_remove_undoes_add() {
    common::require_db!();
    let (app, _space_id, space_uri, did) = setup("lthash").await;

    async fn delete(app: &TestApp, space_uri: &str, did: &str, rkey: &str) {
        let (name, value) = cookie_for(app, did);
        let req = Request::builder()
            .method("POST")
            .uri("/xrpc/com.atproto.space.deleteRecord")
            .header("content-type", "application/json")
            .header(name, value)
            .body(Body::from(
                json!({ "space": space_uri, "collection": COLLECTION, "rkey": rkey }).to_string(),
            ))
            .unwrap();
        let resp = app.router.clone().oneshot(req).await.unwrap();
        assert!(
            resp.status().is_success(),
            "deleteRecord failed: {}",
            resp.status()
        );
    }

    fn rkey_of(created: &Value) -> String {
        created["uri"]
            .as_str()
            .expect("uri")
            .rsplit('/')
            .next()
            .expect("rkey")
            .to_string()
    }

    // Record A stays put; record B is the one we add then remove.
    create_record(&app, &space_uri, &did, json!({ "text": "keeper" })).await;
    let hash_a = get_repo_state(&app, &space_uri, &did).await["commit"]["hash"]["$bytes"]
        .as_str()
        .expect("hash")
        .to_string();

    let b = create_record(&app, &space_uri, &did, json!({ "text": "transient" })).await;
    let hash_ab = get_repo_state(&app, &space_uri, &did).await["commit"]["hash"]["$bytes"]
        .as_str()
        .expect("hash")
        .to_string();
    assert_ne!(
        hash_a, hash_ab,
        "adding a record must change the multiset hash"
    );

    delete(&app, &space_uri, &did, &rkey_of(&b)).await;
    let hash_after_delete =
        get_repo_state(&app, &space_uri, &did).await["commit"]["hash"]["$bytes"]
            .as_str()
            .expect("hash")
            .to_string();

    assert_eq!(
        hash_a, hash_after_delete,
        "removing B must return the hash to its exact pre-B value"
    );
}

#[tokio::test]
#[serial]
async fn list_repo_ops_returns_ops_and_bundled_commit() {
    common::require_db!();
    let (app, _space_id, space_uri, did) = setup("ops").await;
    create_record(&app, &space_uri, &did, json!({ "text": "one" })).await;

    let body = list_repo_ops(&app, &space_uri, &did, "").await;
    let ops = body["ops"].as_array().expect("ops array");
    assert_eq!(ops.len(), 1, "expected exactly one op, got {body}");
    assert_eq!(ops[0]["action"], "create");
    assert_eq!(ops[0]["collection"], COLLECTION);
    assert_eq!(ops[0]["idx"], 0);
    assert!(ops[0]["cid"].as_str().is_some());
    assert!(
        ops[0]["prev"].is_null(),
        "a create has nothing to link back to"
    );

    assert!(
        body["cursor"].is_null(),
        "page is not full, so there is no next page"
    );
    assert!(
        !body["commit"].is_null(),
        "listRepoOps must bundle the current MAC'd hash"
    );
    assert_eq!(body["commit"]["hash"], {
        let s = get_repo_state(&app, &space_uri, &did).await;
        s["commit"]["hash"].clone()
    });
}

#[tokio::test]
#[serial]
async fn get_repo_returns_car_after_write() {
    common::require_db!();
    let (app, _space_id, space_uri, did) = setup("car").await;
    create_record(&app, &space_uri, &did, json!({ "text": "in a car" })).await;

    let (name, value) = cookie_for(&app, &did);
    let req = Request::builder()
        .method("GET")
        .uri(format!(
            "/xrpc/com.atproto.space.getRepo?space={}&did={}",
            urlencoding::encode(&space_uri),
            urlencoding::encode(&did)
        ))
        .header(name, value)
        .body(Body::empty())
        .unwrap();
    let resp = app.router.clone().oneshot(req).await.unwrap();
    assert_eq!(resp.status(), StatusCode::OK, "getRepo must succeed");
    assert_eq!(
        resp.headers().get("content-type").unwrap(),
        "application/vnd.ipld.car"
    );
    let bytes = resp.into_body().collect().await.unwrap().to_bytes();
    assert!(bytes.len() > 10, "CAR body looks empty");
}

#[tokio::test]
#[serial]
async fn apply_writes_shares_one_rev_with_ordered_idx() {
    common::require_db!();
    let (app, _space_id, space_uri, did) = setup("batch").await;

    let (name, value) = cookie_for(&app, &did);
    let req = Request::builder()
        .method("POST")
        .uri("/xrpc/com.atproto.space.applyWrites")
        .header("content-type", "application/json")
        .header(name, value)
        .body(Body::from(
            json!({
                "space": space_uri,
                "writes": [
                    { "action": "create", "collection": COLLECTION, "value": { "n": 1 } },
                    { "action": "create", "collection": COLLECTION, "value": { "n": 2 } },
                    { "action": "create", "collection": COLLECTION, "value": { "n": 3 } },
                ]
            })
            .to_string(),
        ))
        .unwrap();
    let resp = app.router.clone().oneshot(req).await.unwrap();
    assert!(
        resp.status().is_success(),
        "applyWrites failed: {}",
        resp.status()
    );

    let body = list_repo_ops(&app, &space_uri, &did, "").await;
    let ops = body["ops"].as_array().expect("ops");
    assert_eq!(ops.len(), 3);

    let rev = ops[0]["rev"].as_str().expect("rev");
    for (i, op) in ops.iter().enumerate() {
        assert_eq!(op["rev"].as_str().unwrap(), rev, "batch shares one rev");
        assert_eq!(op["idx"], i as i64, "ops are ordered by idx within the rev");
    }

    // One commit for the whole batch, stamped with the batch rev.
    let state = get_repo_state(&app, &space_uri, &did).await;
    assert_eq!(state["commit"]["rev"].as_str().unwrap(), rev);
}

#[tokio::test]
#[serial]
async fn list_repo_ops_paginates_within_a_batch_rev() {
    common::require_db!();
    let (app, _space_id, space_uri, did) = setup("page").await;

    let writes: Vec<Value> = (0..5)
        .map(|n| json!({ "action": "create", "collection": COLLECTION, "value": { "n": n } }))
        .collect();
    let (name, value) = cookie_for(&app, &did);
    let req = Request::builder()
        .method("POST")
        .uri("/xrpc/com.atproto.space.applyWrites")
        .header("content-type", "application/json")
        .header(name, value)
        .body(Body::from(
            json!({ "space": space_uri, "writes": writes }).to_string(),
        ))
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

    let mut seen = Vec::new();
    let mut extra = "&limit=2".to_string();
    loop {
        let body = list_repo_ops(&app, &space_uri, &did, &extra).await;
        let ops = body["ops"].as_array().unwrap().clone();
        assert!(ops.len() <= 2, "page must respect the limit");
        for op in &ops {
            seen.push(op["idx"].as_i64().unwrap());
        }
        match body["cursor"].as_str() {
            Some(c) => extra = format!("&limit=2&cursor={}", urlencoding::encode(c)),
            None => break,
        }
    }

    assert_eq!(
        seen,
        vec![0, 1, 2, 3, 4],
        "every op in the batch must be visited exactly once, in order"
    );
}

// ---------------------------------------------------------------------------
// Host mode
// ---------------------------------------------------------------------------

#[tokio::test]
#[serial]
async fn a_new_repo_starts_in_polyfill_mode() {
    common::require_db!();
    let (app, space_id, space_uri, did) = setup("hostmode").await;
    create_record(&app, &space_uri, &did, json!({ "text": "hi" })).await;

    let mut conn = app.state.db.acquire().await.unwrap();
    let state = happyview::spaces::db::get_or_create_repo_state(
        &mut conn,
        app.state.db_backend,
        &space_id,
        &did,
    )
    .await
    .unwrap();

    // Every repo starts where HappyView is authoritative; nothing is native
    // until a migration has verified the handoff.
    assert_eq!(
        state.host_mode,
        happyview::spaces::host_mode::HostMode::Polyfill
    );
    assert!(state.sync_cursor.is_none());
}

/// A batch for a repo hosted on its author's PDS goes there, as a single write
/// does. With no session to send it with, it is refused, and HappyView's copy
/// is left as it was rather than forked from the PDS's.
#[tokio::test]
#[serial]
async fn a_native_repo_refuses_a_local_batch() {
    common::require_db!();
    let (app, space_id, space_uri, did) = setup("hostmode3").await;
    create_record(&app, &space_uri, &did, json!({ "text": "one" })).await;

    let mut conn = app.state.db.acquire().await.unwrap();
    let mut state = happyview::spaces::db::get_or_create_repo_state(
        &mut conn,
        app.state.db_backend,
        &space_id,
        &did,
    )
    .await
    .unwrap();
    state.host_mode = happyview::spaces::host_mode::HostMode::Native;
    happyview::spaces::db::update_repo_state(&mut *conn, app.state.db_backend, &state)
        .await
        .unwrap();
    drop(conn);
    let count = |app: &TestApp| {
        let sql = happyview::db::adapt_sql(
            "SELECT COUNT(*) FROM happyview_space_records WHERE space_id = ?",
            app.state.db_backend,
        );
        let (db, id) = (app.state.db.clone(), space_id.clone());
        async move {
            let (n,): (i64,) = happyview::db::query_as(&sql)
                .bind(id)
                .fetch_one(&db)
                .await
                .unwrap();
            n
        }
    };
    let before = count(&app).await;

    let (name, value) = cookie_for(&app, &did);
    let req = Request::builder()
        .method("POST")
        .uri("/xrpc/com.atproto.space.applyWrites")
        .header(name, value)
        .header("content-type", "application/json")
        .body(Body::from(
            json!({
                "space": space_uri,
                "writes": [{
                    "action": "create",
                    "collection": "com.example.item",
                    "value": { "text": "two" },
                }],
            })
            .to_string(),
        ))
        .unwrap();
    let resp = app.router.clone().oneshot(req).await.unwrap();
    assert_eq!(
        resp.status(),
        StatusCode::FORBIDDEN,
        "a native repo with no PDS session must refuse the batch"
    );
    assert_eq!(count(&app).await, before, "nothing is written locally");
}

#[tokio::test]
#[serial]
async fn a_native_repo_refuses_local_writes_and_keeps_its_mode() {
    common::require_db!();
    let (app, space_id, space_uri, did) = setup("hostmode2").await;
    create_record(&app, &space_uri, &did, json!({ "text": "one" })).await;

    let mut conn = app.state.db.acquire().await.unwrap();
    let mut state = happyview::spaces::db::get_or_create_repo_state(
        &mut conn,
        app.state.db_backend,
        &space_id,
        &did,
    )
    .await
    .unwrap();
    state.host_mode = happyview::spaces::host_mode::HostMode::Native;
    state.sync_cursor = Some("3kcursor".into());
    happyview::spaces::db::update_repo_state(&mut *conn, app.state.db_backend, &state)
        .await
        .unwrap();
    drop(conn);

    // Once the PDS is the source of truth, HappyView must not accept a local
    // write; see `forward_write_if_native`.
    let (name, value) = cookie_for(&app, &did);
    let req = Request::builder()
        .method("POST")
        .uri("/xrpc/com.atproto.space.createRecord")
        .header(name, value)
        .header("content-type", "application/json")
        .body(Body::from(
            json!({
                "space": space_uri,
                "collection": "com.example.item",
                "record": { "text": "two" },
            })
            .to_string(),
        ))
        .unwrap();
    let resp = app.router.clone().oneshot(req).await.unwrap();
    assert_eq!(
        resp.status(),
        StatusCode::FORBIDDEN,
        "a native repo with no PDS session must refuse the write"
    );

    // The refusal must not change where the repo lives.
    let mut conn = app.state.db.acquire().await.unwrap();
    let after = happyview::spaces::db::get_or_create_repo_state(
        &mut conn,
        app.state.db_backend,
        &space_id,
        &did,
    )
    .await
    .unwrap();

    assert_eq!(
        after.host_mode,
        happyview::spaces::host_mode::HostMode::Native
    );
    assert_eq!(after.sync_cursor.as_deref(), Some("3kcursor"));
}

async fn repo_state_rows(app: &TestApp) -> i64 {
    let sql = happyview::db::adapt_sql(
        "SELECT COUNT(*) FROM happyview_space_repo_state",
        app.state.db_backend,
    );
    happyview::db::query_scalar(&sql)
        .fetch_one(&app.state.db)
        .await
        .expect("count repo states")
}

/// A sync read by `reader` of `method` for `author`, as status and body.
async fn sync_read(
    app: &TestApp,
    method: &str,
    space_uri: &str,
    reader: &str,
    author: &str,
) -> (StatusCode, Value) {
    let (name, value) = cookie_for(app, reader);
    let req = Request::builder()
        .method("GET")
        .uri(format!(
            "/xrpc/com.atproto.space.{method}?space={}&did={}",
            urlencoding::encode(space_uri),
            urlencoding::encode(author)
        ))
        .header(name, value)
        .body(Body::empty())
        .unwrap();
    let resp = app.router.clone().oneshot(req).await.unwrap();
    (resp.status(), json_of(resp).await)
}

/// A space whose authority can read it and an author who is a member but has
/// never written there, so has no repo state.
async fn setup_unwritten_author(label: &str) -> (TestApp, String, String, String) {
    let (app, space_id, space_uri, reader) = setup(label).await;
    let author = rand_did(label);
    add_member(&app, &space_id, &author, MemberAccess::WRITE).await;
    (app, space_uri, reader, author)
}

#[tokio::test]
#[serial]
async fn get_latest_commit_for_an_unwritten_author_answers_empty_and_stores_nothing() {
    common::require_db!();
    let (app, space_uri, reader, author) = setup_unwritten_author("unwrittenlc").await;
    let before = repo_state_rows(&app).await;

    for method in ["getLatestCommit", "getRepoState"] {
        let (status, body) = sync_read(&app, method, &space_uri, &reader, &author).await;
        assert_eq!(status, StatusCode::OK, "{method}: {body}");
        assert!(body["rev"].is_null(), "{method}: {body}");
        assert!(body["commit"].is_null(), "{method}: {body}");
    }

    assert_eq!(repo_state_rows(&app).await, before);
}

#[tokio::test]
#[serial]
async fn get_repo_for_an_unwritten_author_is_not_found_and_stores_nothing() {
    common::require_db!();
    let (app, space_uri, reader, author) = setup_unwritten_author("unwrittenrepo").await;
    let before = repo_state_rows(&app).await;

    let (status, body) = sync_read(&app, "getRepo", &space_uri, &reader, &author).await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{body}");
    assert_eq!(body["error"], "no commit exists for this repo");

    assert_eq!(repo_state_rows(&app).await, before);
}

#[tokio::test]
#[serial]
async fn list_repo_ops_for_an_unwritten_author_answers_empty_and_stores_nothing() {
    common::require_db!();
    let (app, space_uri, reader, author) = setup_unwritten_author("unwrittenops").await;
    let before = repo_state_rows(&app).await;

    let (status, body) = sync_read(&app, "listRepoOps", &space_uri, &reader, &author).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["ops"], json!([]), "{body}");
    assert!(body["commit"].is_null(), "{body}");

    assert_eq!(repo_state_rows(&app).await, before);
}

#[tokio::test]
#[serial]
async fn an_unwritten_author_still_gets_state_on_first_write() {
    common::require_db!();
    let (app, space_uri, _reader, author) = setup_unwritten_author("unwrittenwrite").await;
    sync_read(&app, "getLatestCommit", &space_uri, &author, &author).await;
    let before = repo_state_rows(&app).await;

    create_record(&app, &space_uri, &author, json!({ "text": "first" })).await;

    assert_eq!(repo_state_rows(&app).await, before + 1);
    let (status, body) = sync_read(&app, "getLatestCommit", &space_uri, &author, &author).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(!body["commit"].is_null(), "{body}");
}

async fn post_as(
    app: &TestApp,
    did: &str,
    method: &str,
    body: Value,
) -> axum::http::Response<Body> {
    let (name, value) = cookie_for(app, did);
    let req = Request::builder()
        .method("POST")
        .uri(format!("/xrpc/{method}"))
        .header("content-type", "application/json")
        .header(name, value)
        .body(Body::from(body.to_string()))
        .unwrap();
    app.router.clone().oneshot(req).await.unwrap()
}

/// While a migration holds a repo's writes for its last catch-up, every
/// record write to that repo answers 503 with Retry-After and changes
/// nothing; once the hold is gone, writes land again. Each write path checks
/// inside its own transaction, so a write that read the repo as hosted here
/// before the hold, or before the hand-off, is refused too.
#[tokio::test]
#[serial]
async fn every_record_write_waits_while_a_migration_holds_the_repo() {
    common::require_db!();
    let (app, space_id, space_uri, did) = setup("held").await;
    let existing = create_record(&app, &space_uri, &did, json!({ "n": 0 })).await;
    let rkey = existing["uri"]
        .as_str()
        .unwrap()
        .rsplit('/')
        .next()
        .unwrap()
        .to_string();

    let sql = happyview::db::adapt_sql(
        "INSERT INTO happyview_space_write_holds (space_id, author_did, until_ms) VALUES (?, ?, ?)",
        app.state.db_backend,
    );
    happyview::db::query(&sql)
        .bind(&space_id)
        .bind(&did)
        .bind(chrono::Utc::now().timestamp_millis() + 60_000)
        .execute(&app.state.db)
        .await
        .unwrap();
    let before = get_repo_state(&app, &space_uri, &did).await;

    for (method, body) in [
        (
            "com.atproto.space.createRecord",
            json!({ "space": space_uri, "collection": COLLECTION, "record": { "n": 1 } }),
        ),
        (
            "com.atproto.space.putRecord",
            json!({ "space": space_uri, "collection": COLLECTION, "rkey": rkey, "record": { "n": 2 } }),
        ),
        (
            "com.atproto.space.deleteRecord",
            json!({ "space": space_uri, "collection": COLLECTION, "rkey": rkey }),
        ),
        (
            "com.atproto.space.applyWrites",
            json!({ "space": space_uri, "writes": [
                { "action": "create", "collection": COLLECTION, "value": { "n": 3 } },
            ] }),
        ),
        (
            "com.atproto.space.clearRecords",
            json!({ "space": space_uri, "repo": did }),
        ),
    ] {
        let resp = post_as(&app, &did, method, body).await;
        assert_eq!(resp.status(), StatusCode::SERVICE_UNAVAILABLE, "{method}");
        assert!(resp.headers().contains_key("retry-after"), "{method}");
        assert_eq!(json_of(resp).await["error"], "RepoMoving", "{method}");
    }
    assert_eq!(
        get_repo_state(&app, &space_uri, &did).await,
        before,
        "a held write changed the repo"
    );

    let sql = happyview::db::adapt_sql(
        "DELETE FROM happyview_space_write_holds WHERE space_id = ?",
        app.state.db_backend,
    );
    happyview::db::query(&sql)
        .bind(&space_id)
        .execute(&app.state.db)
        .await
        .unwrap();
    create_record(&app, &space_uri, &did, json!({ "n": 4 })).await;
}
