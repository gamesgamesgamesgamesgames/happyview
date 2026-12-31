//! Cached XRPC queries: serving, refreshing, the admin API and the script
//! imports.

mod common;

use std::time::Duration;

use axum::body::Body;
use axum::http::{Request, StatusCode};
use common::app::TestApp;
use common::echo_interpreter;
use common::workers::Workers;
use happyview::db::adapt_sql;
use http_body_util::BodyExt;
use serde_json::{Value, json};
use serial_test::serial;
use tower::ServiceExt;

const NSID: &str = "com.example.cache.getThings";

macro_rules! require_echo {
    () => {
        common::require_db!();
        if !echo_interpreter::is_built() {
            happyview::test_support::unavailable(echo_interpreter::BUILD);
            return;
        }
    };
}

struct Answer {
    status: StatusCode,
    cache: Option<String>,
    cache_control: Option<String>,
    last_modified: Option<String>,
    body: Value,
}

async fn query(app: &TestApp, query: &str) -> Answer {
    query_as(app, query, None).await
}

async fn query_as(app: &TestApp, query: &str, authorization: Option<&str>) -> Answer {
    let mut request = Request::builder()
        .uri(format!("/xrpc/{NSID}{query}"))
        .header("host", "127.0.0.1:0");
    if let Some(authorization) = authorization {
        request = request.header("authorization", authorization);
    }
    let response = app
        .router
        .clone()
        .oneshot(request.body(Body::empty()).unwrap())
        .await
        .unwrap();
    let header = |name: &str| {
        response
            .headers()
            .get(name)
            .map(|v| v.to_str().unwrap().to_string())
    };
    let (cache, cache_control, last_modified) = (
        header("happyview-cache"),
        header("cache-control"),
        header("last-modified"),
    );
    let status = response.status();
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    Answer {
        status,
        cache,
        cache_control,
        last_modified,
        body: serde_json::from_slice(&bytes).unwrap_or(Value::Null),
    }
}

async fn put_json(app: &TestApp, path: &str, body: Value) -> (u16, Value) {
    let cookie = app.admin_cookie();
    let req = Request::builder()
        .method("PUT")
        .uri(path)
        .header(cookie.0, cookie.1)
        .header("content-type", "application/json")
        .body(Body::from(serde_json::to_vec(&body).unwrap()))
        .unwrap();
    let resp = app.router.clone().oneshot(req).await.unwrap();
    let status = resp.status().as_u16();
    let bytes = resp.into_body().collect().await.unwrap().to_bytes();
    let body = serde_json::from_slice(&bytes)
        .unwrap_or_else(|_| Value::String(String::from_utf8_lossy(&bytes).into_owned()));
    (status, body)
}

/// A query lexicon for [`NSID`] and its script, which answers `answer`.
async fn seed_query(app: &TestApp, answer: Value) {
    seed_lexicon(
        app,
        NSID,
        json!({
            "type": "query",
            "parameters": { "type": "params", "properties": {
                "limit": { "type": "integer" }
            } },
            "output": { "encoding": "application/json" }
        }),
    )
    .await;
    set_script(app, &format!("returns:{answer}")).await;
}

async fn seed_lexicon(app: &TestApp, nsid: &str, main: Value) {
    let (status, body) = app
        .post_json_status(
            "/admin/lexicons",
            json!({ "lexicon_json": { "lexicon": 1, "id": nsid, "defs": { "main": main } } }),
        )
        .await;
    assert!(status < 300, "{status} {body}");
}

async fn job_result(app: &TestApp, id: &str) -> Value {
    let sql = adapt_sql(
        "SELECT result FROM happyview_jobs WHERE id = ?",
        app.state.db_backend,
    );
    let (result,): (Option<String>,) = happyview::db::query_as(&sql)
        .bind(id)
        .fetch_one(&app.state.db)
        .await
        .unwrap();
    serde_json::from_str(&result.expect("the job recorded a result")).unwrap()
}

async fn set_script(app: &TestApp, body: &str) {
    app.state
        .plugin_registry
        .register(echo_interpreter::plugin("lua"))
        .await;
    let (status, saved) = app
        .post_json_status(
            "/admin/scripts",
            json!({ "script_type": "lua", "id": format!("xrpc.query:{NSID}"), "body": body }),
        )
        .await;
    assert!(status < 300, "{status} {saved}");
}

