//! Every job's progress as one summary, for the job list to chart, and a
//! backfill's records counted as seen and as written apart.

mod common;

use common::app::TestApp;
use happyview::db::adapt_sql;
use happyview_provider::{Action, Origin, RecordEvent, RecordKey, SourceEvent};
use serde_json::{Value, json};
use serial_test::serial;

const POST: &str = "com.progress.post";

async fn with_lexicon() -> TestApp {
    let app = TestApp::new().await;
    let (status, body) = app
        .post_json_status(
            "/admin/lexicons",
            json!({ "lexicon_json": {
                "lexicon": 1, "id": POST,
                "defs": { "main": { "type": "record", "key": "tid",
                    "record": { "type": "object", "properties": { "text": { "type": "string" } } } } }
            }, "backfill": false }),
        )
        .await;
    assert_eq!(status, 201, "{body}");
    app
}

async fn seed_job(app: &TestApp, id: &str, job_type: &str, status: &str, progress: Value) {
    let sql = adapt_sql(
        "INSERT INTO happyview_jobs (id, job_type, status, input, progress, created_by, created_at) \
         VALUES (?, ?, ?, '{}', ?, 'did:plc:admin', ?)",
        app.state.db_backend,
    );
    happyview::db::query(&sql)
        .bind(id)
        .bind(job_type)
        .bind(status)
        .bind(progress.to_string())
        .bind("2026-12-01T01:00:00+00:00")
        .execute(&app.state.db)
        .await
        .expect("seed a job");
}

#[tokio::test]
#[serial]
async fn a_backfill_counts_records_seen_apart_from_records_written() {
    common::require_db!();
    let app = with_lexicon().await;
    let batch = |text: &str| {
        ["r1", "r2"]
            .iter()
            .map(|rkey| {
                SourceEvent::Record(RecordEvent {
                    key: RecordKey {
                        did: "did:plc:progress".to_string(),
                        collection: POST.to_string(),
                        rkey: rkey.to_string(),
                    },
                    action: Action::Create,
                    cid: None,
                    rev: None,
                    body: Some(json!({ "$type": POST, "text": text })),
                    time_us: None,
                    origin: Origin::Backfill {
                        job_id: "progress-job".to_string(),
                    },
                    stored: false,
                })
            })
            .collect::<Vec<_>>()
    };
    happyview::ingest::apply_batch(&app.state, batch("first")).await;
    // The same records again, as a backfill of a collection already held
    // sees them: handled, but nothing changed.
    happyview::ingest::apply_batch(&app.state, batch("first")).await;
    let stats = app
        .state
        .metrics
        .job_stats("progress-job")
        .expect("the job's stats");
    assert_eq!((stats.done, stats.written), (4, Some(2)));

    // A changed body is written.
    happyview::ingest::apply_batch(&app.state, batch("second")).await;
    let stats = app.state.metrics.job_stats("progress-job").unwrap();
    assert_eq!((stats.done, stats.written), (6, Some(4)));
}

#[tokio::test]
#[serial]
async fn job_rows_carry_a_summary_and_polling_gets_only_that() {
    common::require_db!();
    let app = TestApp::new().await;
    seed_job(
        &app,
        "del-1",
        "happyview.delete-collection",
        "running",
        json!({ "deleted": 400, "total": 1000 }),
    )
    .await;
    seed_job(
        &app,
        "script-1",
        "com.example.sync",
        "running",
        json!({ "anything": 1 }),
    )
    .await;

    let list = app.get_json("/admin/jobs").await;
    let rows = list["jobs"].as_array().unwrap();
    let deleting = rows.iter().find(|j| j["id"] == "del-1").unwrap();
    assert_eq!(
        deleting["progress"],
        json!({ "deleted": 400, "total": 1000 })
    );
    let summary = &deleting["progress_summary"];
    assert_eq!(
        (
            &summary["processed"],
            &summary["total"],
            &summary["unit"],
            &summary["stage"]
        ),
        (
            &json!(400),
            &json!(1000),
            &json!("records"),
            &json!("deleting")
        )
    );
    let script = rows.iter().find(|j| j["id"] == "script-1").unwrap();
    assert_eq!(script["progress_summary"], Value::Null);

    let detail = app.get_json("/admin/jobs/del-1").await;
    assert_eq!(detail["progress_summary"]["processed"], 400);

    let polled = app
        .get_json("/admin/jobs?status=running&fields=progress")
        .await;
    let row = polled["jobs"]
        .as_array()
        .unwrap()
        .iter()
        .find(|j| j["id"] == "del-1")
        .unwrap();
    let mut keys: Vec<&str> = row
        .as_object()
        .unwrap()
        .keys()
        .map(String::as_str)
        .collect();
    keys.sort();
    assert_eq!(keys, ["id", "job_type", "progress_summary", "status"]);

    let (status, body) = app.get_json_status("/admin/jobs?fields=everything").await;
    assert_eq!(status, 400, "{body}");
}

