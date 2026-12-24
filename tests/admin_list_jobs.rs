//! `GET /admin/jobs`: filtering by type and text, either order, and the
//! record source's backfills merged in by time, paged across both, and the
//! listing callers already had.

mod common;

use common::app::TestApp;
use happyview::db::adapt_sql;
use serde_json::Value;
use serial_test::serial;

async fn seed_job(
    app: &TestApp,
    id: &str,
    job_type: &str,
    status: &str,
    error: Option<&str>,
    created_at: &str,
) {
    let sql = adapt_sql(
        "INSERT INTO happyview_jobs (id, job_type, status, input, progress, error, created_by, created_at) \
         VALUES (?, ?, ?, '{}', '{}', ?, 'did:plc:admin', ?)",
        app.state.db_backend,
    );
    happyview::db::query(&sql)
        .bind(id)
        .bind(job_type)
        .bind(status)
        .bind(error)
        .bind(created_at)
        .execute(&app.state.db)
        .await
        .expect("seed a job");
}

async fn seed_backfill(app: &TestApp, id: &str, status: &str, created_at: &str) {
    let sql = adapt_sql(
        "INSERT INTO happyview_backfill_jobs (id, collection, status, stage, created_at) \
         VALUES (?, 'com.example.post', ?, 'fetching_records', ?)",
        app.state.db_backend,
    );
    happyview::db::query(&sql)
        .bind(id)
        .bind(status)
        .bind(created_at)
        .execute(&app.state.db)
        .await
        .expect("seed a backfill");
}

/// Jobs at 01:00, 03:00 and 05:00 and backfills at 02:00 and 04:00.
async fn with_jobs() -> TestApp {
    let app = TestApp::new().await;
    seed_job(
        &app,
        "job-1",
        "happyview.delete-collection",
        "completed",
        None,
        "2026-12-01T01:00:00+00:00",
    )
    .await;
    seed_job(
        &app,
        "job-3",
        "com.example.sync",
        "failed",
        Some("Upstream TIMEOUT"),
        "2026-12-01T03:00:00+00:00",
    )
    .await;
    seed_job(
        &app,
        "job-5",
        "com.example.sync",
        "completed",
        None,
        "2026-12-01T05:00:00+00:00",
    )
    .await;
    seed_backfill(&app, "bf-2", "completed", "2026-12-01T02:00:00+00:00").await;
    seed_backfill(&app, "bf-4", "running", "2026-12-01T04:00:00+00:00").await;
    app
}

fn ids(page: &Value) -> Vec<&str> {
    page["jobs"]
        .as_array()
        .expect("jobs")
        .iter()
        .filter_map(|j| j["id"].as_str())
        .collect()
}

#[tokio::test]
#[serial]
async fn without_parameters_the_jobs_are_listed_as_before() {
    common::require_db!();
    let app = with_jobs().await;
    let page = app.get_json("/admin/jobs").await;
    assert_eq!(ids(&page), ["job-5", "job-3", "job-1"]);
    assert_eq!(page["cursor"], Value::Null);
}

#[tokio::test]
#[serial]
async fn jobs_narrow_by_type_and_text_in_either_order() {
    common::require_db!();
    let app = with_jobs().await;
    let syncs = app
        .get_json("/admin/jobs?type=com.example.sync&dir=asc")
        .await;
    assert_eq!(ids(&syncs), ["job-3", "job-5"]);

    // The error, ignoring case; and a `%` is taken literally.
    let timeouts = app.get_json("/admin/jobs?q=timeout").await;
    assert_eq!(ids(&timeouts), ["job-3"]);
    let percent = app.get_json("/admin/jobs?q=%25").await;
    assert!(ids(&percent).is_empty(), "{percent}");
}