async fn cache(app: &TestApp, spec: Value) {
    cache_at(app, NSID, spec).await;
}

async fn cache_at(app: &TestApp, nsid: &str, spec: Value) {
    let (status, body) = put_json(app, &format!("/admin/xrpc-caches/{nsid}"), spec).await;
    assert_eq!(status, 200, "{body}");
}

/// Move every stored answer of [`NSID`] `ms` into the past, and drop this
/// instance's copies, as if that much time had gone by.
async fn age(app: &TestApp, ms: i64) {
    let sql = adapt_sql(
        "UPDATE happyview_xrpc_cache SET generated_at = generated_at - ?, last_read_at = last_read_at - ? WHERE nsid = ?",
        app.state.db_backend,
    );
    happyview::db::query(&sql)
        .bind(ms)
        .bind(ms)
        .bind(NSID)
        .execute(&app.state.db)
        .await
        .unwrap();
    app.state
        .xrpc_caches
        .forget(&happyview::xrpc_cache::Nsid::parse(NSID).unwrap());
}

async fn refresh_jobs(app: &TestApp) -> Vec<(String, String)> {
    let sql = adapt_sql(
        "SELECT id, status FROM happyview_jobs WHERE job_type = ? ORDER BY created_at",
        app.state.db_backend,
    );
    happyview::db::query_as::<(String, String)>(&sql)
        .bind(happyview::xrpc_cache::refresh::JOB_TYPE)
        .fetch_all(&app.state.db)
        .await
        .unwrap()
}