#[tokio::test]
#[serial]
async fn a_backfill_row_says_what_it_is_doing() {
    common::require_db!();
    let app = TestApp::new().await;
    let sql = adapt_sql(
        "INSERT INTO happyview_backfill_jobs (id, collection, status, stage, processed_repos, total_repos, total_records, created_at) \
         VALUES ('bf-scan', 'com.example.post', 'running', 'pending', 4100, 6400, 0, '2026-12-01T01:00:00+00:00')",
        app.state.db_backend,
    );
    happyview::db::query(&sql)
        .execute(&app.state.backfill_db)
        .await
        .unwrap();
    let list = app.get_json("/admin/jobs?include=backfills").await;
    let row = list["jobs"]
        .as_array()
        .unwrap()
        .iter()
        .find(|j| j["id"] == "bf-scan")
        .expect("the backfill");
    let summary = &row["progress_summary"];
    assert_eq!(summary["stage"], "scanning_repos");
    assert_eq!(
        (&summary["processed"], &summary["total"], &summary["unit"]),
        (&json!(4100), &json!(6400), &json!("repos"))
    );
    assert_eq!(summary["records_written"], 0);
    assert_eq!(summary["total_is_estimate"], false);
}

/// An executor that counts records against an estimated total says so, and
/// its pending stage stays its own rather than reading as a repo scan.
#[tokio::test]
#[serial]
async fn a_backfill_counting_records_against_an_estimate_says_so() {
    common::require_db!();
    let app = TestApp::new().await;
    let sql = adapt_sql(
        "INSERT INTO happyview_backfill_jobs (id, collection, status, stage, processed_repos, total_repos, total_records, source, progress_unit, total_is_estimate, created_at) \
         VALUES ('bf-pass', 'com.example.post', 'running', 'pending', 9100, 9000, 0, 'store-pass', 'records', 1, '2026-12-01T01:00:00+00:00')",
        app.state.db_backend,
    );
    happyview::db::query(&sql)
        .execute(&app.state.backfill_db)
        .await
        .unwrap();
    let list = app.get_json("/admin/jobs?include=backfills").await;
    let row = list["jobs"]
        .as_array()
        .unwrap()
        .iter()
        .find(|j| j["id"] == "bf-pass")
        .expect("the backfill");
    let summary = &row["progress_summary"];
    assert_eq!(
        (
            &summary["processed"],
            &summary["total"],
            &summary["unit"],
            &summary["total_is_estimate"],
            &summary["stage"],
        ),
        (
            &json!(9100),
            &json!(9000),
            &json!("records"),
            &json!(true),
            &json!("pending")
        )
    );
    assert_eq!(row["progress"]["total_is_estimate"], true);
}

fn post(rkey: &str, text: &str, job: &str) -> SourceEvent {
    SourceEvent::Record(RecordEvent {
        key: RecordKey {
            did: "did:plc:progress".to_string(),
            collection: POST.to_string(),
            rkey: rkey.to_string(),
        },
        action: Action::Create,
        cid: None,
        rev: None,
        body: Some(json!({ "$type": POST, "text": text })),
        time_us: None,
        origin: Origin::Backfill {
            job_id: job.to_string(),
        },
        stored: false,
    })
}

#[tokio::test]
#[serial]
async fn a_record_written_twice_in_one_batch_counts_once_and_single_writes_count_too() {
    common::require_db!();
    let app = with_lexicon().await;
    // The same key twice in one run: stored once, as its last copy.
    happyview::ingest::apply_batch(
        &app.state,
        vec![post("dup", "a", "dup-job"), post("dup", "b", "dup-job")],
    )
    .await;
    let stats = app.state.metrics.job_stats("dup-job").unwrap();
    assert_eq!((stats.done, stats.written), (2, Some(1)));

    // One record at a time takes the single-write path.
    for _ in 0..2 {
        let outcome = happyview::ingest::apply(&app.state, post("one", "a", "single-job")).await;
        assert_eq!(outcome, happyview_provider::IngestOutcome::Matched);
    }
    let stats = app.state.metrics.job_stats("single-job").unwrap();
    assert_eq!((stats.done, stats.written), (2, Some(1)));
}