#[tokio::test]
#[serial]
async fn text_also_matches_the_collection_a_job_names() {
    common::require_db!();
    let app = with_jobs().await;
    let sql = adapt_sql(
        "INSERT INTO happyview_jobs (id, job_type, status, input, progress, created_by, created_at) \
         VALUES ('job-6', 'happyview.reconcile-collection', 'completed', '{\"collection\":\"com.example.Feed\"}', '{}', 'did:plc:admin', '2026-12-01T06:00:00+00:00')",
        app.state.db_backend,
    );
    happyview::db::query(&sql)
        .execute(&app.state.db)
        .await
        .expect("seed a job with a collection");
    let page = app.get_json("/admin/jobs?q=example.feed").await;
    assert_eq!(ids(&page), ["job-6"]);
}

#[tokio::test]
#[serial]
async fn backfills_merge_in_by_time_and_page_across_both() {
    common::require_db!();
    let app = with_jobs().await;
    let all = app.get_json("/admin/jobs?include=backfills").await;
    assert_eq!(ids(&all), ["job-5", "bf-4", "job-3", "bf-2", "job-1"]);
    let backfill = &all["jobs"][1];
    assert_eq!(backfill["job_type"], "happyview.backfill");
    assert_eq!(backfill["input"]["collection"], "com.example.post");
    assert_eq!(backfill["backfill"]["stage"], "fetching_records");

    let mut seen = Vec::new();
    let mut cursor: Option<String> = None;
    loop {
        let path = match &cursor {
            Some(c) => format!(
                "/admin/jobs?include=backfills&dir=asc&limit=2&cursor={}",
                urlencoding::encode(c)
            ),
            None => "/admin/jobs?include=backfills&dir=asc&limit=2".to_string(),
        };
        let page = app.get_json(&path).await;
        seen.extend(ids(&page).into_iter().map(str::to_string));
        match page["cursor"].as_str() {
            Some(next) => cursor = Some(next.to_string()),
            None => break,
        }
        assert!(seen.len() <= 5, "pages repeat: {seen:?}");
    }
    assert_eq!(seen, ["job-1", "bf-2", "job-3", "bf-4", "job-5"]);

    let running = app
        .get_json("/admin/jobs?include=backfills&status=running")
        .await;
    assert_eq!(ids(&running), ["bf-4"]);
    let only_backfills = app
        .get_json("/admin/jobs?include=backfills&type=happyview.backfill")
        .await;
    assert_eq!(ids(&only_backfills), ["bf-4", "bf-2"]);
}

#[tokio::test]
#[serial]
async fn malformed_parameters_are_refused() {
    common::require_db!();
    let app = with_jobs().await;
    for query in ["include=everything", "sort=status", "dir=sideways"] {
        let (status, body) = app.get_json_status(&format!("/admin/jobs?{query}")).await;
        assert_eq!(status, 400, "{query}: {body}");
    }
}

#[tokio::test]
#[serial]
async fn backfills_in_the_job_list_need_the_backfill_permission() {
    common::require_db!();
    let app = with_jobs().await;
    let created = app
        .post_json(
            "/admin/api-keys",
            serde_json::json!({ "name": "jobs-only", "permissions": ["jobs:read"] }),
        )
        .await;
    let key = created["key"].as_str().expect("a key").to_string();
    use tower::ServiceExt;
    for (path, status) in [("/admin/jobs", 200), ("/admin/jobs?include=backfills", 403)] {
        let req = axum::http::Request::builder()
            .uri(path)
            .header("authorization", format!("Bearer {key}"))
            .body(axum::body::Body::empty())
            .unwrap();
        let resp = app.router.clone().oneshot(req).await.unwrap();
        assert_eq!(resp.status().as_u16(), status, "{path}");
    }
}

/// Every page of `query`, followed through its cursors, as one list of ids.
async fn walk(app: &TestApp, query: &str) -> Vec<String> {
    let mut seen = Vec::new();
    let mut cursor: Option<String> = None;
    loop {
        let path = match &cursor {
            Some(c) => format!("/admin/jobs?{query}&cursor={}", urlencoding::encode(c)),
            None => format!("/admin/jobs?{query}"),
        };
        let page = app.get_json(&path).await;
        seen.extend(ids(&page).into_iter().map(str::to_string));
        assert!(seen.len() <= 20, "pages repeat: {seen:?}");
        match page["cursor"].as_str() {
            Some(next) => cursor = Some(next.to_string()),
            None => return seen,
        }
    }
}

