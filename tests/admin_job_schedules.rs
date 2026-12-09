//! `/admin/job-schedules`: saving, reading, listing and deleting recurring
//! job schedules (HAP-187).

mod common;

use axum::body::Body;
use axum::http::Request;
use common::app::TestApp;
use http_body_util::BodyExt;
use serde_json::{Value, json};
use serial_test::serial;
use tower::ServiceExt;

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

#[tokio::test]
#[serial]
async fn a_schedule_is_saved_read_listed_and_deleted() {
    let app = TestApp::new().await;

    let (status, saved) = put_json(
        &app,
        "/admin/job-schedules/caches.nightly",
        json!({
            "job_type": "caches.refresh",
            "cron": "0 3 * * *",
            "input": { "full": true },
            "max_retries": 3,
            "backoff_ms": 60000,
        }),
    )
    .await;
    assert_eq!(status, 200, "{saved}");
    assert_eq!(saved["id"], "caches.nightly");
    assert_eq!(saved["job_type"], "caches.refresh");
    assert_eq!(saved["enabled"], true);
    assert_eq!(saved["missed"], "run_once");
    assert!(saved["next_run_at"].as_i64().unwrap() > 0);

    let one = app.get_json("/admin/job-schedules/caches.nightly").await;
    assert_eq!(one["input"]["full"], true);

    // Saving again replaces it.
    let (status, replaced) = put_json(
        &app,
        "/admin/job-schedules/caches.nightly",
        json!({ "job_type": "caches.refresh", "interval_secs": 3600, "missed": "skip" }),
    )
    .await;
    assert_eq!(status, 200, "{replaced}");
    assert_eq!(replaced["cron"], Value::Null);
    assert_eq!(replaced["interval_secs"], 3600);
    assert_eq!(replaced["missed"], "skip");

    // Other tests may share this database, so only this test's schedule is
    // counted.
    let list = app.get_json("/admin/job-schedules").await;
    let ours = list["schedules"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|s| s["id"] == "caches.nightly")
        .count();
    assert_eq!(ours, 1, "{list}");

    let (status, _) = app.delete_json("/admin/job-schedules/caches.nightly").await;
    assert_eq!(status, 204);
    let (status, _) = app
        .get_json_status("/admin/job-schedules/caches.nightly")
        .await;
    assert_eq!(status, 404);
}

#[tokio::test]
#[serial]
async fn bad_schedules_are_refused() {
    let app = TestApp::new().await;
    let mut tried: Vec<&str> = Vec::new();
    for (id, body) in [
        ("ok", json!({ "job_type": "x.run" })),
        (
            "ok",
            json!({ "job_type": "x.run", "cron": "0 3 * * *", "interval_secs": 60 }),
        ),
        ("ok", json!({ "job_type": "x.run", "interval_secs": 5 })),
        ("ok", json!({ "job_type": "x.run", "cron": "every day" })),
        (
            "ok",
            json!({ "job_type": "happyview.reseal", "interval_secs": 60 }),
        ),
        (
            "ok",
            json!({ "job_type": "x.run", "interval_secs": 60, "input": [1] }),
        ),
        (
            "ok",
            json!({ "job_type": "x.run", "interval_secs": 60, "max_retries": 99 }),
        ),
        (
            "Bad Id",
            json!({ "job_type": "x.run", "interval_secs": 60 }),
        ),
    ] {
        tried.push(id);
        let (status, body) = put_json(
            &app,
            &format!("/admin/job-schedules/{}", id.replace(' ', "%20")),
            body.clone(),
        )
        .await;
        assert_eq!(status, 400, "{id} {body}");
    }
    // Other tests may share this database, so only the ids tried here are
    // checked.
    let list = app.get_json("/admin/job-schedules").await;
    let stored: Vec<&str> = list["schedules"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|s| s["id"].as_str())
        .collect();
    assert!(!stored.iter().any(|id| tried.contains(id)), "{list}");
}