/// Run queued jobs until none is pending or running.
async fn run_jobs(app: &TestApp) {
    let workers = Workers::one(&app.state);
    let sql = adapt_sql(
        "SELECT CAST(COUNT(*) AS BIGINT) FROM happyview_jobs WHERE status IN ('pending', 'running')",
        app.state.db_backend,
    );
    for _ in 0..300 {
        let active: i64 = happyview::db::query_scalar(&sql)
            .fetch_one(&app.state.db)
            .await
            .unwrap();
        if active == 0 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    workers.stop().await;
}

#[tokio::test]
#[serial]
async fn a_miss_is_stored_then_hit_then_served_stale_while_one_refresh_runs() {
    require_echo!();
    let app = TestApp::new().await;
    seed_query(&app, json!({ "v": 1 })).await;
    cache(&app, json!({ "ttl_secs": 60 })).await;

    let miss = query(&app, "?limit=1").await;
    assert_eq!(miss.status, StatusCode::OK);
    assert_eq!(miss.cache.as_deref(), Some("miss"));
    assert_eq!(miss.body, json!({ "v": 1 }));
    assert!(
        matches!(
            miss.cache_control.as_deref(),
            Some("public, max-age=60" | "public, max-age=59")
        ),
        "{:?}",
        miss.cache_control
    );
    assert!(miss.last_modified.unwrap().ends_with(" GMT"));

    set_script(&app, "returns:{\"v\":2}").await;
    let hit = query(&app, "?limit=1").await;
    assert_eq!(hit.cache.as_deref(), Some("hit"));
    assert_eq!(hit.body, json!({ "v": 1 }));
    let max_age: i64 = hit
        .cache_control
        .unwrap()
        .strip_prefix("public, max-age=")
        .unwrap()
        .parse()
        .unwrap();
    assert!((0..=60).contains(&max_age));

    age(&app, 61_000).await;
    let stale = query(&app, "?limit=1").await;
    assert_eq!(stale.cache.as_deref(), Some("stale"));
    assert_eq!(stale.body, json!({ "v": 1 }));
    assert_eq!(stale.cache_control.as_deref(), Some("public, max-age=0"));
    let again = query(&app, "?limit=1").await;
    assert_eq!(again.cache.as_deref(), Some("stale"));
    assert_eq!(refresh_jobs(&app).await.len(), 1, "one refresh per lease");

    run_jobs(&app).await;
    assert_eq!(refresh_jobs(&app).await[0].1, "completed");
    let refreshed = query(&app, "?limit=1").await;
    assert_eq!(refreshed.cache.as_deref(), Some("hit"));
    assert_eq!(refreshed.body, json!({ "v": 2 }));
}

#[tokio::test]
#[serial]
async fn another_instance_serving_the_same_stale_answer_starts_no_second_refresh() {
    require_echo!();
    let app = TestApp::new().await;
    seed_query(&app, json!({ "v": 1 })).await;
    cache(&app, json!({ "ttl_secs": 60 })).await;
    assert_eq!(query(&app, "").await.cache.as_deref(), Some("miss"));
    age(&app, 61_000).await;

    let mut other = app.state.clone();
    other.xrpc_caches = Default::default();
    let lexicon = other.lexicons.get(NSID).await.unwrap();
    let policy = other.xrpc_caches.policy(&other, NSID).await.unwrap();

    assert_eq!(query(&app, "").await.cache.as_deref(), Some("stale"));
    let response = happyview::xrpc_cache::serve(&other, &policy, &Default::default(), &lexicon)
        .await
        .unwrap();
    assert_eq!(response.headers()["happyview-cache"], "stale");
    assert_eq!(refresh_jobs(&app).await.len(), 1);
}

#[tokio::test]
#[serial]
async fn past_max_stale_an_answer_is_a_miss() {
    require_echo!();
    let app = TestApp::new().await;
    seed_query(&app, json!({ "v": 1 })).await;
    cache(&app, json!({ "ttl_secs": 60, "max_stale_secs": 30 })).await;
    assert_eq!(query(&app, "").await.cache.as_deref(), Some("miss"));

    set_script(&app, "returns:{\"v\":2}").await;
    age(&app, 91_000).await;
    let expired = query(&app, "").await;
    assert_eq!(expired.cache.as_deref(), Some("miss"));
    assert_eq!(expired.body, json!({ "v": 2 }));
    assert!(refresh_jobs(&app).await.is_empty());
}

#[tokio::test]
#[serial]
async fn a_failed_refresh_keeps_the_last_good_answer_and_is_logged() {
    require_echo!();
    let app = TestApp::new().await;
    seed_query(&app, json!({ "v": 1 })).await;
    cache(&app, json!({ "ttl_secs": 60 })).await;
    assert_eq!(query(&app, "").await.cache.as_deref(), Some("miss"));

    set_script(&app, "error:runtime").await;
    let queued = app
        .post_json(&format!("/admin/xrpc-caches/{NSID}/refresh"), json!({}))
        .await;
    assert!(queued["job_id"].is_string(), "{queued}");
    run_jobs(&app).await;
    let (job, status) = &refresh_jobs(&app).await[0];
    assert_eq!(status, "completed", "a failed refresh is not a failed job");
    assert_eq!(job_result(&app, job).await["ok"], false);

    age(&app, 61_000).await;
    let stale = query(&app, "").await;
    assert_eq!(stale.cache.as_deref(), Some("stale"));
    assert_eq!(stale.body, json!({ "v": 1 }));

    let detail = app.get_json(&format!("/admin/xrpc-caches/{NSID}")).await;
    assert!(detail["entries"][0]["last_error"].is_string(), "{detail}");
    let sql = adapt_sql(
        "SELECT CAST(COUNT(*) AS BIGINT) FROM happyview_event_logs WHERE event_type = 'xrpc_cache.refresh_failed' AND subject = ?",
        app.state.db_backend,
    );
    let logged: i64 = happyview::db::query_scalar(&sql)
        .bind(NSID)
        .fetch_one(&app.state.db)
        .await
        .unwrap();
    assert_eq!(logged, 1);
}

#[tokio::test]
#[serial]
async fn only_ok_object_answers_are_stored() {
    require_echo!();
    let app = TestApp::new().await;
    seed_query(&app, json!([1, 2])).await;
    cache(&app, json!({ "ttl_secs": 60 })).await;
    let array = query(&app, "").await;
    assert_eq!(array.status, StatusCode::OK);
    assert_eq!(array.cache.as_deref(), Some("miss"));
    assert_eq!(query(&app, "").await.cache.as_deref(), Some("miss"));

    set_script(&app, "error:runtime").await;
    let failed = query(&app, "").await;
    assert!(failed.status.is_server_error(), "{}", failed.status);
    assert_eq!(failed.cache.as_deref(), Some("miss"));

    set_script(
        &app,
        &format!("returns:{{\"big\":\"{}\"}}", "x".repeat(2048)),
    )
    .await;
    cache(&app, json!({ "ttl_secs": 60, "max_body_bytes": 1024 })).await;
    let big = query(&app, "").await;
    assert_eq!(big.status, StatusCode::OK);
    assert_eq!(query(&app, "").await.cache.as_deref(), Some("miss"));

    let detail = app.get_json(&format!("/admin/xrpc-caches/{NSID}")).await;
    assert_eq!(detail["entries"], json!([]), "{detail}");
}

#[tokio::test]
#[serial]
async fn the_least_recently_read_answer_is_evicted_past_max_keys() {
    require_echo!();
    let app = TestApp::new().await;
    seed_query(&app, json!({ "v": 1 })).await;
    cache(&app, json!({ "ttl_secs": 60, "max_keys": 2 })).await;

    assert_eq!(query(&app, "?limit=1").await.cache.as_deref(), Some("miss"));
    age(&app, 1_000).await;
    assert_eq!(query(&app, "?limit=2").await.cache.as_deref(), Some("miss"));
    assert_eq!(query(&app, "?limit=3").await.cache.as_deref(), Some("miss"));

    let detail = app.get_json(&format!("/admin/xrpc-caches/{NSID}")).await;
    let limits: Vec<i64> = detail["entries"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| e["params"]["limit"].as_i64().unwrap())
        .collect();
    assert_eq!(limits.len(), 2, "{detail}");
    assert!(!limits.contains(&1), "{detail}");
    assert_eq!(query(&app, "?limit=1").await.cache.as_deref(), Some("miss"));
}

#[tokio::test]
#[serial]
async fn undeclared_parameters_share_the_declared_ones_answer() {
    require_echo!();
    let app = TestApp::new().await;
    seed_query(&app, json!({ "v": 1 })).await;
    cache(&app, json!({ "ttl_secs": 60 })).await;
    assert_eq!(query(&app, "?limit=1").await.cache.as_deref(), Some("miss"));
    assert_eq!(
        query(&app, "?limit=1&bust=123").await.cache.as_deref(),
        Some("hit")
    );
}

#[tokio::test]
#[serial]
async fn a_cached_query_runs_without_its_caller() {
    require_echo!();
    let mut app = TestApp::new().await;
    let plc_store = common::plc::setup_mock_plc(&app.mock_server).await;
    let did = app.setup_did_web().await;
    app.create_service_entry("#cache", "CacheAppView", "all")
        .await;
    let caller = "did:plc:cachecaller";
    seed_query(&app, json!({})).await;
    set_script(&app, "value:object").await;

    let auth = app
        .service_auth_jwt(&plc_store, caller, &did, "#cache", NSID)
        .await;
    let uncached = query_as(&app, "", Some(&auth)).await;
    assert_eq!(uncached.status, StatusCode::OK);
    assert_eq!(uncached.body["caller_did"], caller, "{}", uncached.body);

    cache(&app, json!({ "ttl_secs": 60 })).await;
    app.state
        .xrpc_caches
        .forget(&happyview::xrpc_cache::Nsid::parse(NSID).unwrap());
    let auth = app
        .service_auth_jwt(&plc_store, caller, &did, "#cache", NSID)
        .await;
    let cached = query_as(&app, "", Some(&auth)).await;
    assert_eq!(cached.cache.as_deref(), Some("miss"));
    assert!(cached.body.get("caller_did").is_none(), "{}", cached.body);
}

#[tokio::test]
#[serial]
async fn a_warm_cache_is_refreshed_on_its_schedule() {
    require_echo!();
    let app = TestApp::new().await;
    seed_query(&app, json!({ "v": 1 })).await;
    cache(&app, json!({ "ttl_secs": 60, "warm": true })).await;

    let id = format!("xrpc-cache:{NSID}");
    let schedule = app.get_json(&format!("/admin/job-schedules/{id}")).await;
    assert_eq!(schedule["source"], "cache", "{schedule}");
    assert_eq!(schedule["interval_secs"], 60);
    let (status, _) = app.delete_json(&format!("/admin/job-schedules/{id}")).await;
    assert_eq!(status, 409);

    let due = schedule["next_run_at"].as_i64().unwrap();
    happyview::jobs::schedule::tick_at(&app.state, due)
        .await
        .unwrap();
    run_jobs(&app).await;
    assert_eq!(refresh_jobs(&app).await[0].1, "completed");
    assert_eq!(query(&app, "").await.cache.as_deref(), Some("hit"));

    assert_eq!(query(&app, "?limit=1").await.cache.as_deref(), Some("miss"));
    age(&app, 86_401_000).await;
    let next = app.get_json(&format!("/admin/job-schedules/{id}")).await["next_run_at"]
        .as_i64()
        .unwrap();
    happyview::jobs::schedule::tick_at(&app.state, next)
        .await
        .unwrap();
    run_jobs(&app).await;
    let (job, _) = refresh_jobs(&app).await.pop().unwrap();
    assert_eq!(job_result(&app, &job).await["evicted"], 2);
    let detail = app.get_json(&format!("/admin/xrpc-caches/{NSID}")).await;
    let kept: Vec<&Value> = detail["entries"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| &e["params"])
        .collect();
    assert_eq!(
        kept,
        vec![&json!({})],
        "the idle answers are gone: {detail}"
    );

    let (status, body) = put_json(
        &app,
        "/admin/job-schedules/mine",
        json!({ "job_type": happyview::xrpc_cache::refresh::JOB_TYPE, "interval_secs": 60 }),
    )
    .await;
    assert_eq!(status, 400, "the refresh job type stays reserved: {body}");

    cache(&app, json!({ "ttl_secs": 60 })).await;
    let (status, _) = app
        .get_json_status(&format!("/admin/job-schedules/{id}"))
        .await;
    assert_eq!(status, 404);
}

/// Fire `nsid`'s warm schedule once and run the refresh, returning its result.
async fn warm_run(app: &TestApp, nsid: &str) -> Value {
    let id = format!("xrpc-cache:{nsid}");
    let next = app.get_json(&format!("/admin/job-schedules/{id}")).await["next_run_at"]
        .as_i64()
        .unwrap();
    happyview::jobs::schedule::tick_at(&app.state, next)
        .await
        .unwrap();
    run_jobs(app).await;
    let (job, status) = refresh_jobs(app).await.pop().unwrap();
    assert_eq!(status, "completed");
    job_result(app, &job).await
}

#[tokio::test]
#[serial]
async fn a_warm_cache_whose_query_requires_parameters_refreshes_only_answers_it_holds() {
    require_echo!();
    let app = TestApp::new().await;
    let nsid = "com.example.cache.getPlayer";
    seed_lexicon(
        &app,
        nsid,
        json!({
            "type": "query",
            "parameters": { "type": "params", "required": ["did"], "properties": {
                "did": { "type": "string" }
            } },
            "output": { "encoding": "application/json" }
        }),
    )
    .await;
    app.state
        .plugin_registry
        .register(echo_interpreter::plugin("lua"))
        .await;
    let (status, saved) = app
        .post_json_status(
            "/admin/scripts",
            json!({ "script_type": "lua", "id": format!("xrpc.query:{nsid}"), "body": "returns:{\"v\":1}" }),
        )
        .await;
    assert!(status < 300, "{status} {saved}");
    cache_at(&app, nsid, json!({ "ttl_secs": 60, "warm": true })).await;

    let empty = warm_run(&app, nsid).await;
    assert_eq!(empty["ok"], true, "{empty}");
    assert_eq!(empty["refreshed"], 0, "{empty}");
    let detail = app.get_json(&format!("/admin/xrpc-caches/{nsid}")).await;
    assert_eq!(detail["entries"], json!([]), "{detail}");

    let request = Request::builder()
        .uri(format!("/xrpc/{nsid}?did=did:plc:abc"))
        .header("host", "127.0.0.1:0")
        .body(Body::empty())
        .unwrap();
    let response = app.router.clone().oneshot(request).await.unwrap();
    assert_eq!(response.headers()["happyview-cache"], "miss");
    let held = warm_run(&app, nsid).await;
    assert_eq!(held["refreshed"], 1, "{held}");
}

#[tokio::test]
#[serial]
async fn the_admin_api_saves_lists_invalidates_and_deletes() {
    require_echo!();
    let app = TestApp::new().await;
    seed_query(&app, json!({ "v": 1 })).await;

    let (status, body) = put_json(
        &app,
        &format!("/admin/xrpc-caches/{NSID}"),
        json!({ "ttl_secs": 0 }),
    )
    .await;
    assert_eq!(status, 400, "{body}");
    for bad in [
        json!({ "ttl_secs": 59 }),
        json!({ "ttl_secs": 60, "max_keys": 1001 }),
        json!({ "ttl_secs": 60, "max_body_bytes": 10 * 1024 * 1024 + 1 }),
        json!({ "ttl_secs": 60, "ttl": 60 }),
    ] {
        let (status, body) =
            put_json(&app, &format!("/admin/xrpc-caches/{NSID}"), bad.clone()).await;
        assert!((400..=422).contains(&status), "{bad}: {status} {body}");
    }
    let (status, _) = put_json(
        &app,
        "/admin/xrpc-caches/not%20an%20nsid",
        json!({ "ttl_secs": 60 }),
    )
    .await;
    assert_eq!(status, 400);
    let procedure = "com.example.cache.doThing";
    seed_lexicon(&app, procedure, json!({ "type": "procedure" })).await;
    let (status, body) = put_json(
        &app,
        &format!("/admin/xrpc-caches/{procedure}"),
        json!({ "ttl_secs": 60 }),
    )
    .await;
    assert_eq!(status, 400, "a procedure can't be cached: {body}");
    let (status, _) = put_json(
        &app,
        "/admin/xrpc-caches/com.example.cache.unknown",
        json!({ "ttl_secs": 60 }),
    )
    .await;
    assert_eq!(status, 400);

    cache(&app, json!({ "ttl_secs": 60 })).await;
    let defaults = app.get_json(&format!("/admin/xrpc-caches/{NSID}")).await;
    assert_eq!(defaults["max_keys"], 100, "{defaults}");
    assert_eq!(defaults["max_stale_secs"], 604800);
    assert_eq!(defaults["max_body_bytes"], 1048576);
    assert_eq!(defaults["idle_secs"], 86400);

    cache(&app, json!({ "ttl_secs": 120, "max_keys": 10 })).await;
    let listed = app.get_json("/admin/xrpc-caches").await;
    let ours = &listed["caches"][0];
    assert_eq!(ours["nsid"], NSID);
    assert_eq!(ours["ttl_secs"], 120);
    assert_eq!(ours["max_stale_secs"], 604800);
    assert_eq!(ours["max_keys"], 10);
    assert_eq!(ours["warm"], false);
    assert_eq!(ours["source"], "admin");
    assert_eq!(ours["entries"], 0);

    query(&app, "?limit=1").await;
    query(&app, "?limit=2").await;
    let removed = app
        .post_json(
            &format!("/admin/xrpc-caches/{NSID}/invalidate"),
            json!({ "params": { "limit": "1" } }),
        )
        .await;
    assert_eq!(removed["removed"], 1);
    assert_eq!(query(&app, "?limit=1").await.cache.as_deref(), Some("miss"));
    let detail = app.get_json(&format!("/admin/xrpc-caches/{NSID}")).await;
    let entry = &detail["entries"][0];
    assert_eq!(
        entry["expires_at"].as_i64().unwrap() - entry["generated_at"].as_i64().unwrap(),
        120_000,
        "{detail}"
    );
    let removed = app
        .post_json(&format!("/admin/xrpc-caches/{NSID}/invalidate"), json!({}))
        .await;
    assert_eq!(removed["removed"], 2);

    let (status, _) = app.delete_json(&format!("/admin/xrpc-caches/{NSID}")).await;
    assert_eq!(status, 204);
    let uncached = query(&app, "").await;
    assert_eq!(uncached.status, StatusCode::OK);
    assert_eq!(uncached.cache, None);
    let (status, _) = app.delete_json(&format!("/admin/xrpc-caches/{NSID}")).await;
    assert_eq!(status, 404);
}

#[tokio::test]
#[serial]
async fn a_cache_declared_in_happyview_toml_refuses_admin_edits() {
    common::require_db!();
    let app = TestApp::new().await;
    let declared = happyview::config::project::parse_project_config(
        &format!("[caches.\"{NSID}\"]\nttl_secs = 300\n"),
        std::path::Path::new("happyview.toml"),
    )
    .unwrap();
    let synced = happyview::xrpc_cache::policy::sync_project(
        &app.state.db,
        app.state.db_backend,
        &app.state.lexicons,
        &declared.caches,
    )
    .await
    .unwrap();
    assert_eq!(synced.created, vec![NSID.to_string()]);
    let again = happyview::xrpc_cache::policy::sync_project(
        &app.state.db,
        app.state.db_backend,
        &app.state.lexicons,
        &declared.caches,
    )
    .await
    .unwrap();
    assert_eq!(
        again,
        Default::default(),
        "an unchanged entry changes nothing"
    );

    let one = app.get_json(&format!("/admin/xrpc-caches/{NSID}")).await;
    assert_eq!(one["source"], "project");
    let (status, _) = put_json(
        &app,
        &format!("/admin/xrpc-caches/{NSID}"),
        json!({ "ttl_secs": 60 }),
    )
    .await;
    assert_eq!(status, 409);
    let (status, _) = app.delete_json(&format!("/admin/xrpc-caches/{NSID}")).await;
    assert_eq!(status, 409);

    let changed = happyview::config::project::parse_project_config(
        &format!("[caches.\"{NSID}\"]\nttl_secs = 600\n"),
        std::path::Path::new("happyview.toml"),
    )
    .unwrap();
    let synced = happyview::xrpc_cache::policy::sync_project(
        &app.state.db,
        app.state.db_backend,
        &app.state.lexicons,
        &changed.caches,
    )
    .await
    .unwrap();
    assert_eq!(synced.updated, vec![NSID.to_string()]);
    assert_eq!(
        app.get_json(&format!("/admin/xrpc-caches/{NSID}")).await["ttl_secs"],
        600
    );

    let admin_owned = "com.example.cache.getOther";
    seed_lexicon(&app, admin_owned, json!({ "type": "query" })).await;
    cache_at(&app, admin_owned, json!({ "ttl_secs": 60 })).await;
    let procedure = "com.example.cache.doThing";
    seed_lexicon(&app, procedure, json!({ "type": "procedure" })).await;
    let declared = happyview::config::project::parse_project_config(
        &format!(
            "[caches.\"{admin_owned}\"]\nttl_secs = 300\n[caches.\"{procedure}\"]\nttl_secs = 300\n"
        ),
        std::path::Path::new("happyview.toml"),
    )
    .unwrap();
    let synced = happyview::xrpc_cache::policy::sync_project(
        &app.state.db,
        app.state.db_backend,
        &app.state.lexicons,
        &declared.caches,
    )
    .await
    .unwrap();
    assert_eq!(synced.deleted, vec![NSID.to_string()]);
    assert_eq!(synced.taken, vec![admin_owned.to_string()]);
    assert_eq!(synced.refused.len(), 1, "{:?}", synced.refused);
    assert_eq!(synced.refused[0].0, procedure);
    let kept = app
        .get_json(&format!("/admin/xrpc-caches/{admin_owned}"))
        .await;
    assert_eq!(kept["source"], "admin");
    assert_eq!(kept["ttl_secs"], 60);
}

#[tokio::test]
#[serial]
async fn the_admin_api_needs_the_script_permissions() {
    require_echo!();
    let app = TestApp::new().await;
    seed_query(&app, json!({ "v": 1 })).await;
    cache(&app, json!({ "ttl_secs": 60 })).await;
    let key = |permissions: Value| {
        let app = &app;
        async move {
            let created = app
                .post_json(
                    "/admin/api-keys",
                    json!({ "name": "caches", "permissions": permissions }),
                )
                .await;
            created["key"].as_str().expect("a key").to_string()
        }
    };
    let none = key(json!(["lexicons:read"])).await;
    let read = key(json!(["scripts:read"])).await;
    let path = format!("/admin/xrpc-caches/{NSID}");
    for (key, method, uri, status) in [
        (&none, "GET", "/admin/xrpc-caches".to_string(), 403),
        (&none, "GET", path.clone(), 403),
        (&read, "GET", "/admin/xrpc-caches".to_string(), 200),
        (&read, "GET", path.clone(), 200),
        (&read, "PUT", path.clone(), 403),
        (&read, "DELETE", path.clone(), 403),
        (&read, "POST", format!("{path}/refresh"), 403),
        (&read, "POST", format!("{path}/invalidate"), 403),
    ] {
        let req = Request::builder()
            .method(method)
            .uri(&uri)
            .header("authorization", format!("Bearer {key}"))
            .header("content-type", "application/json")
            .body(Body::from(if method == "PUT" {
                json!({ "ttl_secs": 60 }).to_string()
            } else {
                "{}".to_string()
            }))
            .unwrap();
        let resp = app.router.clone().oneshot(req).await.unwrap();
        assert_eq!(resp.status().as_u16(), status, "{method} {uri}");
    }
}

/// A job script calling the cache imports, as `internal.cache` does.
async fn run_cache_import(app: &TestApp, directive: &str, input: Value) -> Value {
    let job_type = "cache.call";
    let trigger = format!("job.run:{job_type}");
    let (status, saved) = app
        .post_json_status(
            "/admin/scripts",
            json!({ "script_type": "lua", "id": trigger, "body": format!("host:{directive}") }),
        )
        .await;
    assert!(status < 300, "{status} {saved}");
    let id = uuid::Uuid::new_v4().to_string();
    let sql = adapt_sql(
        "INSERT INTO happyview_jobs (id, job_type, status, input, progress, created_by, created_at, inherit_auth) VALUES (?, ?, 'pending', ?, '{}', ?, ?, ?)",
        app.state.db_backend,
    );
    happyview::db::query(&sql)
        .bind(&id)
        .bind(job_type)
        .bind(input.to_string())
        .bind(&app.admin_did)
        .bind(happyview::db::now_rfc3339())
        .bind(false)
        .execute(&app.state.db)
        .await
        .unwrap();
    run_jobs(app).await;
    job_result(app, &id).await
}

#[tokio::test]
#[serial]
async fn scripts_refresh_and_invalidate_through_the_cache_imports() {
    require_echo!();
    let app = TestApp::new().await;
    seed_query(&app, json!({ "v": 1 })).await;
    cache(&app, json!({ "ttl_secs": 60 })).await;
    query(&app, "?limit=1").await;
    query(&app, "?limit=2").await;

    set_script(&app, "returns:{\"v\":2}").await;
    let refreshed = run_cache_import(
        &app,
        "cache_refresh",
        json!({ "nsid": NSID, "params": { "limit": 1 } }),
    )
    .await;
    assert!(refreshed["ok"]["job_id"].is_string(), "{refreshed}");
    run_jobs(&app).await;
    app.state
        .xrpc_caches
        .forget(&happyview::xrpc_cache::Nsid::parse(NSID).unwrap());
    assert_eq!(query(&app, "?limit=1").await.body, json!({ "v": 2 }));
    assert_eq!(query(&app, "?limit=2").await.body, json!({ "v": 1 }));

    let invalidated = run_cache_import(&app, "cache_invalidate", json!({ "nsid": NSID })).await;
    assert_eq!(invalidated["ok"]["removed"], 2, "{invalidated}");
    assert_eq!(query(&app, "?limit=2").await.cache.as_deref(), Some("miss"));

    let uncached = run_cache_import(
        &app,
        "cache_invalidate",
        json!({ "nsid": "com.example.notCached" }),
    )
    .await;
    assert_eq!(uncached["error"]["code"], "NOT_FOUND", "{uncached}");
    assert!(
        uncached["error"]["message"]
            .as_str()
            .unwrap()
            .contains("cache 'com.example.notCached' is not configured"),
        "{uncached}"
    );
    let bad = run_cache_import(
        &app,
        "cache_refresh",
        json!({ "nsid": NSID, "params": { "limit": "many" } }),
    )
    .await;
    assert_eq!(bad["error"]["code"], "BAD_INPUT", "{bad}");
}