#[tokio::test]
#[serial]
async fn paging_holds_with_runs_of_backfills_ties_and_other_time_forms() {
    common::require_db!();
    let app = with_jobs().await;
    // Three backfills newer than every job, one stored in SQLite's own form,
    // and one at the same instant as a job.
    seed_backfill(&app, "bf-6", "completed", "2026-12-01 06:00:00").await;
    seed_backfill(&app, "bf-7", "completed", "2026-12-01T07:00:00+00:00").await;
    seed_backfill(&app, "bf-8", "completed", "2026-12-01T08:00:00+00:00").await;
    seed_backfill(&app, "bf-3", "completed", "2026-12-01T03:00:00+00:00").await;

    let newest_first = [
        "bf-8", "bf-7", "bf-6", "job-5", "bf-4", "job-3", "bf-3", "bf-2", "job-1",
    ];
    for limit in [1, 2, 3] {
        let walked = walk(&app, &format!("include=backfills&limit={limit}")).await;
        assert_eq!(walked, newest_first, "newest first, limit={limit}");
        let mut oldest_first: Vec<&str> = newest_first.to_vec();
        oldest_first.reverse();
        let walked = walk(&app, &format!("include=backfills&dir=asc&limit={limit}")).await;
        assert_eq!(walked, oldest_first, "oldest first, limit={limit}");
    }
}

#[tokio::test]
#[serial]
async fn an_older_timestamp_only_cursor_still_pages_with_backfills() {
    common::require_db!();
    let app = with_jobs().await;
    let page = app
        .get_json(&format!(
            "/admin/jobs?include=backfills&cursor={}",
            urlencoding::encode("2026-12-01T04:00:00+00:00")
        ))
        .await;
    assert_eq!(ids(&page), ["job-3", "bf-2", "job-1"]);
}

#[tokio::test]
#[serial]
async fn text_and_type_filters_apply_to_backfills() {
    common::require_db!();
    let app = with_jobs().await;
    let by_id = app.get_json("/admin/jobs?include=backfills&q=BF-4").await;
    assert_eq!(ids(&by_id), ["bf-4"]);

    let by_collection = app
        .get_json("/admin/jobs?include=backfills&q=example.post")
        .await;
    assert_eq!(ids(&by_collection), ["bf-4", "bf-2"]);

    let other_type = app
        .get_json("/admin/jobs?include=backfills&type=com.example.sync")
        .await;
    assert_eq!(ids(&other_type), ["job-5", "job-3"]);

    // `_` and `\` are taken literally, not as LIKE wildcards.
    for literal in ["_", "%5C"] {
        let page = app
            .get_json(&format!("/admin/jobs?include=backfills&q={literal}"))
            .await;
        assert!(ids(&page).is_empty(), "q={literal}: {page}");
    }
}

#[tokio::test]
#[serial]
async fn a_search_folds_case_the_same_for_jobs_and_backfills() {
    common::require_db!();
    let app = with_jobs().await;
    for (table, id) in [
        ("happyview_jobs", "job-3"),
        ("happyview_backfill_jobs", "bf-2"),
    ] {
        let sql = adapt_sql(
            &format!("UPDATE {table} SET error = ? WHERE id = ?"),
            app.state.db_backend,
        );
        happyview::db::query(&sql)
            .bind("Échec réseau")
            .bind(id)
            .execute(&app.state.db)
            .await
            .unwrap();
    }
    // Whether `é` finds `É` depends on the database, but a job and a backfill
    // with the same error are found, or missed, together.
    let page = app
        .get_json(&format!(
            "/admin/jobs?include=backfills&q={}",
            urlencoding::encode("échec")
        ))
        .await;
    let found = ids(&page);
    assert!(found == ["job-3", "bf-2"] || found.is_empty(), "{found:?}");
    let exact = app
        .get_json(&format!(
            "/admin/jobs?include=backfills&q={}",
            urlencoding::encode("Échec")
        ))
        .await;
    assert_eq!(ids(&exact), ["job-3", "bf-2"]);
}
