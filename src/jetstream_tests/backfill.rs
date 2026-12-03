//! The backfill job system's database-backed tests. They need a host,
//! which the Jetstream source crate cannot build, so they stay here and
//! drive it through `AppHost`.

use std::collections::HashSet;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU32, Ordering};
use std::time::Duration;

use tokio::sync::mpsc;
use uuid::Uuid;

use axum::Json;
use axum::extract::{Path, State};
use axum::http::StatusCode;

use happyview_provider::{AdminCaller, AdminUser};
use happyview_source_jetstream::admin::*;
use happyview_source_jetstream::backfill::errors::*;
use happyview_source_jetstream::backfill::retry::*;
use happyview_source_jetstream::backfill::types::*;
use happyview_source_jetstream::backfill::*;

use crate::AppState;
use crate::db::{adapt_sql, now_rfc3339};
use crate::profile;
use crate::record_store::PreparedRecord;

use super::jobs;

/// Write one `listRecords` page through `record_store` on the backfill pool:
/// one transaction, tombstoned rows skipped, a repeated URI written once with
/// its last copy, refs for exactly the rows inserted or changed. Returns the
/// URIs written.
async fn write_records_page(
    state: &AppState,
    batch: &[PreparedRecord],
) -> Result<Vec<String>, sqlx::Error> {
    Ok(state
        .records
        .write_network(&state.backfill_db, batch)
        .await?
        .into_iter()
        .map(|changed| changed.uri)
        .collect())
}

use crate::test_support::{memory_pool, test_state_with_pool};
use wiremock::matchers::{method, path, path_regex, query_param, query_param_is_missing};
use wiremock::{Mock, MockServer, ResponseTemplate};

use crate::lexicon::ParsedLexicon;

/// With automatic backfill off, nothing is queued: no job row, no task.
#[tokio::test]
async fn automatic_backfill_is_refused_when_off() {
    let mut state = crate::test_support::test_state_with_pool(
        crate::test_support::migrated_memory_pool().await,
    );
    state.config.auto_backfill = false;
    let started = state
        .start_automatic_backfill("com.example.thing".into(), "did:plc:dev")
        .await
        .unwrap();
    assert!(started.is_none());
    let (count,): (i64,) = crate::db::query_as("SELECT COUNT(*) FROM happyview_backfill_jobs")
        .fetch_one(&state.db)
        .await
        .unwrap();
    assert_eq!(count, 0);
}

const POST: &str = "app.test.post";
const LIKE: &str = "app.test.like";

// -----------------------------------------------------------------------
// Account-targeted jobs
// -----------------------------------------------------------------------

async fn migrated_state() -> AppState {
    test_state_with_pool(crate::test_support::migrated_memory_pool().await)
}

#[tokio::test]
async fn a_gap_replay_job_row_is_created_with_its_floor() {
    // A restart's resume must never see the job without its floor, or
    // it would replay the whole archive from seq 0.
    let mut states = vec![migrated_state().await];
    if let Some(state) = crate::test_support::test_state_from_env().await {
        states.push(state);
    }
    for state in states {
        let job_id = create_gap_replay_job(&jobs(&state), 20)
            .await
            .expect("gap job");
        let row: (Option<i64>, String, String, Option<String>) = crate::db::query_as(&adapt_sql(
            "SELECT replay_after_seq, source, scope, collection FROM happyview_backfill_jobs WHERE id = ?",
            state.db_backend,
        ))
        .bind(&job_id)
        .fetch_one(&state.db)
        .await
        .expect("the job row");
        assert_eq!(
            row,
            (Some(20), "replay".to_string(), "network".to_string(), None)
        );
    }
}

#[tokio::test]
async fn replay_columns_and_tables_exist_on_both_backends() {
    let mut states = vec![migrated_state().await];
    if let Some(state) = crate::test_support::test_state_from_env().await {
        states.push(state);
    }
    for state in states {
        seed_job(
            &state,
            "replay-schema",
            None,
            "network",
            "pending",
            2,
            false,
        )
        .await;
        let (source, bytes, failed): (String, i64, i32) = crate::db::query_as(&adapt_sql(
            "SELECT source, replay_bytes, replay_blocks_failed FROM happyview_backfill_jobs WHERE id = ?",
            state.db_backend,
        ))
        .bind("replay-schema")
        .fetch_one(&state.db)
        .await
        .expect("replay columns");
        assert_eq!((source.as_str(), bytes, failed), ("crawl", 0, 0));

        crate::db::query(&adapt_sql(
            "INSERT INTO happyview_backfill_replay_sweeps \
             (job_id, sweep, kind, collections, dids, after_seq, cursor_seq) \
             VALUES (?, 0, 'commits', '[]', NULL, ?, ?)",
            state.db_backend,
        ))
        .bind("replay-schema")
        .bind(40_000_000_000_i64)
        .bind(40_000_000_000_i64)
        .execute(&state.db)
        .await
        .expect("a seq past 2^31 fits");
        crate::db::query(&adapt_sql(
            "INSERT INTO happyview_backfill_replay_retries (job_id, segment, block_index) VALUES (?, 'seg_0000000001.jss', -1)",
            state.db_backend,
        ))
        .bind("replay-schema")
        .execute(&state.db)
        .await
        .expect("retries table");
        crate::db::query(&adapt_sql(
            "DELETE FROM happyview_backfill_jobs WHERE id = ?",
            state.db_backend,
        ))
        .bind("replay-schema")
        .execute(&state.db)
        .await
        .expect("delete job");
        let left: i64 = crate::db::query_scalar(&adapt_sql(
            "SELECT COUNT(*) FROM happyview_backfill_replay_sweeps WHERE job_id = ?",
            state.db_backend,
        ))
        .bind("replay-schema")
        .fetch_one(&state.db)
        .await
        .expect("count");
        assert_eq!(left, 0, "sweeps cascade with their job");
    }
}

async fn seed_legacy_repo(
    state: &AppState,
    job_id: &str,
    did: &str,
    pds: Option<&str>,
    status: &str,
) {
    let sql = adapt_sql(
        "INSERT INTO happyview_backfill_repos (job_id, did, pds_endpoint, status) VALUES (?, ?, ?, ?)",
        state.db_backend,
    );
    crate::db::query(&sql)
        .bind(job_id)
        .bind(did)
        .bind(pds)
        .bind(status)
        .execute(&state.db)
        .await
        .expect("seed legacy repo");
}

// -----------------------------------------------------------------------
// Bounded queue
// -----------------------------------------------------------------------

#[test]
fn the_discovery_window_defaults_and_rejects_nonsense() {
    assert_eq!(parse_discovery_window(None), DEFAULT_DISCOVERY_WINDOW);
    assert_eq!(parse_discovery_window(Some("0")), DEFAULT_DISCOVERY_WINDOW);
    assert_eq!(parse_discovery_window(Some("-5")), DEFAULT_DISCOVERY_WINDOW);
    assert_eq!(
        parse_discovery_window(Some("banana")),
        DEFAULT_DISCOVERY_WINDOW
    );
    assert_eq!(parse_discovery_window(Some("2000")), 2000);
}

#[test]
fn the_window_refuses_a_reservation_that_would_overflow_and_settles() {
    let window = QueueWindow::new(5, 2);
    assert!(window.try_reserve(3));
    assert!(!window.try_reserve(1), "full");
    window.settle(3, 1);
    assert_eq!(window.queued.load(Ordering::Acquire), 3);
    window.release(3);
    assert!(window.try_reserve(5));
}

#[allow(clippy::too_many_arguments)]
async fn seed_job(
    state: &AppState,
    id: &str,
    collection: Option<&str>,
    scope: &str,
    stage: &str,
    queue_version: i32,
    discovery_complete: bool,
) {
    let sql = adapt_sql(
        "INSERT INTO happyview_backfill_jobs \
         (id, collection, scope, status, stage, total_repos, queue_version, discovery_complete, created_at) \
         VALUES (?, ?, ?, 'running', ?, 0, ?, ?, '2026-01-01T00:00:00+00:00')",
        state.db_backend,
    );
    crate::db::query(&sql)
        .bind(id)
        .bind(collection)
        .bind(scope)
        .bind(stage)
        .bind(queue_version)
        .bind(i32::from(discovery_complete))
        .execute(&state.db)
        .await
        .expect("seed job");
}

async fn seed_unit(state: &AppState, job_id: &str, collection: &str, did: &str, pds: Option<&str>) {
    let sql = adapt_sql(
        "INSERT INTO happyview_backfill_queue (job_id, collection, did, pds_endpoint) VALUES (?, ?, ?, ?)",
        state.db_backend,
    );
    crate::db::query(&sql)
        .bind(job_id)
        .bind(collection)
        .bind(did)
        .bind(pds)
        .execute(&state.db)
        .await
        .expect("seed unit");
}

async fn count_for_job(state: &AppState, table: &str, job_id: &str) -> i64 {
    let sql = adapt_sql(
        &format!("SELECT COUNT(*) FROM {table} WHERE job_id = ?"),
        state.db_backend,
    );
    crate::db::query_as::<(i64,)>(&sql)
        .bind(job_id)
        .fetch_one(&state.db)
        .await
        .expect("count rows")
        .0
}

/// A job row's progress, with unset counters read as zero.
#[derive(Debug)]
struct JobRow {
    status: String,
    total_repos: i32,
    resolved_repos: i32,
    processed_repos: i32,
    total_records: i32,
    queue_version: i32,
    discovery_complete: i32,
}

async fn job_row(state: &AppState, job_id: &str) -> JobRow {
    let sql = adapt_sql(
        "SELECT status, total_repos, resolved_repos, processed_repos, total_records, queue_version, discovery_complete \
         FROM happyview_backfill_jobs WHERE id = ?",
        state.db_backend,
    );
    #[allow(clippy::type_complexity)]
    let (status, total, resolved, processed, records, queue_version, discovery_complete): (
        String,
        Option<i32>,
        Option<i32>,
        Option<i32>,
        Option<i32>,
        i32,
        i32,
    ) = crate::db::query_as(&sql)
        .bind(job_id)
        .fetch_one(&state.db)
        .await
        .expect("job row");
    JobRow {
        status,
        total_repos: total.unwrap_or(0),
        resolved_repos: resolved.unwrap_or(0),
        processed_repos: processed.unwrap_or(0),
        total_records: records.unwrap_or(0),
        queue_version,
        discovery_complete,
    }
}

fn record_lexicon(nsid: &str) -> (serde_json::Value, ParsedLexicon) {
    let lexicon = serde_json::json!({
        "lexicon": 1,
        "id": nsid,
        "defs": {"main": {"type": "record", "key": "tid"}},
    });
    let parsed = ParsedLexicon::parse(lexicon.clone(), 1, None).expect("parse lexicon");
    (lexicon, parsed)
}

/// A migrated state whose relay, PLC and PDS are all `mock`, with
/// `collections` registered as record lexicons through the catalog.
async fn pipeline_state(mock: &MockServer, collections: &[&str]) -> AppState {
    let mut state = migrated_state().await;
    state.config.relay_url = mock.uri();
    state.config.plc_url = mock.uri();
    for nsid in collections {
        state
            .lexicons
            .put_manual(
                &state.db,
                state.db_backend,
                crate::catalog::LexiconWrite {
                    lexicon_json: record_lexicon(nsid).0,
                    backfill: true,
                    token_cost: None,
                    rate_limited: true,
                    authority_did: None,
                    indexed: true,
                },
            )
            .await
            .expect("seed lexicon");
    }
    track_collections(&state).await;
    state
}

/// Tell the job system the catalog's record collections, as the admin
/// routes and project installs do: it backfills only what the host tracks.
async fn track_collections(state: &AppState) {
    state
        .collections_tx
        .send_replace(state.lexicons.get_record_collections().await);
}

fn did_doc(did: &str, pds: &str) -> serde_json::Value {
    serde_json::json!({
        "id": did,
        "service": [{"id": "#atproto_pds", "type": "AtprotoPersonalDataServer", "serviceEndpoint": pds}],
    })
}

async fn mount_relay_page(
    mock: &MockServer,
    collection: &str,
    cursor: Option<&str>,
    dids: &[&str],
    next: Option<&str>,
) {
    let builder = Mock::given(method("GET"))
        .and(path("/xrpc/com.atproto.sync.listReposByCollection"))
        .and(query_param("collection", collection));
    let builder = match cursor {
        Some(c) => builder.and(query_param("cursor", c)),
        None => builder.and(query_param_is_missing("cursor")),
    };
    let repos: Vec<serde_json::Value> =
        dids.iter().map(|d| serde_json::json!({"did": d})).collect();
    builder
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_json(serde_json::json!({"repos": repos, "cursor": next})),
        )
        .mount(mock)
        .await;
}

/// Every DID resolves to a document naming `mock` as its PDS.
async fn mount_plc(mock: &MockServer) {
    let pds = mock.uri();
    Mock::given(method("GET"))
        .and(path_regex(r"^/did:plc:[a-z0-9]+$"))
        .respond_with(move |req: &wiremock::Request| {
            let did = req.url.path().trim_start_matches('/').to_string();
            ResponseTemplate::new(200).set_body_json(did_doc(&did, &pds))
        })
        .mount(mock)
        .await;
}

/// `count` records for `(did, collection)`, each with a CID that verifies,
/// fetched exactly once.
async fn mount_records(mock: &MockServer, did: &str, collection: &str, count: usize) {
    let records: Vec<serde_json::Value> = (0..count)
        .map(|i| {
            let value = serde_json::json!({"$type": collection, "text": format!("{did} {i}")});
            let cid = crate::cid_verify::compute_record_cid(&value)
                .expect("cid")
                .to_string();
            serde_json::json!({"uri": format!("at://{did}/{collection}/r{i}"), "cid": cid, "value": value})
        })
        .collect();
    Mock::given(method("GET"))
        .and(path("/xrpc/com.atproto.repo.listRecords"))
        .and(query_param("repo", did))
        .and(query_param("collection", collection))
        .respond_with(
            ResponseTemplate::new(200).set_body_json(serde_json::json!({"records": records})),
        )
        .expect(1)
        .mount(mock)
        .await;
}

/// Fails the test, when the mock server drops, if any `listRecords` call
/// reached no other mock.
async fn forbid_other_record_fetches(mock: &MockServer) {
    Mock::given(method("GET"))
        .and(path("/xrpc/com.atproto.repo.listRecords"))
        .respond_with(ResponseTemplate::new(500))
        .with_priority(10)
        .expect(0)
        .mount(mock)
        .await;
}

async fn run_to_end(state: &AppState, job_id: &str, window: i64) {
    tokio::time::timeout(
        Duration::from_secs(60),
        run_backfill_job_with(jobs(state), job_id.to_string(), window),
    )
    .await
    .expect("the backfill job should finish rather than hang");
}

fn bounded_queue(job_id: &str) -> JobQueue {
    JobQueue {
        job_id: Arc::new(job_id.to_string()),
        version: QueueVersion::Bounded,
        window: Arc::new(QueueWindow::new(DEFAULT_DISCOVERY_WINDOW, 0)),
        discovery_done: Arc::new(AtomicBool::new(true)),
        completion_failures: Arc::new(AtomicU32::new(0)),
    }
}

#[tokio::test]
async fn the_resolver_reads_a_legacy_job_a_page_at_a_time() {
    let state = migrated_state().await;
    seed_job(
        &state,
        "page-job",
        None,
        "network",
        "resolving_and_fetching",
        1,
        true,
    )
    .await;
    let mut expected = Vec::new();
    for i in 0..2500 {
        let did = format!("did:plc:p{i:05}");
        let resolved = i % 10 == 0;
        seed_legacy_repo(
            &state,
            "page-job",
            &did,
            resolved.then_some("https://pds.test"),
            "pending",
        )
        .await;
        if !resolved {
            expected.push(WorkUnit::all_collections(did));
        }
    }
    assert_eq!(
        read_all_unresolved(&state, &JobQueue::legacy("page-job")).await,
        expected
    );
}

#[tokio::test]
async fn the_resolver_reads_a_bounded_queue_in_collection_then_did_order() {
    let state = migrated_state().await;
    seed_job(
        &state,
        "page-bounded",
        None,
        "network",
        "resolving_and_fetching",
        2,
        true,
    )
    .await;
    let mut expected = Vec::new();
    // LIKE sorts before POST; 1200 units cross the 1000-unit page inside
    // the second collection.
    for collection in [LIKE, POST] {
        for i in 0..600 {
            let did = format!("did:plc:b{i:04}");
            let resolved = i % 7 == 0;
            seed_unit(
                &state,
                "page-bounded",
                collection,
                &did,
                resolved.then_some("https://pds.test"),
            )
            .await;
            if !resolved {
                expected.push(WorkUnit::new(did, collection.to_string()));
            }
        }
    }
    assert_eq!(
        read_all_unresolved(&state, &bounded_queue("page-bounded")).await,
        expected
    );
}

async fn read_all_unresolved(state: &AppState, queue: &JobQueue) -> Vec<WorkUnit> {
    let mut seen = Vec::new();
    let mut after: Option<WorkUnit> = None;
    loop {
        let page = unresolved_page(&jobs(state), queue, after.as_ref())
            .await
            .expect("page");
        assert!(page.len() as i64 <= RESOLVE_PAGE_SIZE);
        let Some(last) = page.last().cloned() else {
            return seen;
        };
        after = Some(last);
        seen.extend(page);
    }
}

#[tokio::test]
async fn the_backlog_of_resolved_units_is_read_a_page_at_a_time() {
    let state = migrated_state().await;
    seed_job(
        &state,
        "backlog",
        None,
        "network",
        "resolving_and_fetching",
        2,
        true,
    )
    .await;
    let mut expected = Vec::new();
    for i in 0..1500 {
        let did = format!("did:plc:r{i:04}");
        let resolved = i % 3 != 0;
        seed_unit(
            &state,
            "backlog",
            POST,
            &did,
            resolved.then_some("https://pds.test"),
        )
        .await;
        if resolved {
            expected.push((
                WorkUnit::new(did, POST.to_string()),
                "https://pds.test".to_string(),
            ));
        }
    }
    let queue = bounded_queue("backlog");
    let mut seen = Vec::new();
    let mut after: Option<WorkUnit> = None;
    loop {
        let page = resolved_page(&jobs(&state), &queue, after.as_ref())
            .await
            .expect("page");
        assert!(page.len() as i64 <= RESOLVE_PAGE_SIZE);
        let Some((last, _)) = page.last().cloned() else {
            break;
        };
        after = Some(last);
        seen.extend(page);
    }
    assert_eq!(seen, expected);
}

#[tokio::test]
async fn a_network_job_fetches_each_repo_only_for_the_collection_it_was_found_under() {
    let mock = MockServer::start().await;
    let state = pipeline_state(&mock, &[POST, LIKE]).await;
    mount_relay_page(&mock, POST, None, &["did:plc:a", "did:plc:b"], None).await;
    mount_relay_page(&mock, LIKE, None, &["did:plc:a"], None).await;
    mount_plc(&mock).await;
    mount_records(&mock, "did:plc:a", POST, 1).await;
    mount_records(&mock, "did:plc:b", POST, 2).await;
    mount_records(&mock, "did:plc:a", LIKE, 1).await;
    // `did:plc:b` was never listed under LIKE, so it is never fetched for it.
    forbid_other_record_fetches(&mock).await;

    let job_id = create_backfill_job(&jobs(&state), None, &[])
        .await
        .expect("create job");
    run_to_end(&state, &job_id, DEFAULT_DISCOVERY_WINDOW).await;

    let job = job_row(&state, &job_id).await;
    assert_eq!(job.status, "completed");
    assert_eq!(
        (
            job.total_repos,
            job.resolved_repos,
            job.processed_repos,
            job.total_records
        ),
        (3, 3, 3, 4)
    );
    assert_eq!((job.queue_version, job.discovery_complete), (2, 1));
    assert_eq!(
        count_for_job(&state, "happyview_backfill_queue", &job_id).await,
        0,
        "completed units are deleted"
    );
    assert_eq!(
        count_for_job(&state, "happyview_backfill_completions", &job_id).await,
        3
    );
    let (repos, completed, stats_records): (i64, i64, i64) = crate::db::query_as(
        "SELECT repos, completed_repos, records FROM happyview_backfill_pds_stats WHERE job_id = ? AND pds_endpoint = ?",
    )
    .bind(&job_id)
    .bind(mock.uri())
    .fetch_one(&state.db)
    .await
    .expect("pds stats");
    assert_eq!((repos, completed, stats_records), (3, 3, 4));
    let lookups = mock
        .received_requests()
        .await
        .expect("requests are recorded")
        .iter()
        .filter(|r| r.url.path() == "/did:plc:a")
        .count();
    assert_eq!(
        lookups, 1,
        "a DID queued under two collections is resolved once"
    );
}

/// The all-collections job takes its targets from the catalog, so a record
/// lexicon only a project file defines is backfilled like any other.
#[tokio::test]
async fn an_all_collections_job_includes_a_project_only_record_lexicon() {
    let mock = MockServer::start().await;
    let state = pipeline_state(&mock, &[]).await;
    let mut snap = crate::project::ProjectSnapshot::empty();
    snap.lexicons.insert(
        POST.to_string(),
        crate::project::ProjectLexicon {
            parsed: record_lexicon(POST).1,
            path: "src/lexicons/post.json".into(),
            backfill: false,
            indexed: true,
        },
    );
    state.project.store(Arc::new(snap));
    track_collections(&state).await;
    mount_relay_page(&mock, POST, None, &["did:plc:a"], None).await;
    mount_plc(&mock).await;
    mount_records(&mock, "did:plc:a", POST, 1).await;
    forbid_other_record_fetches(&mock).await;

    let job_id = create_backfill_job(&jobs(&state), None, &[])
        .await
        .expect("create job");
    run_to_end(&state, &job_id, DEFAULT_DISCOVERY_WINDOW).await;

    let job = job_row(&state, &job_id).await;
    assert_eq!((job.status.as_str(), job.total_records), ("completed", 1));
}

#[tokio::test]
async fn discovery_waits_for_the_window_before_the_next_relay_page() {
    let mock = MockServer::start().await;
    let state = pipeline_state(&mock, &[POST]).await;
    mount_relay_page(&mock, POST, None, &["did:plc:a", "did:plc:b"], Some("c1")).await;
    mount_relay_page(
        &mock,
        POST,
        Some("c1"),
        &["did:plc:c", "did:plc:d"],
        Some("c2"),
    )
    .await;
    mount_relay_page(&mock, POST, Some("c2"), &["did:plc:e"], None).await;
    mount_plc(&mock).await;
    for did in [
        "did:plc:a",
        "did:plc:b",
        "did:plc:c",
        "did:plc:d",
        "did:plc:e",
    ] {
        mount_records(&mock, did, POST, 1).await;
    }
    forbid_other_record_fetches(&mock).await;

    let job_id = create_backfill_job(&jobs(&state), Some(POST), &[])
        .await
        .expect("create job");
    run_to_end(&state, &job_id, 2).await;

    let requests = mock
        .received_requests()
        .await
        .expect("requests are recorded");
    let is_relay =
        |r: &&wiremock::Request| r.url.path() == "/xrpc/com.atproto.sync.listReposByCollection";
    assert!(
        requests
            .iter()
            .filter(is_relay)
            .all(|r| r.url.query_pairs().any(|(k, v)| k == "limit" && v == "2")),
        "a relay page must fit in the window"
    );
    let first_fetch = requests
        .iter()
        .position(|r| r.url.path() == "/xrpc/com.atproto.repo.listRecords")
        .expect("records were fetched");
    let second_page = requests
        .iter()
        .position(|r| r.url.query_pairs().any(|(k, v)| k == "cursor" && v == "c1"))
        .expect("the second relay page was requested");
    assert!(
        second_page > first_fetch,
        "the second relay page must wait until a unit from the first completes"
    );
    let job = job_row(&state, &job_id).await;
    assert_eq!(
        (job.status.as_str(), job.total_repos, job.processed_repos),
        ("completed", 5, 5)
    );
    assert_eq!(
        count_for_job(&state, "happyview_backfill_queue", &job_id).await,
        0
    );
}

#[tokio::test]
async fn a_resumed_discovery_continues_from_its_saved_cursor() {
    let mock = MockServer::start().await;
    let state = pipeline_state(&mock, &[POST]).await;
    seed_job(
        &state,
        "resume-cursor",
        Some(POST),
        "network",
        "resolving_and_fetching",
        2,
        false,
    )
    .await;
    crate::db::query(
        "INSERT INTO happyview_backfill_cursors (job_id, collection, relay_cursor, done) VALUES ('resume-cursor', ?, 'c1', 0)",
    )
    .bind(POST)
    .execute(&state.db)
    .await
    .expect("seed cursor");
    Mock::given(method("GET"))
        .and(path("/xrpc/com.atproto.sync.listReposByCollection"))
        .and(query_param_is_missing("cursor"))
        .respond_with(ResponseTemplate::new(500))
        .expect(0)
        .mount(&mock)
        .await;
    mount_relay_page(&mock, POST, Some("c1"), &["did:plc:late"], None).await;
    mount_plc(&mock).await;
    mount_records(&mock, "did:plc:late", POST, 1).await;
    forbid_other_record_fetches(&mock).await;

    run_to_end(&state, "resume-cursor", DEFAULT_DISCOVERY_WINDOW).await;

    let job = job_row(&state, "resume-cursor").await;
    assert_eq!(
        (
            job.status.as_str(),
            job.processed_repos,
            job.discovery_complete
        ),
        ("completed", 1, 1)
    );
    let (done,): (i32,) = crate::db::query_as(
        "SELECT done FROM happyview_backfill_cursors WHERE job_id = 'resume-cursor'",
    )
    .fetch_one(&state.db)
    .await
    .expect("cursor row");
    assert_eq!(done, 1);
}

/// Requests the relay got for `collection`'s listing, by the cursor each one
/// carried (`None` for the first page).
async fn relay_requests(mock: &MockServer, collection: &str) -> Vec<Option<String>> {
    mock.received_requests()
        .await
        .unwrap_or_default()
        .into_iter()
        .filter(|r| r.url.path() == "/xrpc/com.atproto.sync.listReposByCollection")
        .filter(|r| {
            r.url
                .query_pairs()
                .any(|(k, v)| k == "collection" && v == collection)
        })
        .map(|r| {
            r.url
                .query_pairs()
                .find(|(k, _)| k == "cursor")
                .map(|(_, v)| v.into_owned())
        })
        .collect()
}

/// `collection`'s page at `cursor` answers `status` for its next `times`
/// requests, ahead of any other mock for it.
async fn fail_relay_page(
    mock: &MockServer,
    collection: &str,
    cursor: Option<&str>,
    response: ResponseTemplate,
    times: u64,
) {
    let builder = Mock::given(method("GET"))
        .and(path("/xrpc/com.atproto.sync.listReposByCollection"))
        .and(query_param("collection", collection));
    let builder = match cursor {
        Some(c) => builder.and(query_param("cursor", c)),
        None => builder.and(query_param_is_missing("cursor")),
    };
    builder
        .respond_with(response)
        .up_to_n_times(times)
        .with_priority(1)
        .mount(mock)
        .await;
}

async fn job_stage_and_error(state: &AppState, job_id: &str) -> (String, Option<String>) {
    crate::db::query_as("SELECT stage, error FROM happyview_backfill_jobs WHERE id = ?")
        .bind(job_id)
        .fetch_one(&state.db)
        .await
        .expect("job row")
}

async fn cursor_row(state: &AppState, job_id: &str, collection: &str) -> (Option<String>, i32) {
    crate::db::query_as(
        "SELECT relay_cursor, done FROM happyview_backfill_cursors WHERE job_id = ? AND collection = ?",
    )
    .bind(job_id)
    .bind(collection)
    .fetch_one(&state.db)
    .await
    .expect("cursor row")
}

async fn count_events(state: &AppState, event_type: &str) -> i64 {
    crate::db::query_as::<(i64,)>("SELECT COUNT(*) FROM happyview_event_logs WHERE event_type = ?")
        .bind(event_type)
        .fetch_one(&state.db)
        .await
        .expect("count events")
        .0
}

/// HAP-422: a relay page that fails on every attempt mid-listing. The job
/// must not complete on the part of the network it saw: it pauses with its
/// cursor unfinished, and resuming it continues from that cursor.
#[tokio::test]
async fn a_relay_page_that_keeps_failing_pauses_the_job_and_resume_continues_from_its_cursor() {
    let mock = MockServer::start().await;
    let state = pipeline_state(&mock, &[POST]).await;
    mount_relay_page(&mock, POST, None, &["did:plc:a"], Some("c1")).await;
    fail_relay_page(
        &mock,
        POST,
        Some("c1"),
        ResponseTemplate::new(502),
        u64::from(super::TEST_RELAY_RETRY.max_attempts),
    )
    .await;
    mount_relay_page(&mock, POST, Some("c1"), &["did:plc:b"], None).await;
    mount_plc(&mock).await;
    mount_records(&mock, "did:plc:a", POST, 1).await;
    mount_records(&mock, "did:plc:b", POST, 1).await;
    forbid_other_record_fetches(&mock).await;

    let job_id = create_backfill_job(&jobs(&state), Some(POST), &[])
        .await
        .expect("create job");
    run_to_end(&state, &job_id, DEFAULT_DISCOVERY_WINDOW).await;

    let job = job_row(&state, &job_id).await;
    assert_eq!(
        (
            job.status.as_str(),
            job.discovery_complete,
            job.processed_repos
        ),
        ("paused", 0, 1),
        "a job whose discovery stopped short must not complete"
    );
    assert_eq!(
        cursor_row(&state, &job_id, POST).await,
        (Some("c1".to_string()), 0)
    );
    let (stage, error) = job_stage_and_error(&state, &job_id).await;
    assert_eq!(stage, "discovery_incomplete");
    let error = error.expect("the pause says why");
    assert!(
        error.contains("discovery did not finish for app.test.post"),
        "{error}"
    );
    assert_eq!(count_events(&state, "backfill.discovery_failed").await, 1);
    assert_eq!(
        count_events(&state, "backfill.discovery_incomplete").await,
        1
    );
    let attempts = relay_requests(&mock, POST).await;
    assert_eq!(
        attempts
            .iter()
            .filter(|c| c.as_deref() == Some("c1"))
            .count() as u32,
        super::TEST_RELAY_RETRY.max_attempts,
        "the failing page is retried up to the policy's attempts: {attempts:?}"
    );

    // An operator resumes the paused job.
    crate::db::query(
        "UPDATE happyview_backfill_jobs SET status = 'running', error = NULL WHERE id = ?",
    )
    .bind(&job_id)
    .execute(&state.db)
    .await
    .expect("resume");
    run_to_end(&state, &job_id, DEFAULT_DISCOVERY_WINDOW).await;

    let job = job_row(&state, &job_id).await;
    assert_eq!(
        (
            job.status.as_str(),
            job.discovery_complete,
            job.processed_repos
        ),
        ("completed", 1, 2)
    );
    assert_eq!(cursor_row(&state, &job_id, POST).await.1, 1);
    let first_pages = relay_requests(&mock, POST)
        .await
        .into_iter()
        .filter(Option::is_none)
        .count();
    assert_eq!(
        first_pages, 1,
        "the resumed discovery starts at the saved cursor"
    );
}

/// HAP-422: a 5xx from the relay is retried, and the job completes once the
/// page comes back.
#[tokio::test]
async fn a_relay_5xx_is_retried_and_the_job_completes() {
    let mock = MockServer::start().await;
    let state = pipeline_state(&mock, &[POST]).await;
    mount_relay_page(&mock, POST, None, &["did:plc:a"], Some("c1")).await;
    fail_relay_page(&mock, POST, Some("c1"), ResponseTemplate::new(503), 2).await;
    mount_relay_page(&mock, POST, Some("c1"), &["did:plc:b"], None).await;
    mount_plc(&mock).await;
    mount_records(&mock, "did:plc:a", POST, 1).await;
    mount_records(&mock, "did:plc:b", POST, 1).await;
    forbid_other_record_fetches(&mock).await;

    let job_id = create_backfill_job(&jobs(&state), Some(POST), &[])
        .await
        .expect("create job");
    run_to_end(&state, &job_id, DEFAULT_DISCOVERY_WINDOW).await;

    let job = job_row(&state, &job_id).await;
    assert_eq!(
        (
            job.status.as_str(),
            job.discovery_complete,
            job.processed_repos
        ),
        ("completed", 1, 2)
    );
    assert_eq!(count_events(&state, "backfill.discovery_failed").await, 0);
    let c1 = relay_requests(&mock, POST)
        .await
        .into_iter()
        .filter(|c| c.as_deref() == Some("c1"))
        .count();
    assert_eq!(c1, 3, "two 503s, then the page");
}

/// HAP-422: a relay body that does not parse is retried like a 5xx.
#[tokio::test]
async fn an_unreadable_relay_page_is_retried() {
    let mock = MockServer::start().await;
    let state = pipeline_state(&mock, &[POST]).await;
    fail_relay_page(
        &mock,
        POST,
        None,
        ResponseTemplate::new(200).set_body_string("<html>bad gateway</html>"),
        1,
    )
    .await;
    mount_relay_page(&mock, POST, None, &["did:plc:a"], None).await;
    mount_plc(&mock).await;
    mount_records(&mock, "did:plc:a", POST, 1).await;
    forbid_other_record_fetches(&mock).await;

    let job_id = create_backfill_job(&jobs(&state), Some(POST), &[])
        .await
        .expect("create job");
    run_to_end(&state, &job_id, DEFAULT_DISCOVERY_WINDOW).await;

    let job = job_row(&state, &job_id).await;
    assert_eq!(
        (
            job.status.as_str(),
            job.discovery_complete,
            job.processed_repos
        ),
        ("completed", 1, 1)
    );
}

/// HAP-422: of two collections, one whose listing fails leaves the job
/// paused naming it, while the other finishes.
#[tokio::test]
async fn a_failed_collection_is_named_while_the_others_finish() {
    let mock = MockServer::start().await;
    let state = pipeline_state(&mock, &[POST, LIKE]).await;
    mount_relay_page(&mock, POST, None, &["did:plc:a"], None).await;
    fail_relay_page(
        &mock,
        LIKE,
        None,
        ResponseTemplate::new(500),
        u64::from(super::TEST_RELAY_RETRY.max_attempts),
    )
    .await;
    mount_plc(&mock).await;
    mount_records(&mock, "did:plc:a", POST, 1).await;
    forbid_other_record_fetches(&mock).await;

    let job_id = create_backfill_job(&jobs(&state), None, &[])
        .await
        .expect("create job");
    run_to_end(&state, &job_id, DEFAULT_DISCOVERY_WINDOW).await;

    let job = job_row(&state, &job_id).await;
    assert_eq!((job.status.as_str(), job.discovery_complete), ("paused", 0));
    let (_, error) = job_stage_and_error(&state, &job_id).await;
    let error = error.expect("the pause says why");
    assert!(error.contains(LIKE) && !error.contains(POST), "{error}");
}

#[test]
fn the_relay_backoff_doubles_up_to_its_cap_and_honours_retry_after() {
    let policy = RelayRetry {
        max_attempts: 8,
        base_delay: Duration::from_secs(1),
        max_delay: Duration::from_secs(60),
    };
    // Jitter 1.0 is the top of the range: the backoff itself.
    let top = |n| relay_retry_delay(&policy, n, None, 1.0);
    assert_eq!(top(1), Duration::from_secs(1));
    assert_eq!(top(2), Duration::from_secs(2));
    assert_eq!(top(5), Duration::from_secs(16));
    assert_eq!(top(7), Duration::from_secs(60));
    assert_eq!(top(40), Duration::from_secs(60));
    // Jitter 0.0 halves it.
    assert_eq!(
        relay_retry_delay(&policy, 3, None, 0.0),
        Duration::from_secs(2)
    );
    // A Retry-After longer than the backoff wins; a shorter one does not.
    assert_eq!(
        relay_retry_delay(&policy, 1, Some(Duration::from_secs(30)), 0.5),
        Duration::from_secs(30)
    );
    assert_eq!(
        relay_retry_delay(&policy, 5, Some(Duration::from_secs(1)), 1.0),
        Duration::from_secs(16)
    );
}

/// Wait for a spawned job to leave `running`.
async fn wait_for_job_to_settle(state: &AppState, job_id: &str) -> JobRow {
    tokio::time::timeout(Duration::from_secs(60), async {
        loop {
            let job = job_row(state, job_id).await;
            if job.status != "running" {
                return job;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .expect("the job should finish")
}

fn cursor_body(
    collection: Option<&str>,
    dids: Option<Vec<String>>,
    source: Option<&str>,
    cursor: &str,
) -> Json<CreateBackfillBody> {
    Json(CreateBackfillBody {
        collection: collection.map(str::to_string),
        did: None,
        dids,
        source: source.map(str::to_string),
        relay_cursor: Some(cursor.to_string()),
    })
}

/// HAP-422: a crawl that completed before discovery paused on a relay error
/// is finished by a new job started at the cursor it stopped at. Nothing of
/// the old job is needed: the cursor comes from the request.
#[tokio::test]
async fn a_crawl_started_from_a_relay_cursor_discovers_only_what_follows_it() {
    let mock = MockServer::start().await;
    let state = pipeline_state(&mock, &[POST]).await;
    fail_relay_page(&mock, POST, None, ResponseTemplate::new(500), 1000).await;
    mount_relay_page(&mock, POST, Some("c9"), &["did:plc:late"], None).await;
    mount_plc(&mock).await;
    mount_records(&mock, "did:plc:late", POST, 1).await;
    forbid_other_record_fetches(&mock).await;

    let (status, Json(body)) = create_backfill(
        State(jobs(&state)),
        super_auth(&state),
        cursor_body(Some(POST), None, None, "c9"),
    )
    .await
    .expect("create a crawl from a cursor");
    assert_eq!(status, StatusCode::CREATED);
    let job_id = body["id"].as_str().expect("id").to_string();

    let job = wait_for_job_to_settle(&state, &job_id).await;
    assert_eq!(
        (
            job.status.as_str(),
            job.discovery_complete,
            job.processed_repos,
            job.total_repos
        ),
        ("completed", 1, 1, 1)
    );
    assert_eq!(cursor_row(&state, &job_id, POST).await.1, 1);
    assert!(
        relay_requests(&mock, POST)
            .await
            .iter()
            .all(Option::is_some),
        "discovery must not start from the first page"
    );
    let (detail,): (String,) = crate::db::query_as(
        "SELECT CAST(detail AS TEXT) FROM happyview_event_logs WHERE event_type = 'backfill.started'",
    )
    .fetch_one(&state.db)
    .await
    .expect("started event");
    assert!(
        detail.contains("\"relay_cursor_prefix\":\"c9\"") && !detail.contains("\"relay_cursor\""),
        "only a prefix of the cursor is logged: {detail}"
    );
}

/// HAP-422: a second continuation of a collection is refused while a crawl
/// of it is unfinished, so the same tail isn't fetched twice.
#[tokio::test]
async fn a_continuation_is_refused_while_a_crawl_of_the_collection_is_unfinished() {
    let mock = MockServer::start().await;
    let state = pipeline_state(&mock, &[POST]).await;
    seed_job(
        &state,
        "busy",
        Some(POST),
        "network",
        "resolving_and_fetching",
        2,
        false,
    )
    .await;
    crate::db::query(
        "UPDATE happyview_backfill_jobs SET status = 'paused', source = 'crawl' WHERE id = 'busy'",
    )
    .execute(&state.db)
    .await
    .expect("pause");

    let refused = create_backfill(
        State(jobs(&state)),
        super_auth(&state),
        cursor_body(Some(POST), None, None, "c9"),
    )
    .await;
    assert!(
        matches!(refused, Err(AdminError::Conflict(ref m)) if m.contains("busy")),
        "a paused crawl of the collection blocks a continuation"
    );
    let (jobs_made,): (i64,) = crate::db::query_as("SELECT COUNT(*) FROM happyview_backfill_jobs")
        .fetch_one(&state.db)
        .await
        .expect("count jobs");
    assert_eq!(jobs_made, 1);
}

struct NeverRuns;

#[async_trait::async_trait]
impl happyview_source_jetstream::compose::BackfillExecutor for NeverRuns {
    fn name(&self) -> &'static str {
        "store-pass"
    }

    async fn run(
        &self,
        _job: happyview_source_jetstream::compose::JobHandle,
        _collection: &str,
    ) -> Result<happyview_source_jetstream::compose::JobTotals, String> {
        panic!("a refused continuation runs nothing");
    }
}

/// HAP-422: an executor's collection isn't crawled, so a relay cursor for it
/// is refused.
#[tokio::test]
async fn a_relay_cursor_for_an_executor_collection_is_refused() {
    let mock = MockServer::start().await;
    let state = pipeline_state(&mock, &[POST]).await;
    let mut jobs = jobs(&state);
    let executor: std::sync::Arc<dyn happyview_source_jetstream::compose::BackfillExecutor> =
        std::sync::Arc::new(NeverRuns);
    jobs.compose.executor_for = Some(std::sync::Arc::new(move |c: &str| {
        (c == POST).then(|| std::sync::Arc::clone(&executor))
    }));
    let refused = create_backfill(
        State(jobs),
        super_auth(&state),
        cursor_body(Some(POST), None, None, "c9"),
    )
    .await;
    assert!(matches!(refused, Err(AdminError::BadRequest(_))));
    let (jobs_made,): (i64,) = crate::db::query_as("SELECT COUNT(*) FROM happyview_backfill_jobs")
        .fetch_one(&state.db)
        .await
        .expect("count jobs");
    assert_eq!(jobs_made, 0);
}

/// HAP-422: a relay cursor belongs to one collection's network crawl.
#[tokio::test]
async fn a_relay_cursor_is_refused_outside_a_collection_crawl() {
    let mock = MockServer::start().await;
    let state = pipeline_state(&mock, &[POST]).await;
    for (why, body) in [
        ("no collection", cursor_body(None, None, None, "c1")),
        (
            "accounts",
            cursor_body(Some(POST), Some(vec!["did:plc:a".into()]), None, "c1"),
        ),
        (
            "replay",
            cursor_body(Some(POST), None, Some("replay"), "c1"),
        ),
        ("empty cursor", cursor_body(Some(POST), None, None, "  ")),
    ] {
        let refused = create_backfill(State(jobs(&state)), super_auth(&state), body).await;
        assert!(
            matches!(refused, Err(AdminError::BadRequest(_))),
            "{why} must be refused"
        );
    }
    let (jobs_made,): (i64,) = crate::db::query_as("SELECT COUNT(*) FROM happyview_backfill_jobs")
        .fetch_one(&state.db)
        .await
        .expect("count jobs");
    assert_eq!(jobs_made, 0, "a refused request creates no job");
}

/// HAP-422: the job list names the collections whose discovery is unfinished.
#[tokio::test]
async fn the_job_list_names_unfinished_discovery() {
    let mock = MockServer::start().await;
    let state = pipeline_state(&mock, &[POST]).await;
    seed_job(
        &state,
        "partial",
        Some(POST),
        "network",
        "completed",
        2,
        true,
    )
    .await;
    crate::db::query(
        "INSERT INTO happyview_backfill_cursors (job_id, collection, relay_cursor, done) VALUES ('partial', ?, 'c1', 0)",
    )
    .bind(POST)
    .execute(&state.db)
    .await
    .expect("seed cursor");
    // An executor checkpoints in the cursor table with `done = 0`.
    seed_job(
        &state,
        "executor",
        Some(POST),
        "network",
        "completed",
        2,
        true,
    )
    .await;
    crate::db::query(
        "UPDATE happyview_backfill_jobs SET source = 'store-pass' WHERE id = 'executor'",
    )
    .execute(&state.db)
    .await
    .expect("source");
    crate::db::query(
        "INSERT INTO happyview_backfill_cursors (job_id, collection, relay_cursor, done) VALUES ('executor', ?, 'x1', 0)",
    )
    .bind(POST)
    .execute(&state.db)
    .await
    .expect("seed checkpoint");
    let Json(listed) = backfill_status(State(jobs(&state)), super_auth(&state))
        .await
        .expect("list jobs");
    let job = listed.iter().find(|j| j.id == "partial").expect("listed");
    assert_eq!(
        job.discovery_unfinished,
        vec![UnfinishedDiscovery {
            collection: POST.to_string(),
            relay_cursor: Some("c1".to_string()),
        }]
    );
    let job = listed.iter().find(|j| j.id == "executor").expect("listed");
    assert!(
        job.discovery_unfinished.is_empty(),
        "an executor's checkpoint is not discovery"
    );
}

/// A job's failure set, as `(did, collection, phase, kind, state)`, in order.
async fn failure_set(
    state: &AppState,
    job_id: &str,
) -> Vec<(String, String, String, String, String)> {
    crate::db::query_as(&adapt_sql(
        "SELECT did, collection, phase, kind, state FROM happyview_backfill_failures \
         WHERE job_id = ? ORDER BY did, collection",
        state.db_backend,
    ))
    .bind(job_id)
    .fetch_all(&state.db)
    .await
    .expect("failure set")
}

/// The states of a job's failure set, in `(did, collection)` order.
async fn failure_states(state: &AppState, job_id: &str) -> Vec<String> {
    failure_set(state, job_id)
        .await
        .into_iter()
        .map(|(_, _, _, _, state)| state)
        .collect()
}

/// `did`'s `listRecords` for `collection` answers `response`, ahead of any
/// other mock for it, for its next `times` requests.
async fn fail_records(
    mock: &MockServer,
    did: &str,
    collection: &str,
    response: ResponseTemplate,
    times: u64,
) {
    Mock::given(method("GET"))
        .and(path("/xrpc/com.atproto.repo.listRecords"))
        .and(query_param("repo", did))
        .and(query_param("collection", collection))
        .respond_with(response)
        .up_to_n_times(times)
        .with_priority(1)
        .mount(mock)
        .await;
}

fn repo_not_found() -> ResponseTemplate {
    ResponseTemplate::new(400).set_body_json(serde_json::json!({
        "error": "InvalidRequest",
        "message": "Could not find repo",
    }))
}

/// HAP-421, HAP-476: a fetch waiting to retry survives a pause. The unit
/// stays queued, uncounted, with its attempts and when its retry is due, and
/// the resumed job fetches it and counts it once.
#[tokio::test]
async fn a_pause_mid_retry_keeps_the_retry_and_the_resumed_job_refetches_the_repo() {
    let mock = MockServer::start().await;
    let state = pipeline_state(&mock, &[POST]).await;
    mount_plc(&mock).await;
    // Two attempts fail retryably. The second retry waits out the host's
    // backoff (at least 750 ms in all), and the pause lands meanwhile.
    fail_records(&mock, "did:plc:slow", POST, ResponseTemplate::new(503), 2).await;
    mount_records(&mock, "did:plc:slow", POST, 2).await;
    forbid_other_record_fetches(&mock).await;

    let job_id = create_backfill_job(&jobs(&state), Some(POST), &["did:plc:slow".to_string()])
        .await
        .expect("create job");
    let pauser = {
        let state = state.clone();
        let job_id = job_id.clone();
        tokio::spawn(async move {
            // Wait for the first attempt to schedule its retry.
            for _ in 0..200 {
                if !failure_set(&state, &job_id).await.is_empty() {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
            request_pause(&jobs(&state), &job_id).await;
        })
    };
    run_to_end(&state, &job_id, DEFAULT_DISCOVERY_WINDOW).await;
    pauser.await.expect("pauser");

    let job = job_row(&state, &job_id).await;
    assert_eq!(job.status, "paused");
    assert_eq!(
        failure_set(&state, &job_id).await,
        vec![(
            "did:plc:slow".to_string(),
            POST.to_string(),
            "fetch".to_string(),
            "pds_server_error".to_string(),
            "pending".to_string()
        )],
        "the retry is persisted as pending"
    );
    assert_eq!(
        job.processed_repos, 0,
        "a unit waiting to retry is not processed"
    );
    let (attempts, retry_at) = queue_retry_state(&state, &job_id, "did:plc:slow").await;
    assert!(
        (1..=2).contains(&attempts),
        "the unit keeps its attempts: {attempts}"
    );
    assert!(retry_at.is_some(), "and when its retry is due");
    assert_eq!(
        failure_attempts(&state, &job_id, "did:plc:slow").await,
        attempts
    );

    crate::db::query("UPDATE happyview_backfill_jobs SET status = 'running' WHERE id = ?")
        .bind(&job_id)
        .execute(&state.db)
        .await
        .expect("resume");
    run_to_end(&state, &job_id, DEFAULT_DISCOVERY_WINDOW).await;

    let job = job_row(&state, &job_id).await;
    assert_eq!(
        (
            job.status.as_str(),
            job.total_records,
            job.processed_repos,
            job.total_repos
        ),
        ("completed", 2, 1, 1),
        "the resumed job fetches the repo and counts it once"
    );
    assert_eq!(
        failure_states(&state, &job_id).await,
        vec!["recovered".to_string()],
        "a refetched repo is marked recovered"
    );
    assert_eq!(
        count_for_job(&state, "happyview_backfill_queue", &job_id).await,
        0
    );
}

/// A queued unit's `(attempts, retry_at)`.
async fn queue_retry_state(state: &AppState, job_id: &str, did: &str) -> (i32, Option<i64>) {
    crate::db::query_as(&adapt_sql(
        "SELECT attempts, retry_at FROM happyview_backfill_queue WHERE job_id = ? AND did = ?",
        state.db_backend,
    ))
    .bind(job_id)
    .bind(did)
    .fetch_one(&state.db)
    .await
    .expect("queued unit")
}

/// The attempts on `did`'s failure row.
async fn failure_attempts(state: &AppState, job_id: &str, did: &str) -> i32 {
    crate::db::query_as::<(i32,)>(&adapt_sql(
        "SELECT attempts FROM happyview_backfill_failures WHERE job_id = ? AND did = ?",
        state.db_backend,
    ))
    .bind(job_id)
    .bind(did)
    .fetch_one(&state.db)
    .await
    .expect("failure row")
    .0
}

/// HAP-421: a retry that succeeds takes its repo out of the failure set.
#[tokio::test]
async fn a_retry_that_succeeds_clears_its_pending_row() {
    let mock = MockServer::start().await;
    let state = pipeline_state(&mock, &[POST]).await;
    mount_plc(&mock).await;
    fail_records(&mock, "did:plc:flaky", POST, ResponseTemplate::new(503), 1).await;
    mount_records(&mock, "did:plc:flaky", POST, 1).await;
    forbid_other_record_fetches(&mock).await;

    let job_id = create_backfill_job(&jobs(&state), Some(POST), &["did:plc:flaky".to_string()])
        .await
        .expect("create job");
    run_to_end(&state, &job_id, DEFAULT_DISCOVERY_WINDOW).await;

    let job = job_row(&state, &job_id).await;
    assert_eq!((job.status.as_str(), job.total_records), ("completed", 1));
    assert_eq!(
        failure_states(&state, &job_id).await,
        vec!["recovered".to_string()]
    );
}

/// HAP-421: a retry-failed job that fetches a repo marks the source job's
/// rows for it recovered, so retrying the source job again has nothing to do
/// rather than fetching everything a second time.
#[tokio::test]
async fn a_successful_retry_recovers_the_source_rows_and_a_second_retry_has_nothing_to_do() {
    let mock = MockServer::start().await;
    let state = pipeline_state(&mock, &[POST]).await;
    mount_plc(&mock).await;
    mount_records(&mock, "did:plc:back", POST, 1).await;
    forbid_other_record_fetches(&mock).await;
    seed_job(
        &state,
        "source-job",
        Some(POST),
        "network",
        "completed",
        2,
        true,
    )
    .await;
    finish_job(
        &state,
        "source-job",
        "completed",
        "2026-01-02T00:00:00+00:00",
    )
    .await;
    for (collection, phase) in [(POST, "fetch"), ("", "resolve")] {
        crate::db::query(
            "INSERT INTO happyview_backfill_failures (job_id, did, collection, phase, kind, state, attempts, last_at) \
             VALUES ('source-job', 'did:plc:back', ?, ?, 'timeout', 'failed', 3, '2026-01-01T00:00:00+00:00')",
        )
        .bind(collection)
        .bind(phase)
        .execute(&state.db)
        .await
        .expect("seed failure");
    }
    let retry = || {
        retry_failed_backfill(
            State(jobs(&state)),
            super_auth(&state),
            Path("source-job".to_string()),
            Json(RetryFailedBody { kinds: None }),
        )
    };

    let (_, Json(body)) = retry().await.expect("retry-failed");
    let retry_id = body["id"].as_str().expect("id").to_string();
    let job = wait_for_job_to_settle(&state, &retry_id).await;
    assert_eq!((job.status.as_str(), job.total_records), ("completed", 1));
    assert_eq!(
        failure_states(&state, "source-job").await,
        vec!["recovered".to_string(), "recovered".to_string()],
        "the fetch and the resolve failure are both recovered"
    );
    assert!(
        matches!(retry().await, Err(AdminError::BadRequest(_))),
        "nothing is left to retry"
    );
}

/// HAP-421: a fetch the job stopped partway through is cancelled, never a
/// success.
#[tokio::test]
async fn a_fetch_cut_short_by_a_stop_is_not_complete() {
    let mock = MockServer::start().await;
    let state = pipeline_state(&mock, &[POST]).await;
    let outcome = fetch_records_page_loop(
        &jobs(&state),
        "no-job",
        &mock.uri(),
        "did:plc:any",
        POST,
        Some("c7".to_string()),
        &AtomicBool::new(true),
        &FetchGate::default(),
    )
    .await;
    match outcome {
        FetchOutcome::Cancelled { count, cursor } => {
            assert_eq!((count, cursor.as_deref()), (0, Some("c7")));
        }
        _ => panic!("a stopped fetch must report Cancelled"),
    }
}

/// HAP-421: give-ups past the 10,000-row detail cap still go into the
/// failure set, one row per collection, and retry-failed finds them there.
#[tokio::test]
async fn give_ups_past_the_detail_cap_are_kept_and_retried() {
    let mock = MockServer::start().await;
    let state = pipeline_state(&mock, &[POST, LIKE]).await;
    mount_plc(&mock).await;
    for did in ["did:plc:gone1", "did:plc:gone2"] {
        for collection in [POST, LIKE] {
            fail_records(&mock, did, collection, repo_not_found(), 10).await;
        }
    }
    forbid_other_record_fetches(&mock).await;

    let job_id = create_backfill_job(
        &jobs(&state),
        None,
        &["did:plc:gone1".to_string(), "did:plc:gone2".to_string()],
    )
    .await
    .expect("create job");
    // The detail log is already full.
    crate::db::query(
        "WITH RECURSIVE n(i) AS (SELECT 0 UNION ALL SELECT i + 1 FROM n WHERE i < ? - 1) \
         INSERT INTO happyview_backfill_errors (job_id, did, collection, phase, kind, message, attempts, last_at) \
         SELECT ?, 'did:plc:old' || i, NULL, 'fetch', 'timeout', 'boom', 1, '2026-01-01T00:00:00+00:00' FROM n",
    )
    .bind(ERROR_DETAIL_CAP)
    .bind(&job_id)
    .execute(&state.db)
    .await
    .expect("fill the detail log");
    run_to_end(&state, &job_id, DEFAULT_DISCOVERY_WINDOW).await;

    assert_eq!(job_row(&state, &job_id).await.status, "completed");
    assert_eq!(
        count_for_job(&state, "happyview_backfill_errors", &job_id).await,
        ERROR_DETAIL_CAP,
        "the detail cap still holds"
    );
    let set = failure_set(&state, &job_id).await;
    let expected: Vec<(String, String, String, String, String)> =
        ["did:plc:gone1", "did:plc:gone2"]
            .into_iter()
            .flat_map(|did| {
                let mut collections = [LIKE, POST];
                collections.sort();
                collections.map(|c| {
                    (
                        did.to_string(),
                        c.to_string(),
                        "fetch".to_string(),
                        "repo_not_found".to_string(),
                        "failed".to_string(),
                    )
                })
            })
            .collect();
    assert_eq!(set, expected);

    let (status, Json(body)) = retry_failed_backfill(
        State(jobs(&state)),
        super_auth(&state),
        Path(job_id.clone()),
        Json(RetryFailedBody {
            kinds: Some(vec!["repo_not_found".to_string()]),
        }),
    )
    .await
    .expect("retry-failed");
    assert_eq!(status, StatusCode::CREATED);
    let retry_id = body["id"].as_str().expect("id").to_string();
    let retried: Vec<(String,)> = crate::db::query_as(
        "SELECT did FROM happyview_backfill_queue WHERE job_id = ? ORDER BY did",
    )
    .bind(&retry_id)
    .fetch_all(&state.db)
    .await
    .expect("retry units");
    assert_eq!(
        retried,
        vec![
            ("did:plc:gone1".to_string(),),
            ("did:plc:gone2".to_string(),)
        ],
        "retry-failed reads the failure set, not only the capped detail log"
    );
}

/// HAP-421: a resolve give-up goes into the failure set too.
#[tokio::test]
async fn a_resolve_give_up_is_in_the_failure_set() {
    let mock = MockServer::start().await;
    let state = pipeline_state(&mock, &[POST]).await;
    Mock::given(method("GET"))
        .and(path("/did:plc:nobody"))
        .respond_with(ResponseTemplate::new(404))
        .mount(&mock)
        .await;
    forbid_other_record_fetches(&mock).await;

    let job_id = create_backfill_job(&jobs(&state), Some(POST), &["did:plc:nobody".to_string()])
        .await
        .expect("create job");
    run_to_end(&state, &job_id, DEFAULT_DISCOVERY_WINDOW).await;

    let set = failure_set(&state, &job_id).await;
    assert_eq!(set.len(), 1, "{set:?}");
    assert_eq!(
        (set[0].0.as_str(), set[0].2.as_str(), set[0].4.as_str()),
        ("did:plc:nobody", "resolve", "failed")
    );
}

/// HAP-421: a fetch whose retries run out turns its pending row into a
/// give-up, and a give-up nobody deferred is written as failed too.
#[tokio::test]
async fn a_retry_that_runs_out_is_recorded_as_failed() {
    let mock = MockServer::start().await;
    let state = pipeline_state(&mock, &[POST]).await;
    mount_plc(&mock).await;
    fail_records(&mock, "did:plc:down", POST, ResponseTemplate::new(503), 100).await;
    fail_records(&mock, "did:plc:gone", POST, repo_not_found(), 100).await;
    forbid_other_record_fetches(&mock).await;

    let job_id = create_backfill_job(
        &jobs(&state),
        Some(POST),
        &["did:plc:down".to_string(), "did:plc:gone".to_string()],
    )
    .await
    .expect("create job");
    run_to_end(&state, &job_id, DEFAULT_DISCOVERY_WINDOW).await;

    assert_eq!(job_row(&state, &job_id).await.status, "completed");
    let set = failure_set(&state, &job_id).await;
    assert_eq!(
        set.iter()
            .map(|(did, _, _, kind, state)| (did.as_str(), kind.as_str(), state.as_str()))
            .collect::<Vec<_>>(),
        vec![
            ("did:plc:down", "pds_server_error", "failed"),
            ("did:plc:gone", "repo_not_found", "failed"),
        ]
    );
}

/// HAP-421: a finished job's failure set outlives a flush and the retention
/// sweep, as its error log does, so retry-failed never falls back to the
/// capped log.
#[tokio::test]
async fn the_failure_set_outlives_a_flush_and_the_retention_sweep() {
    let state = state_with_errors_job("job-kept", Some(POST), "{}").await;
    crate::db::query(
        "UPDATE happyview_backfill_jobs SET completed_at = '2026-01-01T00:00:00+00:00' WHERE id = 'job-kept'",
    )
    .execute(&state.db)
    .await
    .expect("completed_at");
    crate::db::query(
        "INSERT INTO happyview_backfill_failures (job_id, did, collection, phase, kind, state, attempts, last_at) \
         VALUES ('job-kept', 'did:plc:a', ?, 'fetch', 'timeout', 'failed', 3, '2026-01-01T00:00:00+00:00')",
    )
    .bind(POST)
    .execute(&state.db)
    .await
    .expect("seed failure");

    flush_job_details(&jobs(&state), "job-kept", 100)
        .await
        .expect("flush");
    flush_finished_details(&jobs(&state), 100)
        .await
        .expect("flush all");
    sweep_backfill_details(&jobs(&state), "2030-01-01T00:00:00+00:00")
        .await
        .expect("sweep");
    assert_eq!(failure_set(&state, "job-kept").await.len(), 1);
}

/// HAP-421: a job with a failure set retries from it alone. Its capped error
/// log is read only for a job from before the failure set, so a repo it
/// lists that the failure set has as recovered is not retried again.
#[tokio::test]
async fn retry_failed_reads_the_error_log_only_without_a_failure_set() {
    let state = state_with_errors_job("job-both", Some(POST), "{}").await;
    crate::db::query(
        "INSERT INTO happyview_backfill_failures (job_id, did, collection, phase, kind, state, attempts, last_at) \
         VALUES ('job-both', 'did:plc:back', ?, 'fetch', 'timeout', 'recovered', 3, '2026-01-01T00:00:00+00:00')",
    )
    .bind(POST)
    .execute(&state.db)
    .await
    .expect("seed failure");
    insert_error(
        &state,
        "job-both",
        "did:plc:back",
        "fetch",
        BackfillErrorKind::Timeout,
    )
    .await;
    let refused = retry_failed_backfill(
        State(jobs(&state)),
        super_auth(&state),
        Path("job-both".to_string()),
        Json(RetryFailedBody { kinds: None }),
    )
    .await;
    assert!(
        matches!(refused, Err(AdminError::BadRequest(_))),
        "the error log's copy of a recovered repo is not retried"
    );
}

/// HAP-421: a second retry-failed of a job is refused while its first retry
/// is unfinished, and allowed once it has finished.
#[tokio::test]
async fn retry_failed_refuses_a_second_retry_while_the_first_is_unfinished() {
    let state = state_with_errors_job("job-twice", Some(POST), "{}").await;
    crate::db::query(
        "INSERT INTO happyview_backfill_failures (job_id, did, collection, phase, kind, state, attempts, last_at) \
         VALUES ('job-twice', 'did:plc:a', ?, 'fetch', 'timeout', 'failed', 3, '2026-01-01T00:00:00+00:00')",
    )
    .bind(POST)
    .execute(&state.db)
    .await
    .expect("seed failure");
    let retry = || {
        retry_failed_backfill(
            State(jobs(&state)),
            super_auth(&state),
            Path("job-twice".to_string()),
            Json(RetryFailedBody { kinds: None }),
        )
    };

    let (_, Json(body)) = retry().await.expect("first retry");
    let first = body["id"].as_str().expect("id").to_string();
    // Let its run end (the collection isn't indexed here, so it fails at
    // once), then hold it unfinished.
    for _ in 0..500 {
        if job_row(&state, &first).await.status != "running" {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    finish_job(&state, &first, "paused", "2026-01-02T00:00:00+00:00").await;
    assert!(
        matches!(retry().await, Err(AdminError::Conflict(_))),
        "a second retry runs the same repos again"
    );

    finish_job(&state, &first, "completed", "2026-01-02T00:00:00+00:00").await;
    let _ = retry().await.expect("a retry after the first finished");
}

/// Review focus 1: deferred resolutions occupy the window. If only the
/// final pass retried them, discovery would wait for room forever.
#[tokio::test]
async fn a_window_full_of_deferred_resolutions_still_drains() {
    let mock = MockServer::start().await;
    let state = pipeline_state(&mock, &[POST]).await;
    mount_relay_page(&mock, POST, None, &["did:plc:slow"], Some("c1")).await;
    mount_relay_page(&mock, POST, Some("c1"), &["did:plc:next"], None).await;
    // The first lookup of `slow` fails retryably, so it sits deferred in
    // a window of one while discovery waits for room.
    Mock::given(method("GET"))
        .and(path("/did:plc:slow"))
        .respond_with(ResponseTemplate::new(503))
        .up_to_n_times(1)
        .with_priority(1)
        .mount(&mock)
        .await;
    mount_plc(&mock).await;
    mount_records(&mock, "did:plc:slow", POST, 1).await;
    mount_records(&mock, "did:plc:next", POST, 1).await;
    forbid_other_record_fetches(&mock).await;

    let job_id = create_backfill_job(&jobs(&state), Some(POST), &[])
        .await
        .expect("create job");
    run_to_end(&state, &job_id, 1).await;

    let job = job_row(&state, &job_id).await;
    assert_eq!((job.status.as_str(), job.processed_repos), ("completed", 2));
}

/// One PDS, more units than its worker's channel holds, and slow fetches.
/// The units its worker cannot take yet wait in the dispatcher. Once the
/// window is full nothing new arrives to prompt a retry, so the waiting
/// units must be retried on their own or the job stalls.
#[tokio::test]
async fn units_waiting_on_a_busy_pds_worker_are_dispatched_without_new_arrivals() {
    let mock = MockServer::start().await;
    let state = pipeline_state(&mock, &[POST]).await;
    let dids: Vec<String> = (0..151).map(|i| format!("did:plc:u{i:04}")).collect();
    let dids: Vec<&str> = dids.iter().map(String::as_str).collect();
    mount_relay_page(&mock, POST, None, &dids[..150], Some("c1")).await;
    mount_relay_page(&mock, POST, Some("c1"), &dids[150..], None).await;
    mount_plc(&mock).await;
    Mock::given(method("GET"))
        .and(path("/xrpc/com.atproto.repo.listRecords"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_json(serde_json::json!({"records": []}))
                .set_delay(Duration::from_millis(30)),
        )
        .expect(151)
        .mount(&mock)
        .await;

    let job_id = create_backfill_job(&jobs(&state), Some(POST), &[])
        .await
        .expect("create job");
    run_to_end(&state, &job_id, 150).await;

    let job = job_row(&state, &job_id).await;
    assert_eq!(
        (job.status.as_str(), job.processed_repos),
        ("completed", 151)
    );
    assert_eq!(
        count_for_job(&state, "happyview_backfill_queue", &job_id).await,
        0
    );
}

/// Review focus 2: `did:plc:a` is enqueued while the resolver is past it
/// (on `did:plc:m`), and discovery finishes before that pass ends. The
/// pass began before discovery finished, so another pass must follow.
#[tokio::test]
async fn a_unit_enqueued_behind_the_resolver_while_discovery_finishes_is_still_resolved() {
    let mock = MockServer::start().await;
    let state = pipeline_state(&mock, &[POST]).await;
    let pds = mock.uri();
    mount_relay_page(&mock, POST, None, &["did:plc:m"], Some("c1")).await;
    Mock::given(method("GET"))
        .and(path("/xrpc/com.atproto.sync.listReposByCollection"))
        .and(query_param("cursor", "c1"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_json(serde_json::json!({"repos": [{"did": "did:plc:a"}]}))
                .set_delay(Duration::from_millis(300)),
        )
        .mount(&mock)
        .await;
    Mock::given(method("GET"))
        .and(path("/did:plc:m"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_json(did_doc("did:plc:m", &pds))
                .set_delay(Duration::from_millis(900)),
        )
        .with_priority(1)
        .mount(&mock)
        .await;
    mount_plc(&mock).await;
    mount_records(&mock, "did:plc:m", POST, 1).await;
    mount_records(&mock, "did:plc:a", POST, 1).await;
    forbid_other_record_fetches(&mock).await;

    let job_id = create_backfill_job(&jobs(&state), Some(POST), &[])
        .await
        .expect("create job");
    run_to_end(&state, &job_id, DEFAULT_DISCOVERY_WINDOW).await;

    let job = job_row(&state, &job_id).await;
    assert_eq!(
        job.processed_repos, 2,
        "the unit behind the cursor must be fetched too"
    );
    assert_eq!(
        count_for_job(&state, "happyview_backfill_queue", &job_id).await,
        0
    );
}

/// A discovery that cannot write its queue fails the job; it never lets
/// the job finish as completed on whatever had been queued.
#[tokio::test]
async fn a_discovery_that_cannot_write_its_queue_fails_the_job() {
    let mock = MockServer::start().await;
    let state = pipeline_state(&mock, &[POST]).await;
    crate::db::query(
        "CREATE TRIGGER refuse_cursors BEFORE INSERT ON happyview_backfill_cursors \
         BEGIN SELECT RAISE(ABORT, 'cursor writes refused'); END",
    )
    .execute(&state.db)
    .await
    .expect("create trigger");
    mount_relay_page(&mock, POST, None, &["did:plc:a"], None).await;
    mount_plc(&mock).await;
    forbid_other_record_fetches(&mock).await;

    let job_id = create_backfill_job(&jobs(&state), Some(POST), &[])
        .await
        .expect("create job");
    run_to_end(&state, &job_id, DEFAULT_DISCOVERY_WINDOW).await;

    let (status, error): (String, Option<String>) =
        crate::db::query_as("SELECT status, error FROM happyview_backfill_jobs WHERE id = ?")
            .bind(&job_id)
            .fetch_one(&state.db)
            .await
            .expect("job row");
    assert_eq!(status, "failed");
    let error = error.expect("a failed job says why");
    assert!(error.contains("cursor writes refused"), "{error}");
}

/// A collection with a record lexicon the catalog does not index is not
/// tracked, so a job naming it fails and says so.
#[tokio::test]
async fn a_job_for_an_unindexed_collection_fails_naming_why() {
    let mock = MockServer::start().await;
    let state = pipeline_state(&mock, &[]).await;
    state
        .lexicons
        .upsert_unindexed(record_lexicon(POST).1)
        .await;
    track_collections(&state).await;
    forbid_other_record_fetches(&mock).await;

    let job_id = create_backfill_job(&jobs(&state), Some(POST), &[])
        .await
        .expect("create job");
    run_to_end(&state, &job_id, DEFAULT_DISCOVERY_WINDOW).await;

    let (status, error): (String, Option<String>) =
        crate::db::query_as("SELECT status, error FROM happyview_backfill_jobs WHERE id = ?")
            .bind(&job_id)
            .fetch_one(&state.db)
            .await
            .expect("job row");
    assert_eq!(status, "failed");
    assert_eq!(
        error.as_deref(),
        Some(format!("no indexed record lexicon for collection '{POST}'").as_str())
    );
}

/// The same for a discovery that cannot read where it left off.
#[tokio::test]
async fn a_discovery_that_cannot_read_its_cursors_fails_the_job() {
    let mock = MockServer::start().await;
    let state = pipeline_state(&mock, &[POST]).await;
    crate::db::query("DROP TABLE happyview_backfill_cursors")
        .execute(&state.db)
        .await
        .expect("drop cursors");
    forbid_other_record_fetches(&mock).await;

    let job_id = create_backfill_job(&jobs(&state), Some(POST), &[])
        .await
        .expect("create job");
    run_to_end(&state, &job_id, DEFAULT_DISCOVERY_WINDOW).await;

    let job = job_row(&state, &job_id).await;
    assert_eq!((job.status.as_str(), job.discovery_complete), ("failed", 0));
}

/// A unit resolved from the DID cache sends no request, so it must leave
/// the PLC directory's rate-limit cooldown exactly as it found it.
#[tokio::test]
async fn a_cache_hit_leaves_the_plc_cooldown_in_force() {
    let mock = MockServer::start().await;
    let state = pipeline_state(&mock, &[POST, LIKE]).await;
    let reset = chrono::Utc::now().timestamp() + 60;
    Mock::given(method("GET"))
        .and(path("/did:plc:y"))
        .respond_with(
            ResponseTemplate::new(429).insert_header("ratelimit-reset", reset.to_string()),
        )
        .mount(&mock)
        .await;
    seed_job(
        &state,
        "cooldown",
        None,
        "network",
        "resolving_and_fetching",
        2,
        true,
    )
    .await;
    for (collection, did) in [
        (POST, "did:plc:x"),
        (LIKE, "did:plc:x"),
        (POST, "did:plc:y"),
    ] {
        seed_unit(&state, "cooldown", collection, did, None).await;
    }
    let (tx, _rx) = mpsc::channel(16);
    let ctx = ResolverContext {
        state: jobs(&state),
        queue: bounded_queue("cooldown"),
        resolved: Arc::new(AtomicI32::new(0)),
        cancelled: Arc::new(AtomicBool::new(false)),
        recorder: Arc::new(
            happyview_source_jetstream::backfill::errors::ErrorRecorder::new(
                &jobs(&state),
                "cooldown",
            )
            .await,
        ),
        concurrency: 1,
        tx,
        plc: Arc::new(happyview_source_jetstream::backfill::pacer::HostPacer::shared(1)),
    };
    let mut run = ResolverRun {
        cooldowns: HostCooldowns::new(),
        deferred: DeferredQueue::new(),
        deferred_units: HashSet::new(),
        recorded: HashSet::new(),
        resolved_dids: ResolvedDids::default(),
        max_attempts: 3,
        attempted: 0,
        next_cancel_check: i32::MAX,
    };
    run.resolved_dids.insert("did:plc:x", &mock.uri());
    let host = profile::did_doc_host(&state.config.plc_url, "did:plc:y");

    let limited =
        profile::resolve_pds_endpoint_once(&state.http, &state.config.plc_url, "did:plc:y").await;
    let y = WorkUnit::new("did:plc:y".to_string(), POST.to_string());
    assert!(handle_resolution(&ctx, &mut run, y, limited, 1).await);
    let gate = run
        .cooldowns
        .eligible_at(&host)
        .expect("PLC is cooling down");
    assert!(gate > std::time::Instant::now() + Duration::from_secs(30));

    // A cache hit while scanning a page...
    let x_post = WorkUnit::new("did:plc:x".to_string(), POST.to_string());
    assert!(on_cached(&ctx, &mut run, x_post, mock.uri()).await);
    // ...and one while draining deferred retries.
    let x_like = WorkUnit::new("did:plc:x".to_string(), LIKE.to_string());
    let item = DeferredItem {
        payload: x_like,
        host: host.clone(),
        attempts: 1,
        eligible_at: std::time::Instant::now(),
    };
    assert!(retry_deferred_resolution(&ctx, &mut run, item).await);

    assert_eq!(run.cooldowns.eligible_at(&host), Some(gate));
    assert_eq!(run.cooldowns.consecutive_failures(&host), 1);
    assert_eq!(ctx.resolved.load(Ordering::Relaxed), 2);
}

/// A unit whose completion could not be committed is still queued when the
/// run ends. The job is paused with that work left, never completed.
#[tokio::test]
async fn a_run_that_leaves_units_queued_pauses_rather_than_completes() {
    let mock = MockServer::start().await;
    let state = pipeline_state(&mock, &[POST]).await;
    crate::db::query(
        "CREATE TRIGGER refuse_unit_deletes BEFORE DELETE ON happyview_backfill_queue \
         BEGIN SELECT RAISE(ABORT, 'unit deletes refused'); END",
    )
    .execute(&state.db)
    .await
    .expect("create trigger");
    mount_plc(&mock).await;
    mount_records(&mock, "did:plc:stuck", POST, 1).await;
    forbid_other_record_fetches(&mock).await;

    let job_id = create_backfill_job(&jobs(&state), Some(POST), &["did:plc:stuck".to_string()])
        .await
        .expect("create job");
    run_to_end(&state, &job_id, DEFAULT_DISCOVERY_WINDOW).await;

    let job = job_row(&state, &job_id).await;
    assert_eq!(job.status, "paused");
    assert_eq!(
        count_for_job(&state, "happyview_backfill_queue", &job_id).await,
        1
    );
    let (error,): (Option<String>,) =
        crate::db::query_as("SELECT error FROM happyview_backfill_jobs WHERE id = ?")
            .bind(&job_id)
            .fetch_one(&state.db)
            .await
            .expect("job error");
    assert_eq!(
        error.as_deref(),
        Some("paused: 1 units could not be completed; resume to retry")
    );
    let (logged,): (i64,) = crate::db::query_as(
        "SELECT COUNT(*) FROM happyview_event_logs WHERE event_type = 'backfill.units_left' AND subject = ?",
    )
    .bind(POST)
    .fetch_one(&state.db)
    .await
    .expect("count events");
    assert_eq!(logged, 1);
}

/// A relay rate limit can ask for a two-minute wait; a pause must not have
/// to sit it out.
#[tokio::test]
async fn a_pause_interrupts_a_relay_rate_limit_wait() {
    let mock = MockServer::start().await;
    let state = pipeline_state(&mock, &[POST]).await;
    Mock::given(method("GET"))
        .and(path("/xrpc/com.atproto.sync.listReposByCollection"))
        .respond_with(ResponseTemplate::new(429).insert_header("retry-after", "120"))
        .mount(&mock)
        .await;

    let job_id = create_backfill_job(&jobs(&state), Some(POST), &[])
        .await
        .expect("create job");
    let pauser = {
        let state = state.clone();
        let job_id = job_id.clone();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(300)).await;
            request_pause(&jobs(&state), &job_id).await;
        })
    };
    tokio::time::timeout(
        Duration::from_secs(20),
        run_backfill_job_with(jobs(&state), job_id.clone(), DEFAULT_DISCOVERY_WINDOW),
    )
    .await
    .expect("the pause should not wait out the rate limit");
    pauser.await.expect("pauser");

    let job = job_row(&state, &job_id).await;
    assert_eq!((job.status.as_str(), job.discovery_complete), ("paused", 0));
}

#[tokio::test]
async fn an_account_job_fetches_every_collection_for_its_account() {
    let mock = MockServer::start().await;
    let state = pipeline_state(&mock, &[POST, LIKE]).await;
    mount_plc(&mock).await;
    mount_records(&mock, "did:plc:t1", POST, 1).await;
    mount_records(&mock, "did:plc:t1", LIKE, 2).await;
    forbid_other_record_fetches(&mock).await;

    let job_id = create_backfill_job(&jobs(&state), None, &["did:plc:t1".to_string()])
        .await
        .expect("create job");
    run_to_end(&state, &job_id, DEFAULT_DISCOVERY_WINDOW).await;

    let job = job_row(&state, &job_id).await;
    assert_eq!(
        (
            job.status.as_str(),
            job.total_repos,
            job.processed_repos,
            job.total_records
        ),
        ("completed", 1, 1, 3)
    );
    assert_eq!(
        count_for_job(&state, "happyview_backfill_queue", &job_id).await,
        0
    );
    let (collection,): (String,) = crate::db::query_as(
        "SELECT collection FROM happyview_backfill_completions WHERE job_id = ?",
    )
    .bind(&job_id)
    .fetch_one(&state.db)
    .await
    .expect("completion row");
    assert_eq!(collection, "");
}

#[tokio::test]
async fn a_pre_upgrade_job_past_discovery_finishes_on_its_existing_rows() {
    let mock = MockServer::start().await;
    let state = pipeline_state(&mock, &[POST]).await;
    let pds = mock.uri();
    seed_job(
        &state,
        "legacy-fetching",
        Some(POST),
        "network",
        "resolving_and_fetching",
        1,
        true,
    )
    .await;
    crate::db::query(
        "UPDATE happyview_backfill_jobs SET total_records = 5 WHERE id = 'legacy-fetching'",
    )
    .execute(&state.db)
    .await
    .expect("seed records");
    seed_legacy_repo(&state, "legacy-fetching", "did:plc:x", None, "pending").await;
    seed_legacy_repo(
        &state,
        "legacy-fetching",
        "did:plc:y",
        Some(&pds),
        "pending",
    )
    .await;
    seed_legacy_repo(
        &state,
        "legacy-fetching",
        "did:plc:z",
        Some(&pds),
        "completed",
    )
    .await;
    mount_plc(&mock).await;
    mount_records(&mock, "did:plc:x", POST, 1).await;
    mount_records(&mock, "did:plc:y", POST, 1).await;
    forbid_other_record_fetches(&mock).await;

    run_to_end(&state, "legacy-fetching", DEFAULT_DISCOVERY_WINDOW).await;

    let rows: Vec<(String, String, i32)> = crate::db::query_as(
        "SELECT did, status, records_fetched FROM happyview_backfill_repos WHERE job_id = 'legacy-fetching' ORDER BY did",
    )
    .fetch_all(&state.db)
    .await
    .expect("legacy rows");
    assert_eq!(
        rows,
        vec![
            ("did:plc:x".to_string(), "completed".to_string(), 1),
            ("did:plc:y".to_string(), "completed".to_string(), 1),
            ("did:plc:z".to_string(), "completed".to_string(), 0),
        ]
    );
    let job = job_row(&state, "legacy-fetching").await;
    assert_eq!(
        (
            job.status.as_str(),
            job.resolved_repos,
            job.processed_repos,
            job.total_records,
            job.queue_version
        ),
        ("completed", 3, 3, 7, 1)
    );
    assert_eq!(
        count_for_job(&state, "happyview_backfill_queue", "legacy-fetching").await,
        0
    );
}

/// Several repos on one PDS fetch concurrently. Each fetch writes its
/// pages in transactions, so a fetch the job stopped polling mid-page
/// would hold the (here, only) connection while the job waited on it.
#[tokio::test]
async fn a_pre_upgrade_job_in_the_fetching_stage_finishes_its_rows() {
    let mock = MockServer::start().await;
    let state = pipeline_state(&mock, &[POST]).await;
    let pds = mock.uri();
    seed_job(
        &state,
        "legacy-fetch-stage",
        Some(POST),
        "network",
        "fetching_records",
        1,
        true,
    )
    .await;
    for did in ["did:plc:f1", "did:plc:f2", "did:plc:f3"] {
        seed_legacy_repo(&state, "legacy-fetch-stage", did, Some(&pds), "pending").await;
        mount_records(&mock, did, POST, 2).await;
    }
    forbid_other_record_fetches(&mock).await;

    run_to_end(&state, "legacy-fetch-stage", DEFAULT_DISCOVERY_WINDOW).await;

    let job = job_row(&state, "legacy-fetch-stage").await;
    assert_eq!(
        (job.status.as_str(), job.processed_repos, job.total_records),
        ("completed", 3, 6)
    );
    let (completed,): (i64,) = crate::db::query_as(
        "SELECT COUNT(*) FROM happyview_backfill_repos WHERE job_id = 'legacy-fetch-stage' AND status = 'completed'",
    )
    .fetch_one(&state.db)
    .await
    .expect("count completed");
    assert_eq!(completed, 3);
}

async fn assert_a_discovering_legacy_job_restarts(
    state: &AppState,
    mock: &MockServer,
    job_id: &str,
    [p, q, r]: [&str; 3],
) {
    seed_job(
        state,
        job_id,
        Some(POST),
        "network",
        "discovering_repos",
        1,
        true,
    )
    .await;
    seed_legacy_repo(state, job_id, p, None, "pending").await;
    seed_legacy_repo(state, job_id, q, None, "pending").await;
    mount_relay_page(mock, POST, None, &[q, r], None).await;
    mount_plc(mock).await;
    mount_records(mock, q, POST, 1).await;
    mount_records(mock, r, POST, 1).await;
    // `p` was only in the discarded partial list.
    forbid_other_record_fetches(mock).await;

    run_to_end(state, job_id, DEFAULT_DISCOVERY_WINDOW).await;

    assert_eq!(
        count_for_job(state, "happyview_backfill_repos", job_id).await,
        0
    );
    let job = job_row(state, job_id).await;
    assert_eq!(
        (
            job.status.as_str(),
            job.total_repos,
            job.processed_repos,
            job.queue_version,
            job.discovery_complete
        ),
        ("completed", 2, 2, 2, 1)
    );
    assert_eq!(
        count_for_job(state, "happyview_backfill_queue", job_id).await,
        0
    );
}

#[tokio::test]
async fn a_pre_upgrade_job_still_discovering_restarts_on_the_bounded_queue() {
    let mock = MockServer::start().await;
    let state = pipeline_state(&mock, &[POST]).await;
    assert_a_discovering_legacy_job_restarts(
        &state,
        &mock,
        "legacy-discovering",
        ["did:plc:p", "did:plc:q", "did:plc:r"],
    )
    .await;
}

/// Completes `RECENT_COMPLETIONS_PER_JOB + COMPLETIONS_TRIM_EVERY + 5`
/// units. Completing a unit never trims (R10); the scheduled trim runs on
/// the job's every `COMPLETIONS_TRIM_EVERY`th completion only.
async fn assert_the_completion_log_is_trimmed(state: &AppState, job_id: &str) {
    seed_job(
        state,
        job_id,
        Some(POST),
        "network",
        "resolving_and_fetching",
        2,
        true,
    )
    .await;
    let queue = bounded_queue(job_id);
    let total = RECENT_COMPLETIONS_PER_JOB + i64::from(COMPLETIONS_TRIM_EVERY) + 5;
    for i in 0..total {
        let unit = WorkUnit::new(format!("did:plc:{i:05}"), POST.to_string());
        complete_unit(&jobs(state), &queue, &unit, "https://pds.test", 1)
            .await
            .expect("complete unit");
    }
    assert_eq!(
        count_for_job(state, "happyview_backfill_completions", job_id).await,
        total,
        "completing a unit does not trim"
    );

    trim_completions_on_schedule(&jobs(state), &queue, COMPLETIONS_TRIM_EVERY + 1).await;
    assert_eq!(
        count_for_job(state, "happyview_backfill_completions", job_id).await,
        total,
        "off schedule, nothing is trimmed"
    );

    trim_completions_on_schedule(&jobs(state), &queue, COMPLETIONS_TRIM_EVERY * 11).await;
    assert_eq!(
        count_for_job(state, "happyview_backfill_completions", job_id).await,
        RECENT_COMPLETIONS_PER_JOB
    );
    let sql = adapt_sql(
        "SELECT did FROM happyview_backfill_completions WHERE job_id = ? ORDER BY id LIMIT 1",
        state.db_backend,
    );
    let (oldest,): (String,) = crate::db::query_as(&sql)
        .bind(job_id)
        .fetch_one(&state.db)
        .await
        .expect("oldest kept");
    assert_eq!(
        oldest,
        format!("did:plc:{:05}", total - RECENT_COMPLETIONS_PER_JOB)
    );
    let job = job_row(state, job_id).await;
    assert_eq!(
        (i64::from(job.processed_repos), i64::from(job.total_records)),
        (total, total)
    );
}

#[tokio::test]
async fn the_completion_log_keeps_only_the_most_recent_units() {
    let state = migrated_state().await;
    assert_the_completion_log_is_trimmed(&state, "log-job").await;
}

/// Every SQL increment of a job counter holds at `i32::MAX` rather than
/// failing (Postgres) or leaving a value no reader can decode (SQLite).
async fn assert_job_counters_saturate(state: &AppState, job_id: &str) {
    seed_job(
        state,
        job_id,
        Some(POST),
        "network",
        "resolving_and_fetching",
        2,
        true,
    )
    .await;
    let sql = adapt_sql(
        "UPDATE happyview_backfill_jobs SET total_repos = ?, resolved_repos = ?, processed_repos = ?, total_records = ? WHERE id = ?",
        state.db_backend,
    );
    crate::db::query(&sql)
        .bind(i32::MAX - 1)
        .bind(i32::MAX)
        .bind(i32::MAX - 1)
        .bind(i32::MAX - 3)
        .bind(job_id)
        .execute(&state.db)
        .await
        .expect("seed counters");
    let queue = bounded_queue(job_id);
    let unit = WorkUnit::new(format!("did:plc:sat{job_id}"), POST.to_string());
    seed_unit(state, job_id, POST, &unit.did, None).await;

    enqueue_discovered_page(
        &jobs(state),
        job_id,
        POST,
        &[format!("did:plc:more{job_id}")],
        None,
    )
    .await
    .expect("enqueue");
    mark_resolved(&jobs(state), &queue, &unit, "https://pds.test")
        .await
        .expect("mark resolved");
    complete_unit(&jobs(state), &queue, &unit, "https://pds.test", 10)
        .await
        .expect("complete unit");

    let job = job_row(state, job_id).await;
    assert_eq!(
        (
            job.total_repos,
            job.resolved_repos,
            job.processed_repos,
            job.total_records
        ),
        (i32::MAX, i32::MAX, i32::MAX, i32::MAX)
    );
}

#[tokio::test]
async fn job_counters_saturate_instead_of_overflowing() {
    let state = migrated_state().await;
    assert_job_counters_saturate(&state, "sat-job").await;
}

#[tokio::test]
async fn job_counters_saturate_instead_of_overflowing_on_postgres() {
    let Some(state) = crate::test_support::test_state_from_env().await else {
        crate::test_support::unavailable(crate::test_support::NO_DATABASE);
        return;
    };
    let job_id = format!("sat-{}", Uuid::new_v4().simple());
    assert_job_counters_saturate(&state, &job_id).await;
    delete_postgres_job(&state, &job_id, &[]).await;
}

#[test]
fn in_memory_counters_saturate() {
    let counter = AtomicI32::new(i32::MAX - 1);
    assert_eq!(saturating_fetch_add(&counter, 5), i32::MAX);
    assert_eq!(saturating_fetch_add(&counter, 1), i32::MAX);
    assert_eq!(counter.load(Ordering::Relaxed), i32::MAX);
}

#[test]
fn completion_failures_trip_only_when_consecutive() {
    let queue = bounded_queue("trip");
    for _ in 1..MAX_CONSECUTIVE_COMPLETION_FAILURES {
        assert!(!queue.record_completion(false));
    }
    assert!(!queue.record_completion(true), "a success resets the run");
    for _ in 1..MAX_CONSECUTIVE_COMPLETION_FAILURES {
        assert!(!queue.record_completion(false));
    }
    assert!(!queue.completions_failing());
    assert!(queue.record_completion(false));
    assert!(queue.completions_failing());
}

/// When every unit completion fails, the job fails after
/// `MAX_CONSECUTIVE_COMPLETION_FAILURES` of them instead of releasing
/// slots for the whole queue.
#[tokio::test]
async fn a_job_whose_completions_keep_failing_fails() {
    let mock = MockServer::start().await;
    let state = pipeline_state(&mock, &[POST]).await;
    crate::db::query(
        "CREATE TRIGGER refuse_unit_deletes BEFORE DELETE ON happyview_backfill_queue \
         BEGIN SELECT RAISE(ABORT, 'unit deletes refused'); END",
    )
    .execute(&state.db)
    .await
    .expect("create trigger");
    mount_plc(&mock).await;
    Mock::given(method("GET"))
        .and(path("/xrpc/com.atproto.repo.listRecords"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({"records": []})))
        .mount(&mock)
        .await;

    let dids: Vec<String> = (0..200).map(|i| format!("did:plc:stuck{i:03}")).collect();
    let job_id = create_backfill_job(&jobs(&state), Some(POST), &dids)
        .await
        .expect("create job");
    run_to_end(&state, &job_id, DEFAULT_DISCOVERY_WINDOW).await;

    let (status, error): (String, Option<String>) =
        crate::db::query_as("SELECT status, error FROM happyview_backfill_jobs WHERE id = ?")
            .bind(&job_id)
            .fetch_one(&state.db)
            .await
            .expect("job row");
    assert_eq!(status, "failed");
    assert_eq!(
        error.as_deref(),
        Some(
            "stopped after 20 unit completions in a row failed to commit; \
             see the backfill.write_failed events for the cause"
        )
    );
    let (attempts,): (i64,) = crate::db::query_as(
        "SELECT COUNT(*) FROM happyview_event_logs WHERE event_type = 'backfill.write_failed' \
         AND json_extract(detail, '$.write') = 'complete_unit'",
    )
    .fetch_one(&state.db)
    .await
    .expect("count failures");
    assert!(
        (i64::from(MAX_CONSECUTIVE_COMPLETION_FAILURES)..100).contains(&attempts),
        "the run stops soon after the limit, not at the end of the queue: {attempts}"
    );
}

// -----------------------------------------------------------------------
// Bounded queue on Postgres
// -----------------------------------------------------------------------

/// A Postgres state whose relay, PLC and PDS are `mock`, with POST in the
/// registry. Jobs name their collection, so no lexicon row is needed.
async fn postgres_pipeline_state(mock: &MockServer) -> Option<AppState> {
    let mut state = crate::test_support::test_state_from_env().await?;
    state.config.relay_url = mock.uri();
    state.config.plc_url = mock.uri();
    state.lexicons.upsert(record_lexicon(POST).1).await;
    track_collections(&state).await;
    Some(state)
}

async fn delete_postgres_job(state: &AppState, job_id: &str, dids: &[&str]) {
    for did in dids {
        let sql = adapt_sql(
            "DELETE FROM happyview_records WHERE did = ?",
            state.db_backend,
        );
        crate::db::query(&sql)
            .bind(*did)
            .execute(&state.db)
            .await
            .expect("delete records");
    }
    let sql = adapt_sql(
        "DELETE FROM happyview_backfill_jobs WHERE id = ?",
        state.db_backend,
    );
    crate::db::query(&sql)
        .bind(job_id)
        .execute(&state.db)
        .await
        .expect("delete job");
}

#[tokio::test]
async fn a_network_job_runs_on_the_bounded_queue_on_postgres() {
    let mock = MockServer::start().await;
    let Some(state) = postgres_pipeline_state(&mock).await else {
        crate::test_support::unavailable(crate::test_support::NO_DATABASE);
        return;
    };
    let tag = Uuid::new_v4().simple().to_string();
    let a = format!("did:plc:a{tag}");
    let b = format!("did:plc:b{tag}");
    let c = format!("did:plc:c{tag}");
    mount_relay_page(&mock, POST, None, &[&a, &b], Some("c1")).await;
    mount_relay_page(&mock, POST, Some("c1"), &[&c], None).await;
    mount_plc(&mock).await;
    mount_records(&mock, &a, POST, 1).await;
    mount_records(&mock, &b, POST, 2).await;
    mount_records(&mock, &c, POST, 1).await;
    forbid_other_record_fetches(&mock).await;

    let job_id = create_backfill_job(&jobs(&state), Some(POST), &[])
        .await
        .expect("create job");
    run_to_end(&state, &job_id, 2).await;

    let job = job_row(&state, &job_id).await;
    assert_eq!(
        (
            job.status.as_str(),
            job.total_repos,
            job.resolved_repos,
            job.processed_repos,
            job.total_records,
            job.discovery_complete
        ),
        ("completed", 3, 3, 3, 4, 1)
    );
    assert_eq!(
        count_for_job(&state, "happyview_backfill_queue", &job_id).await,
        0
    );
    assert_eq!(
        count_for_job(&state, "happyview_backfill_completions", &job_id).await,
        3
    );
    let sql = adapt_sql(
        "SELECT repos, completed_repos, records FROM happyview_backfill_pds_stats WHERE job_id = ?",
        state.db_backend,
    );
    let stats: (i64, i64, i64) = crate::db::query_as(&sql)
        .bind(&job_id)
        .fetch_one(&state.db)
        .await
        .expect("pds stats");
    assert_eq!(stats, (3, 3, 4));
    let sql = adapt_sql(
        "SELECT relay_cursor, done FROM happyview_backfill_cursors WHERE job_id = ?",
        state.db_backend,
    );
    let cursor: (Option<String>, i32) = crate::db::query_as(&sql)
        .bind(&job_id)
        .fetch_one(&state.db)
        .await
        .expect("cursor row");
    assert_eq!(cursor, (None, 1));

    delete_postgres_job(&state, &job_id, &[&a, &b, &c]).await;
}

#[tokio::test]
async fn a_pre_upgrade_job_still_discovering_restarts_on_postgres() {
    let mock = MockServer::start().await;
    let Some(state) = postgres_pipeline_state(&mock).await else {
        crate::test_support::unavailable(crate::test_support::NO_DATABASE);
        return;
    };
    let tag = Uuid::new_v4().simple().to_string();
    let job_id = format!("legacy-{tag}");
    let dids = [
        format!("did:plc:p{tag}"),
        format!("did:plc:q{tag}"),
        format!("did:plc:r{tag}"),
    ];
    let [p, q, r] = [&dids[0], &dids[1], &dids[2]].map(String::as_str);
    assert_a_discovering_legacy_job_restarts(&state, &mock, &job_id, [p, q, r]).await;
    delete_postgres_job(&state, &job_id, &[p, q, r]).await;
}

#[tokio::test]
async fn the_completion_log_is_trimmed_on_postgres() {
    let Some(state) = crate::test_support::test_state_from_env().await else {
        crate::test_support::unavailable(crate::test_support::NO_DATABASE);
        return;
    };
    let job_id = format!("log-{}", Uuid::new_v4().simple());
    assert_the_completion_log_is_trimmed(&state, &job_id).await;
    delete_postgres_job(&state, &job_id, &[]).await;
}

/// Resolves `did:` entries to themselves and `<name>.test` handles to
/// `did:plc:<name>`; anything else fails.
fn fake_resolve(input: String) -> std::future::Ready<Result<String, AdminError>> {
    let result = if input.starts_with("did:") {
        Ok(input)
    } else if let Some(name) = input.trim_start_matches('@').strip_suffix(".test") {
        Ok(format!("did:plc:{name}"))
    } else {
        Err(AdminError::BadRequest(format!(
            "could not resolve handle {input}"
        )))
    };
    std::future::ready(result)
}

#[tokio::test]
async fn accounts_are_resolved_and_deduplicated_in_order() {
    let dids = resolve_backfill_accounts(
        vec![
            " did:plc:bob ".into(),
            "alice.test".into(),
            "did:plc:alice".into(),
            "did:plc:bob".into(),
            "".into(),
        ],
        fake_resolve,
    )
    .await
    .expect("resolve accounts");

    assert_eq!(
        dids,
        vec!["did:plc:bob".to_string(), "did:plc:alice".to_string()]
    );
}

#[tokio::test]
async fn blank_only_dids_are_refused() {
    let result = resolve_backfill_accounts(vec!["  ".into(), "".into()], fake_resolve).await;
    assert!(
        matches!(result, Err(AdminError::BadRequest(_))),
        "got {result:?}"
    );
}

/// `create_backfill` appends `did` to the `dids` list, so a blank `did`
/// on its own arrives as a single blank entry.
#[tokio::test]
async fn a_blank_did_alone_is_refused() {
    let result = resolve_backfill_accounts(vec!["".into()], fake_resolve).await;
    assert!(
        matches!(result, Err(AdminError::BadRequest(_))),
        "got {result:?}"
    );
}

#[tokio::test]
async fn no_accounts_resolves_to_no_dids() {
    let dids = resolve_backfill_accounts(Vec::new(), fake_resolve)
        .await
        .expect("empty list is a network backfill");
    assert!(dids.is_empty());
}

#[tokio::test]
async fn any_unresolvable_account_fails_the_request_naming_each_one() {
    let err = resolve_backfill_accounts(
        vec![
            "alice.test".into(),
            "nope.example".into(),
            "also-bad.example".into(),
        ],
        fake_resolve,
    )
    .await
    .expect_err("should refuse");

    let AdminError::BadRequest(msg) = err else {
        panic!("expected BadRequest, got {err:?}");
    };
    assert!(msg.contains("nope.example"), "{msg}");
    assert!(msg.contains("also-bad.example"), "{msg}");
}

#[tokio::test]
async fn more_than_the_account_cap_is_refused_before_resolving() {
    let inputs: Vec<String> = (0..=MAX_BACKFILL_ACCOUNTS)
        .map(|i| format!("did:plc:a{i}"))
        .collect();
    let calls = std::sync::atomic::AtomicUsize::new(0);

    let result = resolve_backfill_accounts(inputs, |input| {
        calls.fetch_add(1, Ordering::Relaxed);
        fake_resolve(input)
    })
    .await;

    assert!(matches!(result, Err(AdminError::BadRequest(_))));
    assert_eq!(calls.load(Ordering::Relaxed), 0);
}

#[tokio::test]
async fn a_multi_account_job_is_seeded_and_skips_discovery() {
    let state = migrated_state().await;
    let dids = vec!["did:plc:a".to_string(), "did:plc:b".to_string()];

    let job_id = create_backfill_job(&jobs(&state), Some("dummy.collection"), &dids)
        .await
        .expect("create job");

    let (did, scope, stage, total): (Option<String>, String, String, Option<i32>) =
        crate::db::query_as(
            "SELECT did, scope, stage, total_repos FROM happyview_backfill_jobs WHERE id = ?",
        )
        .bind(&job_id)
        .fetch_one(&state.db)
        .await
        .expect("job row");
    assert_eq!(did, None);
    assert_eq!(scope, "dids");
    assert_eq!(stage, "resolving_pds");
    assert_eq!(total, Some(2));

    let repos: Vec<(String,)> = crate::db::query_as(
        "SELECT did FROM happyview_backfill_queue WHERE job_id = ? AND collection = '' ORDER BY did",
    )
    .bind(&job_id)
    .fetch_all(&state.db)
    .await
    .expect("repo rows");
    assert_eq!(repos.into_iter().map(|(d,)| d).collect::<Vec<_>>(), dids);
}

#[tokio::test]
async fn a_single_account_job_records_its_did() {
    let state = migrated_state().await;

    let job_id = create_backfill_job(&jobs(&state), None, &["did:plc:solo".to_string()])
        .await
        .expect("create job");

    let (did, scope): (Option<String>, String) =
        crate::db::query_as("SELECT did, scope FROM happyview_backfill_jobs WHERE id = ?")
            .bind(&job_id)
            .fetch_one(&state.db)
            .await
            .expect("job row");
    assert_eq!(did.as_deref(), Some("did:plc:solo"));
    assert_eq!(scope, "dids");
}

#[tokio::test]
async fn a_job_without_accounts_discovers_across_the_network() {
    let state = migrated_state().await;

    let job_id = create_backfill_job(&jobs(&state), Some("dummy.collection"), &[])
        .await
        .expect("create job");

    let (did, scope, stage, queue_version, discovery_complete): (
        Option<String>,
        String,
        String,
        i32,
        i32,
    ) = crate::db::query_as(
        "SELECT did, scope, stage, queue_version, discovery_complete FROM happyview_backfill_jobs WHERE id = ?",
    )
    .bind(&job_id)
    .fetch_one(&state.db)
    .await
    .expect("job row");
    assert_eq!(did, None);
    assert_eq!(scope, "network");
    assert_eq!(stage, "pending");
    assert_eq!((queue_version, discovery_complete), (2, 0));
}

#[tokio::test]
async fn the_legacy_did_field_is_merged_into_dids() {
    let state = migrated_state().await;

    let (status, Json(body)) = create_backfill(
        State(jobs(&state)),
        super_auth(&state),
        Json(CreateBackfillBody {
            collection: None,
            did: Some("did:plc:legacy".into()),
            dids: Some(vec!["did:plc:other".into()]),
            source: None,
            relay_cursor: None,
        }),
    )
    .await
    .expect("create backfill");
    assert_eq!(status, StatusCode::CREATED);
    let job_id = body["id"].as_str().expect("id").to_string();

    let (scope,): (String,) =
        crate::db::query_as("SELECT scope FROM happyview_backfill_jobs WHERE id = ?")
            .bind(&job_id)
            .fetch_one(&state.db)
            .await
            .expect("job row");
    assert_eq!(scope, "dids");

    let repos: Vec<(String,)> = crate::db::query_as(
        "SELECT did FROM happyview_backfill_queue WHERE job_id = ? AND collection = '' ORDER BY did",
    )
    .bind(&job_id)
    .fetch_all(&state.db)
    .await
    .expect("repo rows");
    assert_eq!(
        repos.into_iter().map(|(d,)| d).collect::<Vec<_>>(),
        vec!["did:plc:legacy".to_string(), "did:plc:other".to_string()]
    );
}

async fn state_with_job(
    job_id: &str,
    status: &str,
    stage: &str,
    error_counts: Option<&str>,
) -> AppState {
    let pool = memory_pool().await;
    crate::db::query(
        "CREATE TABLE happyview_backfill_jobs (
            id TEXT PRIMARY KEY,
            status TEXT NOT NULL,
            stage TEXT NOT NULL,
            total_repos INTEGER,
            resolved_repos INTEGER,
            processed_repos INTEGER,
            total_records INTEGER,
            error_counts TEXT,
            discovery_complete INTEGER NOT NULL DEFAULT 1
        )",
    )
    .execute(&pool)
    .await
    .unwrap_or_else(|e| panic!("create happyview_backfill_jobs table: {e}"));

    crate::db::query(
        "INSERT INTO happyview_backfill_jobs \
         (id, status, stage, total_repos, resolved_repos, processed_repos, total_records, error_counts) \
         VALUES (?, ?, ?, ?, ?, ?, ?, ?)",
    )
    .bind(job_id)
    .bind(status)
    .bind(stage)
    .bind(10i32)
    .bind(4i32)
    .bind(2i32)
    .bind(50i32)
    .bind(error_counts)
    .execute(&pool)
    .await
    .unwrap_or_else(|e| panic!("insert backfill job: {e}"));

    test_state_with_pool(pool)
}

#[tokio::test]
async fn snapshot_reflects_current_row() {
    let state = state_with_job(
        "job-1",
        "running",
        "resolving_and_fetching",
        Some(r#"{"dns_failure":2}"#),
    )
    .await;

    let event = build_job_snapshot(&jobs(&state), "job-1")
        .await
        .expect("snapshot for existing job");

    match event {
        happyview_source_jetstream::backfill::types::BackfillEvent::JobSnapshot {
            job_id,
            status,
            stage,
            total_repos,
            resolved_repos,
            processed_repos,
            total_records,
            error_counts,
            discovery_complete,
        } => {
            assert_eq!(job_id, "job-1");
            assert_eq!(status, "running");
            assert_eq!(stage, "resolving_and_fetching");
            assert_eq!(total_repos, Some(10));
            assert_eq!(resolved_repos, Some(4));
            assert_eq!(processed_repos, Some(2));
            assert_eq!(total_records, Some(50));
            assert_eq!(error_counts, serde_json::json!({"dns_failure": 2}));
            assert!(discovery_complete);
        }
        other => panic!("expected JobSnapshot, got {other:?}"),
    }
}

#[tokio::test]
async fn snapshot_defaults_error_counts_when_null() {
    let state = state_with_job("job-2", "completed", "completed", None).await;

    let event = build_job_snapshot(&jobs(&state), "job-2")
        .await
        .expect("snapshot for existing job");

    match event {
        happyview_source_jetstream::backfill::types::BackfillEvent::JobSnapshot {
            error_counts,
            ..
        } => {
            assert_eq!(error_counts, serde_json::json!({}));
        }
        other => panic!("expected JobSnapshot, got {other:?}"),
    }
}

#[tokio::test]
async fn snapshot_is_none_for_unknown_job() {
    let state = state_with_job("job-3", "running", "discovering_repos", None).await;

    assert!(
        build_job_snapshot(&jobs(&state), "does-not-exist")
            .await
            .is_none()
    );
}

// -----------------------------------------------------------------------
// Detail endpoints
// -----------------------------------------------------------------------

async fn seed_completion(state: &AppState, job_id: &str, did: &str, records: i32) {
    let sql = adapt_sql(
        "INSERT INTO happyview_backfill_completions (job_id, did, collection, pds_endpoint, records_fetched) \
         VALUES (?, ?, 'app.test.post', 'https://pds.test', ?)",
        state.db_backend,
    );
    crate::db::query(&sql)
        .bind(job_id)
        .bind(did)
        .bind(records)
        .execute(&state.db)
        .await
        .expect("seed completion");
}

async fn seed_pds_stats(state: &AppState, job_id: &str, pds: &str, repos: i64) {
    let sql = adapt_sql(
        "INSERT INTO happyview_backfill_pds_stats (job_id, pds_endpoint, repos) VALUES (?, ?, ?)",
        state.db_backend,
    );
    crate::db::query(&sql)
        .bind(job_id)
        .bind(pds)
        .bind(repos)
        .execute(&state.db)
        .await
        .expect("seed pds stats");
}

async fn seed_cursor(state: &AppState, job_id: &str) {
    let sql = adapt_sql(
        "INSERT INTO happyview_backfill_cursors (job_id, collection, relay_cursor, done) VALUES (?, 'app.test.post', NULL, 1)",
        state.db_backend,
    );
    crate::db::query(&sql)
        .bind(job_id)
        .execute(&state.db)
        .await
        .expect("seed cursor");
}

/// Give a seeded job its final status and when it got there.
async fn finish_job(state: &AppState, job_id: &str, status: &str, completed_at: &str) {
    let sql = adapt_sql(
        "UPDATE happyview_backfill_jobs SET status = ?, completed_at = ? WHERE id = ?",
        state.db_backend,
    );
    crate::db::query(&sql)
        .bind(status)
        .bind(completed_at)
        .bind(job_id)
        .execute(&state.db)
        .await
        .expect("finish job");
}

/// One row in every per-job table a flush or the retention sweep clears.
async fn seed_every_detail(state: &AppState, job_id: &str) {
    seed_unit(state, job_id, POST, "did:plc:left", None).await;
    seed_cursor(state, job_id).await;
    seed_completion(state, job_id, "did:plc:done", 1).await;
    seed_pds_stats(state, job_id, "https://pds.test", 1).await;
    seed_legacy_repo(state, job_id, "did:plc:legacy", None, "completed").await;
}

const EVERY_DETAIL_TABLE: [&str; 5] = [
    "happyview_backfill_queue",
    "happyview_backfill_cursors",
    "happyview_backfill_completions",
    "happyview_backfill_pds_stats",
    "happyview_backfill_repos",
];

async fn assert_detail_rows(state: &AppState, job_id: &str, expected: i64) {
    for table in EVERY_DETAIL_TABLE {
        assert_eq!(
            count_for_job(state, table, job_id).await,
            expected,
            "{table} rows of {job_id}"
        );
    }
}

fn repos_query(
    phase: Option<&str>,
    cursor: Option<String>,
    limit: i32,
) -> axum::extract::Query<ReposQuery> {
    axum::extract::Query(ReposQuery {
        phase: phase.map(str::to_string),
        cursor,
        limit: Some(limit),
    })
}

fn dids(
    response: &happyview_source_jetstream::backfill::types::BackfillReposResponse,
) -> Vec<&str> {
    response.repos.iter().map(|r| r.did.as_str()).collect()
}

#[tokio::test]
async fn the_job_list_says_which_queue_a_job_is_on() {
    let state = migrated_state().await;
    seed_job(
        &state,
        "bounded",
        Some(POST),
        "network",
        "resolving_and_fetching",
        2,
        false,
    )
    .await;
    seed_job(
        &state,
        "legacy",
        Some(POST),
        "network",
        "completed",
        1,
        true,
    )
    .await;

    let Json(jobs) = backfill_status(State(jobs(&state)), super_auth(&state))
        .await
        .expect("status");
    let job = |id: &str| jobs.iter().find(|j| j.id == id).expect("job listed");
    assert!(!job("bounded").discovery_complete);
    assert_eq!(
        job("bounded").recent_completions_limit,
        Some(RECENT_COMPLETIONS_PER_JOB)
    );
    assert!(job("legacy").discovery_complete);
    assert_eq!(job("legacy").recent_completions_limit, None);
}

#[tokio::test]
async fn a_bounded_job_lists_its_recent_completions_newest_first() {
    let state = migrated_state().await;
    seed_job(
        &state,
        "recent",
        Some(POST),
        "network",
        "resolving_and_fetching",
        2,
        true,
    )
    .await;
    for (did, records) in [("did:plc:1", 1), ("did:plc:2", 2), ("did:plc:3", 3)] {
        seed_completion(&state, "recent", did, records).await;
    }

    let Json(first) = backfill_repos(
        State(jobs(&state)),
        Path("recent".to_string()),
        super_auth(&state),
        repos_query(Some("fetched"), None, 2),
    )
    .await
    .expect("first page");
    assert_eq!(dids(&first), ["did:plc:3", "did:plc:2"]);
    assert!(first.repos.iter().all(|r| r.status == "completed"));
    assert_eq!(first.repos[0].records_fetched, 3);
    assert_eq!(
        first.repos[0].pds_endpoint.as_deref(),
        Some("https://pds.test")
    );

    let Json(rest) = backfill_repos(
        State(jobs(&state)),
        Path("recent".to_string()),
        super_auth(&state),
        repos_query(Some("fetched"), first.cursor.clone(), 2),
    )
    .await
    .expect("second page");
    assert_eq!(dids(&rest), ["did:plc:1"]);
    assert_eq!(rest.cursor, None);
}

#[tokio::test]
async fn a_bounded_job_lists_queued_units_by_collection_then_did() {
    let state = migrated_state().await;
    seed_job(
        &state,
        "queued",
        None,
        "network",
        "resolving_and_fetching",
        2,
        false,
    )
    .await;
    seed_unit(
        &state,
        "queued",
        LIKE,
        "did:plc:b",
        Some("https://pds.test"),
    )
    .await;
    seed_unit(&state, "queued", POST, "did:plc:a", None).await;
    seed_unit(
        &state,
        "queued",
        POST,
        "did:plc:c",
        Some("https://pds.test"),
    )
    .await;
    // The same repo under a second collection is a second unit.
    seed_unit(&state, "queued", POST, "did:plc:b", None).await;

    let Json(resolved) = backfill_repos(
        State(jobs(&state)),
        Path("queued".to_string()),
        super_auth(&state),
        repos_query(Some("resolved"), None, 1),
    )
    .await
    .expect("resolved page");
    assert_eq!(dids(&resolved), ["did:plc:b"]);
    let Json(resolved_rest) = backfill_repos(
        State(jobs(&state)),
        Path("queued".to_string()),
        super_auth(&state),
        repos_query(Some("resolved"), resolved.cursor.clone(), 1),
    )
    .await
    .expect("resolved rest");
    assert_eq!(dids(&resolved_rest), ["did:plc:c"]);
    assert_eq!(resolved_rest.cursor, None);

    let mut every = Vec::new();
    let mut cursor = None;
    loop {
        let Json(page) = backfill_repos(
            State(jobs(&state)),
            Path("queued".to_string()),
            super_auth(&state),
            repos_query(Some("discovered"), cursor, 2),
        )
        .await
        .expect("queued page");
        assert!(page.repos.iter().all(|r| r.status == "pending"));
        every.extend(page.repos.into_iter().map(|r| r.did));
        cursor = page.cursor;
        if cursor.is_none() {
            break;
        }
    }
    assert_eq!(every, ["did:plc:b", "did:plc:a", "did:plc:b", "did:plc:c"]);
}

#[tokio::test]
async fn an_account_job_pages_its_queue_with_the_all_collections_unit() {
    let state = migrated_state().await;
    seed_job(
        &state,
        "accounts",
        None,
        "dids",
        "resolving_and_fetching",
        2,
        true,
    )
    .await;
    for did in ["did:plc:x", "did:plc:y"] {
        seed_unit(&state, "accounts", ALL_COLLECTIONS, did, None).await;
    }

    let Json(first) = backfill_repos(
        State(jobs(&state)),
        Path("accounts".to_string()),
        super_auth(&state),
        repos_query(None, None, 1),
    )
    .await
    .expect("first page");
    assert_eq!(dids(&first), ["did:plc:x"]);
    let Json(rest) = backfill_repos(
        State(jobs(&state)),
        Path("accounts".to_string()),
        super_auth(&state),
        repos_query(None, first.cursor.clone(), 1),
    )
    .await
    .expect("second page");
    assert_eq!(dids(&rest), ["did:plc:y"]);
    assert_eq!(rest.cursor, None);
}

#[tokio::test]
async fn a_legacy_job_keeps_listing_its_repo_rows() {
    let state = migrated_state().await;
    seed_job(&state, "old", Some(POST), "network", "completed", 1, true).await;
    seed_legacy_repo(&state, "old", "did:plc:y", None, "pending").await;
    seed_legacy_repo(
        &state,
        "old",
        "did:plc:z",
        Some("https://pds.test"),
        "completed",
    )
    .await;
    let sql = adapt_sql(
        "UPDATE happyview_backfill_repos SET records_fetched = 4 WHERE did = 'did:plc:z'",
        state.db_backend,
    );
    crate::db::query(&sql)
        .execute(&state.db)
        .await
        .expect("set records");

    let Json(fetched) = backfill_repos(
        State(jobs(&state)),
        Path("old".to_string()),
        super_auth(&state),
        repos_query(Some("fetched"), None, 10),
    )
    .await
    .expect("fetched");
    assert_eq!(dids(&fetched), ["did:plc:z"]);
    assert_eq!(fetched.repos[0].records_fetched, 4);

    let Json(first) = backfill_repos(
        State(jobs(&state)),
        Path("old".to_string()),
        super_auth(&state),
        repos_query(None, None, 1),
    )
    .await
    .expect("first");
    assert_eq!(dids(&first), ["did:plc:y"]);
    assert_eq!(
        first.cursor.as_deref(),
        Some("did:plc:y"),
        "a DID cursor, as before"
    );
    let Json(rest) = backfill_repos(
        State(jobs(&state)),
        Path("old".to_string()),
        super_auth(&state),
        repos_query(None, first.cursor.clone(), 1),
    )
    .await
    .expect("rest");
    assert_eq!(dids(&rest), ["did:plc:z"]);

    crate::db::query(&adapt_sql(
        "INSERT INTO happyview_backfill_repos (job_id, did, pds_endpoint, status, records_fetched) \
         VALUES ('old', 'did:plc:w', 'https://pds.test', 'completed', 6)",
        state.db_backend,
    ))
    .execute(&state.db)
    .await
    .expect("seed another repo");
    let Json(summary) = backfill_pds_summary(
        State(jobs(&state)),
        Path("old".to_string()),
        super_auth(&state),
    )
    .await
    .expect("summary");
    let rows: Vec<(&str, i64, i64, i64)> = summary
        .pds_endpoints
        .iter()
        .map(|p| {
            (
                p.pds_endpoint.as_str(),
                p.total_repos,
                p.completed_repos,
                p.total_records,
            )
        })
        .collect();
    assert_eq!(rows, [("https://pds.test", 2, 2, 10)]);
}

#[tokio::test]
async fn a_bounded_job_rejects_a_cursor_it_did_not_issue() {
    let state = migrated_state().await;
    seed_job(
        &state,
        "cursor",
        Some(POST),
        "network",
        "resolving_and_fetching",
        2,
        true,
    )
    .await;
    for phase in [Some("fetched"), Some("resolved"), None] {
        let page = backfill_repos(
            State(jobs(&state)),
            Path("cursor".to_string()),
            super_auth(&state),
            repos_query(phase, Some("did:plc:abc".to_string()), 10),
        )
        .await;
        assert!(
            matches!(page, Err(AdminError::BadRequest(_))),
            "phase {phase:?}"
        );
    }
}

#[tokio::test]
async fn the_pds_summary_reads_the_aggregate_for_a_bounded_job() {
    let state = migrated_state().await;
    seed_job(
        &state,
        "summary",
        Some(POST),
        "network",
        "resolving_and_fetching",
        2,
        true,
    )
    .await;
    let sql = adapt_sql(
        "INSERT INTO happyview_backfill_pds_stats (job_id, pds_endpoint, repos, completed_repos, records, errors) VALUES \
         ('summary', 'https://a.test', 5, 3, 40, 1), ('summary', 'https://b.test', 9, 9, 90, 0), \
         ('summary', 'https://c.test', 1, 1, 5000000000, 0)",
        state.db_backend,
    );
    crate::db::query(&sql)
        .execute(&state.db)
        .await
        .expect("seed stats");

    let Json(summary) = backfill_pds_summary(
        State(jobs(&state)),
        Path("summary".to_string()),
        super_auth(&state),
    )
    .await
    .expect("summary");
    let rows: Vec<(&str, i64, i64, i64)> = summary
        .pds_endpoints
        .iter()
        .map(|p| {
            (
                p.pds_endpoint.as_str(),
                p.total_repos,
                p.completed_repos,
                p.total_records,
            )
        })
        .collect();
    assert_eq!(
        rows,
        [
            ("https://b.test", 9, 9, 90),
            ("https://a.test", 5, 3, 40),
            ("https://c.test", 1, 1, 5_000_000_000),
        ]
    );
}

#[tokio::test]
async fn an_unfinished_bounded_job_refuses_a_flush() {
    let state = migrated_state().await;
    for status in ["running", "pausing", "paused", "cancelling"] {
        seed_job(
            &state,
            status,
            Some(POST),
            "network",
            "resolving_and_fetching",
            2,
            false,
        )
        .await;
        let sql = adapt_sql(
            "UPDATE happyview_backfill_jobs SET status = ? WHERE id = ?",
            state.db_backend,
        );
        crate::db::query(&sql)
            .bind(status)
            .bind(status)
            .execute(&state.db)
            .await
            .expect("set status");
        seed_every_detail(&state, status).await;

        let flushed = flush_backfill_details(
            State(jobs(&state)),
            Path(status.to_string()),
            super_auth(&state),
        )
        .await;

        assert!(matches!(flushed, Err(AdminError::Conflict(_))), "{status}");
        assert_detail_rows(&state, status, 1).await;
    }
}

#[tokio::test]
async fn flushing_a_finished_bounded_job_clears_every_row_it_left() {
    let state = migrated_state().await;
    for status in FINISHED_STATUSES {
        seed_job(
            &state,
            status,
            Some(POST),
            "network",
            "resolving_and_fetching",
            2,
            false,
        )
        .await;
        finish_job(&state, status, status, "2026-01-01T00:00:00+00:00").await;
        seed_every_detail(&state, status).await;

        let flushed = flush_backfill_details(
            State(jobs(&state)),
            Path(status.to_string()),
            super_auth(&state),
        )
        .await
        .expect("flush");

        assert_eq!(flushed, StatusCode::NO_CONTENT);
        assert_detail_rows(&state, status, 0).await;
    }
}

#[tokio::test]
async fn a_legacy_job_is_flushed_in_any_state_as_before() {
    let state = migrated_state().await;
    seed_job(
        &state,
        "old-running",
        Some(POST),
        "network",
        "fetching_records",
        1,
        true,
    )
    .await;
    seed_legacy_repo(&state, "old-running", "did:plc:legacy", None, "pending").await;

    flush_backfill_details(
        State(jobs(&state)),
        Path("old-running".to_string()),
        super_auth(&state),
    )
    .await
    .expect("flush");

    assert_eq!(
        count_for_job(&state, "happyview_backfill_repos", "old-running").await,
        0
    );
}

#[tokio::test]
async fn flushing_every_job_clears_only_finished_ones() {
    let state = migrated_state().await;
    for status in FINISHED_STATUSES {
        seed_job(
            &state,
            status,
            Some(POST),
            "network",
            "resolving_and_fetching",
            2,
            false,
        )
        .await;
        finish_job(&state, status, status, "2026-01-01T00:00:00+00:00").await;
        seed_every_detail(&state, status).await;
    }
    seed_job(
        &state,
        "live",
        Some(POST),
        "network",
        "resolving_and_fetching",
        2,
        false,
    )
    .await;
    seed_every_detail(&state, "live").await;

    flush_all_backfill_details(State(jobs(&state)), super_auth(&state))
        .await
        .expect("flush all");

    for status in FINISHED_STATUSES {
        assert_detail_rows(&state, status, 0).await;
    }
    assert_detail_rows(&state, "live", 1).await;
}

#[tokio::test]
async fn the_retention_sweep_clears_every_detail_table_of_old_jobs() {
    let state = migrated_state().await;
    for status in FINISHED_STATUSES {
        let old = format!("old-{status}");
        seed_job(&state, &old, Some(POST), "network", "completed", 2, true).await;
        finish_job(&state, &old, status, "2020-01-01T00:00:00+00:00").await;
        seed_every_detail(&state, &old).await;
    }
    seed_job(
        &state,
        "new-done",
        Some(POST),
        "network",
        "completed",
        2,
        true,
    )
    .await;
    finish_job(&state, "new-done", "completed", "2099-01-01T00:00:00+00:00").await;
    seed_every_detail(&state, "new-done").await;
    // A paused job is not finished, whatever its completed_at says.
    seed_job(
        &state,
        "paused",
        Some(POST),
        "network",
        "resolving_and_fetching",
        2,
        false,
    )
    .await;
    finish_job(&state, "paused", "paused", "2020-01-01T00:00:00+00:00").await;
    seed_every_detail(&state, "paused").await;

    let deleted = sweep_backfill_details(&jobs(&state), "2026-01-01T00:00:00+00:00")
        .await
        .expect("sweep");

    assert_eq!(deleted, 15);
    for status in FINISHED_STATUSES {
        assert_detail_rows(&state, &format!("old-{status}"), 0).await;
    }
    assert_detail_rows(&state, "new-done", 1).await;
    assert_detail_rows(&state, "paused", 1).await;
}

/// `n` rows in every per-job table, so a batch of fewer than `n` takes
/// several rounds to clear each one.
async fn seed_many_details(state: &AppState, job_id: &str, n: usize) {
    for i in 0..n {
        let did = format!("did:plc:many{i}");
        seed_unit(state, job_id, POST, &did, None).await;
        seed_completion(state, job_id, &did, 1).await;
        seed_pds_stats(state, job_id, &format!("https://pds{i}.test"), 1).await;
        seed_legacy_repo(state, job_id, &did, None, "completed").await;
        let sql = adapt_sql(
            "INSERT INTO happyview_backfill_cursors (job_id, collection, done) VALUES (?, ?, 1)",
            state.db_backend,
        );
        crate::db::query(&sql)
            .bind(job_id)
            .bind(format!("app.test.c{i}"))
            .execute(&state.db)
            .await
            .expect("seed cursor");
    }
}

/// Flush and sweep a job holding more rows than one delete batch; `tag`
/// keeps the jobs apart from other tests sharing a Postgres database.
async fn assert_deletes_run_in_batches(state: &AppState, tag: &str) -> Vec<String> {
    let flushed = format!("batched-flush-{tag}");
    seed_job(state, &flushed, Some(POST), "network", "completed", 2, true).await;
    finish_job(state, &flushed, "completed", "2026-01-01T00:00:00+00:00").await;
    seed_many_details(state, &flushed, 5).await;

    flush_job_details(&jobs(state), &flushed, 2)
        .await
        .expect("flush");
    assert_detail_rows(state, &flushed, 0).await;

    // Finished before any other test's job, so the sweep touches only it.
    let swept = format!("batched-sweep-{tag}");
    seed_job(state, &swept, Some(POST), "network", "completed", 2, true).await;
    finish_job(state, &swept, "cancelled", "1999-01-01T00:00:00+00:00").await;
    seed_many_details(state, &swept, 5).await;

    let deleted = sweep_backfill_details_in_batches(&jobs(state), "2000-01-01T00:00:00+00:00", 2)
        .await
        .expect("sweep");
    assert!(deleted >= 25, "deleted {deleted}");
    assert_detail_rows(state, &swept, 0).await;
    vec![flushed, swept]
}

#[tokio::test]
async fn flush_and_retention_delete_in_batches() {
    let state = migrated_state().await;
    assert_deletes_run_in_batches(&state, "sqlite").await;

    seed_job(
        &state,
        "batched-all",
        Some(POST),
        "network",
        "completed",
        2,
        true,
    )
    .await;
    finish_job(&state, "batched-all", "failed", "2026-01-01T00:00:00+00:00").await;
    seed_many_details(&state, "batched-all", 5).await;
    flush_finished_details(&jobs(&state), 2)
        .await
        .expect("flush all");
    assert_detail_rows(&state, "batched-all", 0).await;
}

#[tokio::test]
async fn flush_and_retention_delete_in_batches_on_postgres() {
    let Some(state) = crate::test_support::test_state_from_env().await else {
        crate::test_support::unavailable(crate::test_support::NO_DATABASE);
        return;
    };
    let tag = Uuid::new_v4().simple().to_string();
    for job_id in assert_deletes_run_in_batches(&state, &tag).await {
        let sql = adapt_sql(
            "DELETE FROM happyview_backfill_jobs WHERE id = ?",
            state.db_backend,
        );
        crate::db::query(&sql)
            .bind(&job_id)
            .execute(&state.db)
            .await
            .expect("delete job");
    }
}

#[tokio::test]
async fn deleting_a_job_deletes_every_row_it_left() {
    let state = migrated_state().await;
    seed_job(
        &state,
        "gone",
        Some(POST),
        "network",
        "resolving_and_fetching",
        2,
        false,
    )
    .await;
    finish_job(&state, "gone", "cancelled", "2026-01-01T00:00:00+00:00").await;
    seed_every_detail(&state, "gone").await;

    let sql = adapt_sql(
        "DELETE FROM happyview_backfill_jobs WHERE id = ?",
        state.db_backend,
    );
    crate::db::query(&sql)
        .bind("gone")
        .execute(&state.db)
        .await
        .expect("delete job");

    assert_detail_rows(&state, "gone", 0).await;
}

// -----------------------------------------------------------------------
// Errors API
// -----------------------------------------------------------------------

async fn state_with_errors_job(
    job_id: &str,
    collection: Option<&str>,
    error_counts_json: &str,
) -> AppState {
    let state = migrated_state().await;
    crate::db::query(
        "INSERT INTO happyview_backfill_jobs \
         (id, collection, did, status, stage, created_at, error_counts) \
         VALUES (?, ?, NULL, 'completed', 'completed', '2026-01-01T00:00:00+00:00', ?)",
    )
    .bind(job_id)
    .bind(collection)
    .bind(error_counts_json)
    .execute(&state.db)
    .await
    .unwrap_or_else(|e| panic!("insert backfill job: {e}"));
    state
}

fn super_auth(_state: &AppState) -> AdminUser {
    AdminUser(AdminCaller {
        did: "did:plc:admin".to_string(),
        permissions: vec!["backfill:create".into(), "backfill:read".into()],
        platform: false,
    })
}

async fn insert_error(
    state: &AppState,
    job_id: &str,
    did: &str,
    phase: &str,
    kind: BackfillErrorKind,
) {
    crate::db::query(
        "INSERT INTO happyview_backfill_errors \
         (job_id, did, collection, phase, kind, message, attempts, last_at) \
         VALUES (?, ?, NULL, ?, ?, 'boom', 1, '2026-01-01T00:00:00+00:00')",
    )
    .bind(job_id)
    .bind(did)
    .bind(phase)
    .bind(kind.as_str())
    .execute(&state.backfill_db)
    .await
    .unwrap_or_else(|e| panic!("insert backfill error: {e}"));
}

#[tokio::test]
async fn errors_list_reports_exact_counts_and_capped_flag() {
    let state = state_with_errors_job(
        "job-err-1",
        Some("dummy.collection"),
        r#"{"dns_failure":2,"repo_not_found":1}"#,
    )
    .await;
    insert_error(
        &state,
        "job-err-1",
        "did:plc:a",
        "resolve",
        BackfillErrorKind::DnsFailure,
    )
    .await;
    insert_error(
        &state,
        "job-err-1",
        "did:plc:b",
        "resolve",
        BackfillErrorKind::DnsFailure,
    )
    .await;
    insert_error(
        &state,
        "job-err-1",
        "did:plc:c",
        "fetch",
        BackfillErrorKind::RepoNotFound,
    )
    .await;

    let response = backfill_errors_list(
        State(jobs(&state)),
        Path("job-err-1".to_string()),
        super_auth(&state),
        axum::extract::Query(BackfillErrorsQuery {
            kind: None,
            cursor: None,
            limit: None,
        }),
    )
    .await
    .expect("list errors")
    .0;

    assert_eq!(response.errors.len(), 3);
    assert!(!response.capped);

    let dns = response
        .counts
        .iter()
        .find(|c| c.kind == "dns_failure")
        .expect("dns_failure present");
    assert_eq!(dns.count, 2);
    assert!(dns.retryable);

    let repo = response
        .counts
        .iter()
        .find(|c| c.kind == "repo_not_found")
        .expect("repo_not_found present");
    assert_eq!(repo.count, 1);
    assert!(!repo.retryable);

    // Zero-count kinds are skipped rather than zero-filled.
    assert!(!response.counts.iter().any(|c| c.kind == "timeout"));
}

#[tokio::test]
async fn errors_list_counts_are_live_before_the_first_flush() {
    // `error_counts` is only written by a terminal `ErrorRecorder::flush`,
    // so mid-run it is empty (or, after a crash, stale) while detail rows
    // pile up underneath. Counting the table is what puts an Errors row on
    // the dashboard during the hours a backfill actually takes.
    let state = state_with_errors_job("job-err-live", None, "{}").await;
    for (did, kind) in [
        ("did:plc:a", BackfillErrorKind::DnsFailure),
        ("did:plc:b", BackfillErrorKind::DnsFailure),
        ("did:plc:c", BackfillErrorKind::RepoNotFound),
    ] {
        insert_error(&state, "job-err-live", did, "resolve", kind).await;
    }

    let response = backfill_errors_list(
        State(jobs(&state)),
        Path("job-err-live".to_string()),
        super_auth(&state),
        axum::extract::Query(BackfillErrorsQuery {
            kind: None,
            cursor: None,
            limit: None,
        }),
    )
    .await
    .expect("list errors")
    .0;

    let dns = response
        .counts
        .iter()
        .find(|c| c.kind == "dns_failure")
        .expect("dns_failure present despite an empty error_counts");
    assert_eq!(dns.count, 2);
    assert_eq!(
        response
            .counts
            .iter()
            .find(|c| c.kind == "repo_not_found")
            .map(|c| c.count),
        Some(1)
    );
}

#[tokio::test]
async fn errors_list_counts_keep_the_json_where_it_exceeds_the_table() {
    // Above `ERROR_DETAIL_CAP` rows stop being written, so the flushed JSON
    // is the only remaining record of how many failures there were. The
    // table must raise a count, never lower one.
    let state =
        state_with_errors_job("job-err-max", None, r#"{"dns_failure":9000,"timeout":1}"#).await;
    insert_error(
        &state,
        "job-err-max",
        "did:plc:a",
        "resolve",
        BackfillErrorKind::DnsFailure,
    )
    .await;
    for did in ["did:plc:b", "did:plc:c"] {
        insert_error(
            &state,
            "job-err-max",
            did,
            "resolve",
            BackfillErrorKind::Timeout,
        )
        .await;
    }

    let response = backfill_errors_list(
        State(jobs(&state)),
        Path("job-err-max".to_string()),
        super_auth(&state),
        axum::extract::Query(BackfillErrorsQuery {
            kind: None,
            cursor: None,
            limit: None,
        }),
    )
    .await
    .expect("list errors")
    .0;

    let count = |kind: &str| {
        response
            .counts
            .iter()
            .find(|c| c.kind == kind)
            .map(|c| c.count)
    };
    // JSON wins where it is higher...
    assert_eq!(count("dns_failure"), Some(9000));
    // ...and the table wins where it is.
    assert_eq!(count("timeout"), Some(2));
}

#[test]
fn a_retryable_give_up_is_recorded_in_preference_to_a_permanent_one() {
    // Only one give-up per DID reaches the recorder; `retry-failed`
    // selects on retryability, so the retryable one is what keeps the DID
    // reachable by a retry job.
    use happyview_source_jetstream::backfill::errors::BackfillFailure;

    let failed = |kind: BackfillErrorKind| FetchOutcome::Failed {
        count: 0,
        cursor: None,
        failure: BackfillFailure {
            kind,
            message: String::new(),
            retry_after: None,
        },
    };

    let mut failures = vec![
        (
            "app.bsky.feed.post".to_string(),
            failed(BackfillErrorKind::RepoNotFound),
        ),
        (
            "app.bsky.feed.like".to_string(),
            failed(BackfillErrorKind::Other),
        ),
        (
            "app.bsky.graph.follow".to_string(),
            failed(BackfillErrorKind::Timeout),
        ),
    ];
    retryable_give_ups_first(&mut failures);

    assert_eq!(failures[0].0, "app.bsky.graph.follow");
    // The rest keep their original relative order, so the log stays
    // predictable.
    assert_eq!(failures[1].0, "app.bsky.feed.post");
    assert_eq!(failures[2].0, "app.bsky.feed.like");
}

#[tokio::test]
async fn errors_list_reports_capped_once_the_total_reaches_the_cap() {
    let state = state_with_errors_job(
        "job-err-cap",
        None,
        &format!(r#"{{"dns_failure":{ERROR_DETAIL_CAP}}}"#),
    )
    .await;

    let response = backfill_errors_list(
        State(jobs(&state)),
        Path("job-err-cap".to_string()),
        super_auth(&state),
        axum::extract::Query(BackfillErrorsQuery {
            kind: None,
            cursor: None,
            limit: None,
        }),
    )
    .await
    .expect("list errors")
    .0;

    assert!(response.capped);
    assert_eq!(response.cap, ERROR_DETAIL_CAP);
}

#[tokio::test]
async fn errors_list_filters_by_kind_and_paginates_by_cursor() {
    let state = state_with_errors_job("job-err-2", None, "{}").await;
    for (did, kind) in [
        ("did:plc:a", BackfillErrorKind::DnsFailure),
        ("did:plc:b", BackfillErrorKind::DnsFailure),
        ("did:plc:c", BackfillErrorKind::RepoNotFound),
    ] {
        insert_error(&state, "job-err-2", did, "resolve", kind).await;
    }

    let response = backfill_errors_list(
        State(jobs(&state)),
        Path("job-err-2".to_string()),
        super_auth(&state),
        axum::extract::Query(BackfillErrorsQuery {
            kind: Some("dns_failure".to_string()),
            cursor: None,
            limit: Some(1),
        }),
    )
    .await
    .expect("list errors")
    .0;

    assert_eq!(response.errors.len(), 1);
    assert_eq!(response.errors[0].did, "did:plc:a");
    assert_eq!(response.errors[0].kind, "dns_failure");
    assert_eq!(response.cursor.as_deref(), Some("did:plc:a"));

    // Turn the page: the cursor from page 1 must reach the remaining
    // dns_failure row (did:plc:b) and not did:plc:c, which is filtered
    // out by kind, and the second page must terminate the pagination.
    let page2 = backfill_errors_list(
        State(jobs(&state)),
        Path("job-err-2".to_string()),
        super_auth(&state),
        axum::extract::Query(BackfillErrorsQuery {
            kind: Some("dns_failure".to_string()),
            cursor: response.cursor.clone(),
            limit: Some(1),
        }),
    )
    .await
    .expect("list errors page 2")
    .0;

    assert_eq!(page2.errors.len(), 1);
    assert_eq!(page2.errors[0].did, "did:plc:b");
    assert_eq!(page2.errors[0].kind, "dns_failure");
    assert_eq!(page2.cursor, None, "second page should end the pagination");
}

#[tokio::test]
async fn retry_failed_seeds_new_job_from_retryable_kinds_only() {
    let state = state_with_errors_job(
        "job-retry-1",
        Some("dummy.collection"),
        r#"{"dns_failure":2,"repo_not_found":1}"#,
    )
    .await;
    insert_error(
        &state,
        "job-retry-1",
        "did:plc:a",
        "resolve",
        BackfillErrorKind::DnsFailure,
    )
    .await;
    insert_error(
        &state,
        "job-retry-1",
        "did:plc:b",
        "resolve",
        BackfillErrorKind::DnsFailure,
    )
    .await;
    insert_error(
        &state,
        "job-retry-1",
        "did:plc:c",
        "fetch",
        BackfillErrorKind::RepoNotFound,
    )
    .await;

    let (status, Json(body)) = retry_failed_backfill(
        State(jobs(&state)),
        super_auth(&state),
        Path("job-retry-1".to_string()),
        Json(RetryFailedBody { kinds: None }),
    )
    .await
    .expect("retry-failed");

    assert_eq!(status, StatusCode::CREATED);
    let new_job_id = body["id"].as_str().expect("id field").to_string();
    assert_ne!(new_job_id, "job-retry-1");

    let (stage, scope): (String, String) =
        crate::db::query_as("SELECT stage, scope FROM happyview_backfill_jobs WHERE id = ?")
            .bind(&new_job_id)
            .fetch_one(&state.backfill_db)
            .await
            .expect("new job row");
    assert_eq!(stage, "resolving_pds");
    assert_eq!(scope, "dids");

    let mut repo_dids: Vec<String> = crate::db::query_as::<(String,)>(
        "SELECT did FROM happyview_backfill_queue WHERE job_id = ? ORDER BY did",
    )
    .bind(&new_job_id)
    .fetch_all(&state.backfill_db)
    .await
    .expect("repo rows")
    .into_iter()
    .map(|(did,)| did)
    .collect();
    repo_dids.sort();
    assert_eq!(
        repo_dids,
        vec!["did:plc:a".to_string(), "did:plc:b".to_string()],
        "only the retryable dns_failure DIDs should be re-seeded"
    );
}

#[tokio::test]
async fn retry_failed_honors_explicit_kinds_beyond_the_default_retryable_set() {
    let state = state_with_errors_job(
        "job-retry-2",
        Some("dummy.collection"),
        r#"{"repo_not_found":1}"#,
    )
    .await;
    insert_error(
        &state,
        "job-retry-2",
        "did:plc:a",
        "fetch",
        BackfillErrorKind::RepoNotFound,
    )
    .await;

    let (status, Json(body)) = retry_failed_backfill(
        State(jobs(&state)),
        super_auth(&state),
        Path("job-retry-2".to_string()),
        Json(RetryFailedBody {
            kinds: Some(vec!["repo_not_found".to_string()]),
        }),
    )
    .await
    .expect("retry-failed with an explicit non-retryable kind");

    assert_eq!(status, StatusCode::CREATED);
    let new_job_id = body["id"].as_str().expect("id field").to_string();
    let (did,): (String,) =
        crate::db::query_as("SELECT did FROM happyview_backfill_queue WHERE job_id = ?")
            .bind(&new_job_id)
            .fetch_one(&state.backfill_db)
            .await
            .expect("repo row");
    assert_eq!(did, "did:plc:a");
}

#[tokio::test]
async fn retry_failed_rejects_when_nothing_retryable() {
    let state = state_with_errors_job(
        "job-retry-3",
        Some("dummy.collection"),
        r#"{"repo_not_found":1}"#,
    )
    .await;
    insert_error(
        &state,
        "job-retry-3",
        "did:plc:a",
        "fetch",
        BackfillErrorKind::RepoNotFound,
    )
    .await;

    let err = retry_failed_backfill(
        State(jobs(&state)),
        super_auth(&state),
        Path("job-retry-3".to_string()),
        Json(RetryFailedBody { kinds: None }),
    )
    .await
    .expect_err("should reject a job with no retryable failures");

    assert!(matches!(err, AdminError::BadRequest(_)));
}

#[tokio::test]
async fn retry_failed_returns_not_found_for_unknown_job() {
    let state = state_with_errors_job("job-retry-4", None, "{}").await;

    let err = retry_failed_backfill(
        State(jobs(&state)),
        super_auth(&state),
        Path("does-not-exist".to_string()),
        Json(RetryFailedBody { kinds: None }),
    )
    .await
    .expect_err("should 404 for an unknown job");

    assert!(matches!(err, AdminError::NotFound(_)));
}

// -----------------------------------------------------------------------
// Page writes
// -----------------------------------------------------------------------

fn prepared(rkey: &str, body: serde_json::Value) -> PreparedRecord {
    PreparedRecord {
        did: "did:plc:page".to_string(),
        collection: POST.to_string(),
        rkey: rkey.to_string(),
        record_json: body.to_string(),
        cid: format!("bafy{rkey}"),
        rev: None,
    }
}

async fn ref_count(state: &AppState, uri: &str) -> i64 {
    let sql = adapt_sql(
        "SELECT COUNT(*) FROM happyview_record_refs WHERE source_uri = ?",
        state.db_backend,
    );
    crate::db::query_as::<(i64,)>(&sql)
        .bind(uri)
        .fetch_one(&state.db)
        .await
        .expect("count refs")
        .0
}

/// An identical page writes nothing and leaves refs alone (they are
/// deleted here so a rewrite would show); an edited row is written and
/// its refs rebuilt.
async fn assert_page_writes_only_changes(state: &AppState, prefix: &str) {
    let subject = "at://did:plc:t/app.test.post/1";
    let page = vec![
        prepared(
            &format!("{prefix}a"),
            serde_json::json!({"subject": subject}),
        ),
        prepared(&format!("{prefix}b"), serde_json::json!({"text": "plain"})),
    ];
    let linked = page[0].uri();

    let written = write_records_page(state, &page).await.expect("first write");
    assert_eq!(written.len(), 2);
    assert_eq!(ref_count(state, &linked).await, 1);

    let sql = adapt_sql(
        "DELETE FROM happyview_record_refs WHERE source_uri = ?",
        state.db_backend,
    );
    crate::db::query(&sql)
        .bind(&linked)
        .execute(&state.db)
        .await
        .expect("delete refs");
    let again = write_records_page(state, &page)
        .await
        .expect("identical write");
    assert!(
        again.is_empty(),
        "an identical page writes nothing: {again:?}"
    );
    assert_eq!(
        ref_count(state, &linked).await,
        0,
        "unchanged rows keep their refs untouched"
    );

    let mut edited = page;
    edited[0].record_json = serde_json::json!({"subject": subject, "text": "edited"}).to_string();
    let changed = write_records_page(state, &edited)
        .await
        .expect("edited write");
    assert_eq!(changed, vec![linked.clone()]);
    assert_eq!(
        ref_count(state, &linked).await,
        1,
        "a changed row gets its refs rebuilt"
    );
}

#[tokio::test]
async fn a_backfill_page_skips_unchanged_rows() {
    let state = migrated_state().await;
    assert_page_writes_only_changes(&state, "s").await;
}

#[tokio::test]
async fn a_backfill_page_skips_unchanged_rows_on_postgres() {
    let Some(state) = crate::test_support::test_state_from_env().await else {
        crate::test_support::unavailable(crate::test_support::NO_DATABASE);
        return;
    };
    let prefix = format!("p{}", Uuid::new_v4().simple());
    assert_page_writes_only_changes(&state, &prefix).await;

    let sql = adapt_sql(
        "DELETE FROM happyview_records WHERE uri LIKE ?",
        state.db_backend,
    );
    crate::db::query(&sql)
        .bind(format!("at://did:plc:page/{POST}/{prefix}%"))
        .execute(&state.db)
        .await
        .expect("clean up");
}

/// A page far past `limit` (more bound parameters than either backend
/// takes in one statement) is written in chunks, and a URI repeated in a
/// page is written once, with its last copy.
async fn assert_oversized_page_with_repeats_is_written(state: &AppState, prefix: &str) {
    let mut page: Vec<PreparedRecord> = (0..9000)
        .map(|i| prepared(&format!("{prefix}n{i:05}"), serde_json::json!({"n": i})))
        .collect();
    let repeated = page[150].uri();
    let mut last = prepared(
        &format!("{prefix}n00150"),
        serde_json::json!({"subject": "at://did:plc:t/app.test.post/1"}),
    );
    last.cid = "bafylast".to_string();
    page.push(last);

    let written = write_records_page(state, &page)
        .await
        .expect("oversized write");
    assert_eq!(written.len(), 9000);

    let sql = adapt_sql(
        "SELECT COUNT(*) FROM happyview_records WHERE uri LIKE ?",
        state.db_backend,
    );
    let (rows,): (i64,) = crate::db::query_as(&sql)
        .bind(format!("at://did:plc:page/{POST}/{prefix}%"))
        .fetch_one(&state.db)
        .await
        .expect("count rows");
    assert_eq!(rows, 9000);
    let sql = adapt_sql(
        "SELECT cid FROM happyview_records WHERE uri = ?",
        state.db_backend,
    );
    let (cid,): (String,) = crate::db::query_as(&sql)
        .bind(&repeated)
        .fetch_one(&state.db)
        .await
        .expect("repeated row");
    assert_eq!(cid, "bafylast", "the last copy wins");
    assert_eq!(ref_count(state, &repeated).await, 1);
}

#[tokio::test]
async fn an_oversized_page_with_repeats_is_written() {
    let state = migrated_state().await;
    assert_oversized_page_with_repeats_is_written(&state, "o").await;
}

#[tokio::test]
async fn an_oversized_page_with_repeats_is_written_on_postgres() {
    let Some(state) = crate::test_support::test_state_from_env().await else {
        crate::test_support::unavailable(crate::test_support::NO_DATABASE);
        return;
    };
    let prefix = format!("o{}", Uuid::new_v4().simple());
    assert_oversized_page_with_repeats_is_written(&state, &prefix).await;

    for table in ["happyview_record_refs", "happyview_records"] {
        let column = if table == "happyview_records" {
            "uri"
        } else {
            "source_uri"
        };
        let sql = adapt_sql(
            &format!("DELETE FROM {table} WHERE {column} LIKE ?"),
            state.db_backend,
        );
        crate::db::query(&sql)
            .bind(format!("at://did:plc:page/{POST}/{prefix}%"))
            .execute(&state.db)
            .await
            .expect("clean up");
    }
}

fn page_rev(n: i64) -> String {
    crate::tid::tid_from_unix_microseconds(1_700_000_000_000_000 + n)
}

async fn stored_record(state: &AppState, uri: &str) -> Option<(serde_json::Value, Option<String>)> {
    let sql = adapt_sql(
        "SELECT record, rev FROM happyview_records WHERE uri = ?",
        state.db_backend,
    );
    crate::db::query_as::<(String, Option<String>)>(&sql)
        .bind(uri)
        .fetch_optional(&state.db)
        .await
        .expect("row")
        .map(|(body, rev)| (serde_json::from_str(&body).expect("json"), rev))
}

async fn clean_up_page_prefix(state: &AppState, prefix: &str) {
    for (table, column) in [
        ("happyview_record_refs", "source_uri"),
        ("happyview_records", "uri"),
        ("happyview_record_tombstones", "uri"),
    ] {
        let sql = adapt_sql(
            &format!("DELETE FROM {table} WHERE {column} LIKE ?"),
            state.db_backend,
        );
        crate::db::query(&sql)
            .bind(format!("at://did:plc:page/{POST}/{prefix}%"))
            .execute(&state.db)
            .await
            .expect("clean up");
    }
}

/// A crawl row cannot resurrect a record deleted live, and a row with an
/// older rev than the stored one is not written.
async fn assert_page_respects_tombstones_and_revs(state: &AppState, prefix: &str) {
    let dead = prepared(
        &format!("{prefix}dead"),
        serde_json::json!({"text": "deleted live"}),
    );
    {
        let mut conn = state.db.acquire().await.expect("connection");
        crate::tombstones::write_record_tombstone(
            &mut conn,
            state.db_backend,
            &dead.uri(),
            &page_rev(50),
            &now_rfc3339(),
        )
        .await
        .expect("tombstone");
    }
    let fresh = prepared(
        &format!("{prefix}fresh"),
        serde_json::json!({"text": "fresh"}),
    );
    let fresh_uri = fresh.uri();
    let written = write_records_page(state, &[dead, fresh])
        .await
        .expect("write");
    assert_eq!(written, vec![fresh_uri], "the tombstoned row is skipped");

    let mut newer = prepared(
        &format!("{prefix}rev"),
        serde_json::json!({"text": "newer"}),
    );
    newer.rev = Some(page_rev(20));
    let uri = newer.uri();
    write_records_page(state, &[newer]).await.expect("newer");
    let mut older = prepared(
        &format!("{prefix}rev"),
        serde_json::json!({"text": "older"}),
    );
    older.rev = Some(page_rev(10));
    assert!(
        write_records_page(state, &[older])
            .await
            .expect("older")
            .is_empty(),
        "an older rev is not written"
    );
    let sql = adapt_sql(
        "SELECT record FROM happyview_records WHERE uri = ?",
        state.db_backend,
    );
    let (body,): (String,) = crate::db::query_as(&sql)
        .bind(&uri)
        .fetch_one(&state.db)
        .await
        .expect("row");
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(&body).expect("json"),
        serde_json::json!({"text": "newer"})
    );
}

#[tokio::test]
async fn a_backfill_page_respects_tombstones_and_revs() {
    let state = migrated_state().await;
    assert_page_respects_tombstones_and_revs(&state, "t").await;
}

#[tokio::test]
async fn a_backfill_page_respects_tombstones_and_revs_on_postgres() {
    let Some(state) = crate::test_support::test_state_from_env().await else {
        crate::test_support::unavailable(crate::test_support::NO_DATABASE);
        return;
    };
    let prefix = format!("t{}", Uuid::new_v4().simple());
    assert_page_respects_tombstones_and_revs(&state, &prefix).await;
    clean_up_page_prefix(&state, &prefix).await;
}

/// An unversioned crawl row that changes a record keeps the stored rev,
/// so an older versioned write is still refused afterwards.
async fn assert_crawl_row_keeps_the_stored_rev(state: &AppState, prefix: &str) {
    let mut versioned = prepared(&format!("{prefix}kept"), serde_json::json!({"text": "v20"}));
    versioned.rev = Some(page_rev(20));
    let uri = versioned.uri();
    write_records_page(state, &[versioned])
        .await
        .expect("versioned");

    let crawled = prepared(
        &format!("{prefix}kept"),
        serde_json::json!({"text": "crawled"}),
    );
    assert_eq!(
        write_records_page(state, &[crawled])
            .await
            .expect("crawled"),
        vec![uri.clone()],
        "an unversioned row with no tombstone is written"
    );
    assert_eq!(
        stored_record(state, &uri).await,
        Some((serde_json::json!({"text": "crawled"}), Some(page_rev(20)))),
        "the crawl row keeps the stored rev"
    );

    let mut older = prepared(&format!("{prefix}kept"), serde_json::json!({"text": "v10"}));
    older.rev = Some(page_rev(10));
    assert!(
        write_records_page(state, &[older])
            .await
            .expect("older")
            .is_empty(),
        "an older rev is still refused"
    );
}

#[tokio::test]
async fn a_crawl_row_keeps_the_stored_rev() {
    let state = migrated_state().await;
    assert_crawl_row_keeps_the_stored_rev(&state, "k").await;
}

#[tokio::test]
async fn a_crawl_row_keeps_the_stored_rev_on_postgres() {
    let Some(state) = crate::test_support::test_state_from_env().await else {
        crate::test_support::unavailable(crate::test_support::NO_DATABASE);
        return;
    };
    let prefix = format!("k{}", Uuid::new_v4().simple());
    assert_crawl_row_keeps_the_stored_rev(&state, &prefix).await;
    clean_up_page_prefix(&state, &prefix).await;
}

/// A tombstone being written for a URI in a page, uncommitted, holds the
/// page back until it commits; the page then sees it, rather than
/// checking before it lands and writing after.
#[tokio::test]
async fn a_backfill_page_waits_for_a_concurrent_tombstone_on_postgres() {
    let Some(state) = crate::test_support::test_state_from_env().await else {
        crate::test_support::unavailable(crate::test_support::NO_DATABASE);
        return;
    };
    let prefix = format!("r{}", Uuid::new_v4().simple());
    let dead = prepared(
        &format!("{prefix}dead"),
        serde_json::json!({"text": "deleted live"}),
    );
    let fresh = prepared(
        &format!("{prefix}fresh"),
        serde_json::json!({"text": "fresh"}),
    );
    let (dead_uri, fresh_uri) = (dead.uri(), fresh.uri());

    let mut tx = crate::db::begin_write(&state.db, state.db_backend)
        .await
        .expect("begin");
    crate::tombstones::lock_uris(&mut tx, state.db_backend, &[&dead_uri])
        .await
        .expect("lock uri");
    crate::tombstones::write_record_tombstone(
        &mut tx,
        state.db_backend,
        &dead_uri,
        &page_rev(50),
        &now_rfc3339(),
    )
    .await
    .expect("write tombstone");

    let racer = {
        let state = state.clone();
        tokio::spawn(async move { write_records_page(&state, &[fresh, dead]).await })
    };
    tokio::time::sleep(std::time::Duration::from_millis(500)).await;
    assert!(
        !racer.is_finished(),
        "the page must wait for the uncommitted tombstone"
    );
    tx.commit().await.expect("commit tombstone");

    let written = racer.await.expect("join").expect("write");
    assert_eq!(written, vec![fresh_uri]);
    assert!(
        stored_record(&state, &dead_uri).await.is_none(),
        "the page must see the tombstone it waited for"
    );
    clean_up_page_prefix(&state, &prefix).await;
}

/// A page that cannot be written rolls back whole and becomes a fetch
/// failure the recorder keeps, rather than a warning nobody reads.
#[tokio::test]
async fn a_page_that_cannot_be_written_is_a_fetch_failure() {
    let mock = MockServer::start().await;
    let state = migrated_state().await;
    // The ingest pipeline stores records for tracked collections only.
    state.lexicons.upsert(record_lexicon(POST).1).await;
    track_collections(&state).await;
    crate::db::query("DROP TABLE happyview_record_refs_v2")
        .execute(&state.db)
        .await
        .expect("drop refs table");
    let value = serde_json::json!({"$type": POST, "subject": "at://did:plc:t/app.test.post/1"});
    let cid = crate::cid_verify::compute_record_cid(&value)
        .expect("cid")
        .to_string();
    Mock::given(method("GET"))
        .and(path("/xrpc/com.atproto.repo.listRecords"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "records": [{"uri": format!("at://did:plc:f/{POST}/1"), "cid": cid, "value": value}]
        })))
        .mount(&mock)
        .await;

    let outcome = fetch_records_page_loop(
        &jobs(&state),
        "job",
        &mock.uri(),
        "did:plc:f",
        POST,
        None,
        &AtomicBool::new(false),
        &FetchGate::default(),
    )
    .await;

    match outcome {
        FetchOutcome::Failed {
            count,
            cursor,
            failure,
        } => {
            assert_eq!(failure.kind, BackfillErrorKind::Other);
            assert!(
                failure.message.contains("database write failed"),
                "{}",
                failure.message
            );
            assert_eq!((count, cursor), (0, None));
        }
        FetchOutcome::Complete { .. } | FetchOutcome::Cancelled { .. } => {
            panic!("a page that cannot be written must not complete")
        }
    }
    let (records,): (i64,) = crate::db::query_as("SELECT COUNT(*) FROM happyview_records")
        .fetch_one(&state.db)
        .await
        .expect("count records");
    assert_eq!(records, 0, "the page rolls back whole");
}

#[tokio::test]
async fn a_bookkeeping_write_that_fails_is_logged_not_dropped() {
    let state = migrated_state().await;
    let result = job_write(&jobs(&state), "job-x", "test_write", || {
        crate::db::query("UPDATE no_such_table SET x = 1").execute(&state.backfill_db)
    })
    .await;
    assert!(result.is_none());

    let (logged,): (i64,) = crate::db::query_as(
        "SELECT COUNT(*) FROM happyview_event_logs WHERE event_type = 'backfill.write_failed' AND subject = 'job-x'",
    )
    .fetch_one(&state.db)
    .await
    .expect("count events");
    assert_eq!(logged, 1);
}

// -----------------------------------------------------------------------
// Running jobs, as `backfill_running` answers from them
// -----------------------------------------------------------------------

/// The relay answers `collection`'s first page only after `delay`, so a job
/// discovering it stays running that long.
async fn mount_slow_relay_page(mock: &MockServer, collection: &str, did: &str, delay: Duration) {
    Mock::given(method("GET"))
        .and(path("/xrpc/com.atproto.sync.listReposByCollection"))
        .and(query_param("collection", collection))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_json(serde_json::json!({"repos": [{"did": did}]}))
                .set_delay(delay),
        )
        .mount(mock)
        .await;
}

/// A state over `mock` with `POST` tracked, and its Jetstream source.
async fn running_source(
    mock: &MockServer,
) -> (AppState, Arc<happyview_source_jetstream::JetstreamSource>) {
    let mut state = pipeline_state(mock, &[POST]).await;
    let source = crate::host::attach_jetstream(&mut state, Default::default());
    (state, source)
}

async fn until_backfill_running(state: &AppState, collection: &str, running: bool) {
    tokio::time::timeout(Duration::from_secs(30), async {
        while state.source.backfill_running(collection).await != running {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("backfill_running({collection}) never became {running}"));
}

#[tokio::test]
async fn a_job_runs_for_backfill_running_while_its_run_goes_on() {
    let mock = MockServer::start().await;
    let (state, source) = running_source(&mock).await;
    mount_slow_relay_page(&mock, POST, "did:plc:slowrun", Duration::from_millis(800)).await;
    mount_plc(&mock).await;
    mount_records(&mock, "did:plc:slowrun", POST, 1).await;
    let jobs = source.jobs().expect("attached");

    assert!(!state.source.backfill_running(POST).await);
    let job_id = create_backfill_job(&jobs, Some(POST), &[])
        .await
        .expect("create job");
    let run = tokio::spawn(run_backfill_job_with(
        jobs.clone(),
        job_id.clone(),
        DEFAULT_DISCOVERY_WINDOW,
    ));
    until_backfill_running(&state, POST, true).await;
    assert!(
        !state.source.backfill_running(LIKE).await,
        "the job covers its own collection only"
    );
    tokio::time::timeout(Duration::from_secs(60), run)
        .await
        .expect("the job should finish")
        .expect("the job should not panic");
    assert_eq!(job_row(&state, &job_id).await.status, "completed");
    assert!(!state.source.backfill_running(POST).await);
}

#[tokio::test]
async fn a_resumed_job_runs_for_backfill_running_from_the_resume() {
    let mock = MockServer::start().await;
    let (state, source) = running_source(&mock).await;
    mount_slow_relay_page(
        &mock,
        POST,
        "did:plc:slowresume",
        Duration::from_millis(800),
    )
    .await;
    mount_plc(&mock).await;
    mount_records(&mock, "did:plc:slowresume", POST, 1).await;
    seed_job(
        &state,
        "resume-running",
        Some(POST),
        "network",
        "pending",
        2,
        false,
    )
    .await;
    let jobs = source.jobs().expect("attached");

    assert!(!state.source.backfill_running(POST).await);
    resume_backfill_jobs(&jobs).await;
    // Running from the resume itself, before its task has run at all.
    assert!(state.source.backfill_running(POST).await);
    until_backfill_running(&state, POST, false).await;
    assert_eq!(job_row(&state, "resume-running").await.status, "completed");
}

/// A started job is running by the time `start_backfill` returns, before
/// its task has run at all, and stops running once it completes.
#[tokio::test]
async fn a_started_job_runs_for_backfill_running_before_start_returns() {
    let mock = MockServer::start().await;
    let (state, _source) = running_source(&mock).await;

    for _ in 0..20 {
        mount_slow_relay_page(&mock, POST, "did:plc:slowstart", Duration::from_millis(200)).await;
        mount_plc(&mock).await;
        mount_records(&mock, "did:plc:slowstart", POST, 1).await;
        assert!(!state.source.backfill_running(POST).await);
        let job_id = state
            .source
            .start_backfill(happyview_provider::BackfillRequest {
                collection: Some(POST.to_string()),
                dids: Vec::new(),
                source: Some("crawl".to_string()),
                actor: "did:plc:testadmin".to_string(),
                kind: happyview_provider::BackfillKind::Manual,
            })
            .await
            .expect("start a backfill")
            .expect("a job id");
        assert!(state.source.backfill_running(POST).await);
        until_backfill_running(&state, POST, false).await;
        assert_eq!(job_row(&state, &job_id).await.status, "completed");
        mock.verify().await;
        mock.reset().await;
    }

    // A start that is refused leaves nothing running.
    let refused = state
        .source
        .start_backfill(happyview_provider::BackfillRequest {
            collection: Some(POST.to_string()),
            dids: Vec::new(),
            source: Some("nowhere".to_string()),
            actor: "did:plc:testadmin".to_string(),
            kind: happyview_provider::BackfillKind::Manual,
        })
        .await;
    assert!(refused.is_err());
    assert!(!state.source.backfill_running(POST).await);
}

// ---------------------------------------------------------------------------
// HAP-476: rate-limited PDS hosts are backed off, and a unit completes only
// once it is fetched or given up
// ---------------------------------------------------------------------------

async fn set_setting(state: &AppState, key: &str, value: &str) {
    crate::db::query(&adapt_sql(
        "INSERT INTO happyview_instance_settings (key, value, updated_at) VALUES (?, ?, ?) \
         ON CONFLICT (key) DO UPDATE SET value = excluded.value",
        state.db_backend,
    ))
    .bind(key)
    .bind(value)
    .bind(now_rfc3339())
    .execute(&state.db)
    .await
    .expect("set setting");
}

/// `listRecords` requests `mock` received for `did`.
async fn record_requests(mock: &MockServer, did: &str) -> usize {
    mock.received_requests()
        .await
        .unwrap_or_default()
        .iter()
        .filter(|r| {
            r.url.path() == "/xrpc/com.atproto.repo.listRecords"
                && r.url.query_pairs().any(|(k, v)| k == "repo" && v == did)
        })
        .count()
}

async fn job_rate_limited(state: &AppState, job_id: &str) -> i64 {
    crate::db::query_as::<(i64,)>(&adapt_sql(
        "SELECT rate_limited FROM happyview_backfill_jobs WHERE id = ?",
        state.db_backend,
    ))
    .bind(job_id)
    .fetch_one(&state.db)
    .await
    .expect("job rate_limited")
    .0
}

/// Insert a failure-set row, as an earlier run left it.
#[allow(clippy::too_many_arguments)]
async fn seed_failure(
    state: &AppState,
    job_id: &str,
    did: &str,
    collection: &str,
    kind: &str,
    failure_state: &str,
    attempts: i32,
) {
    crate::db::query(&adapt_sql(
        "INSERT INTO happyview_backfill_failures \
         (job_id, did, collection, phase, kind, state, attempts, last_at) \
         VALUES (?, ?, ?, 'fetch', ?, ?, ?, ?)",
        state.db_backend,
    ))
    .bind(job_id)
    .bind(did)
    .bind(collection)
    .bind(kind)
    .bind(failure_state)
    .bind(attempts)
    .bind(now_rfc3339())
    .execute(&state.db)
    .await
    .expect("seed failure");
}

/// A PDS that answers 429 is waited out for as long as it says, the page is
/// asked for again, and the repo is fetched. The 429s are counted, but are
/// neither attempts nor failures.
#[tokio::test]
async fn a_rate_limited_pds_is_backed_off_as_its_headers_say_and_then_fetched() {
    let mock = MockServer::start().await;
    let state = pipeline_state(&mock, &[POST]).await;
    mount_plc(&mock).await;
    // As the atproto PDS answers once an IP's budget is spent.
    let reset = chrono::Utc::now().timestamp() + 300;
    fail_records(
        &mock,
        "did:plc:busy",
        POST,
        ResponseTemplate::new(429)
            .insert_header("ratelimit-limit", "3000")
            .insert_header("ratelimit-remaining", "0")
            .insert_header("ratelimit-reset", reset.to_string())
            .insert_header("ratelimit-policy", "3000;w=300")
            .insert_header("retry-after", "1")
            .set_body_json(serde_json::json!({
                "error": "RateLimitExceeded",
                "message": "Rate Limit Exceeded",
            })),
        2,
    )
    .await;
    mount_records(&mock, "did:plc:busy", POST, 2).await;
    forbid_other_record_fetches(&mock).await;

    let job_id = create_backfill_job(&jobs(&state), Some(POST), &["did:plc:busy".to_string()])
        .await
        .expect("create job");
    let started = std::time::Instant::now();
    run_to_end(&state, &job_id, DEFAULT_DISCOVERY_WINDOW).await;
    let elapsed = started.elapsed();

    let job = job_row(&state, &job_id).await;
    assert_eq!(
        (
            job.status.as_str(),
            job.processed_repos,
            job.total_repos,
            job.total_records
        ),
        ("completed", 1, 1, 2)
    );
    assert!(
        elapsed >= Duration::from_secs(2),
        "each 429's Retry-After is waited out: {elapsed:?}"
    );
    assert_eq!(
        record_requests(&mock, "did:plc:busy").await,
        3,
        "two 429s and the fetch, nothing in between"
    );
    assert!(
        failure_set(&state, &job_id).await.is_empty(),
        "a 429 is not a failure"
    );
    assert_eq!(job_rate_limited(&state, &job_id).await, 2);
    let (rate_limited,): (i64,) = crate::db::query_as(&adapt_sql(
        "SELECT rate_limited FROM happyview_backfill_pds_stats WHERE job_id = ?",
        state.db_backend,
    ))
    .bind(&job_id)
    .fetch_one(&state.db)
    .await
    .expect("pds stats");
    assert_eq!(rate_limited, 2);
}

/// A PDS whose budget runs out on a successful answer holds the next request
/// until its reset, instead of spending the next one on a 429.
#[tokio::test]
async fn a_spent_budget_holds_the_next_request_until_the_reset() {
    let mock = MockServer::start().await;
    let state = pipeline_state(&mock, &[POST]).await;
    mount_plc(&mock).await;
    set_setting(&state, "backfill_concurrent_dids_per_pds", "1").await;
    // Both accounts answer with the budget spent, so whichever the job asks
    // first holds the other until the reset, in whatever order it takes them.
    // The pacer adds a second to the reset, so the hold is at least a second.
    let reset = chrono::Utc::now().timestamp() + 3;
    for did in ["did:plc:first", "did:plc:second"] {
        let value = serde_json::json!({"$type": POST, "text": did});
        let cid = crate::cid_verify::compute_record_cid(&value)
            .expect("cid")
            .to_string();
        Mock::given(method("GET"))
            .and(path("/xrpc/com.atproto.repo.listRecords"))
            .and(query_param("repo", did))
            .respond_with(
                ResponseTemplate::new(200)
                    .insert_header("ratelimit-limit", "3000")
                    .insert_header("ratelimit-remaining", "0")
                    .insert_header("ratelimit-reset", reset.to_string())
                    .set_body_json(serde_json::json!({
                        "records": [{"uri": format!("at://{did}/{POST}/r0"), "cid": cid, "value": value}]
                    })),
            )
            .expect(1)
            .mount(&mock)
            .await;
    }
    forbid_other_record_fetches(&mock).await;

    let job_id = create_backfill_job(
        &jobs(&state),
        Some(POST),
        &["did:plc:first".to_string(), "did:plc:second".to_string()],
    )
    .await
    .expect("create job");
    let started = std::time::Instant::now();
    run_to_end(&state, &job_id, DEFAULT_DISCOVERY_WINDOW).await;

    let job = job_row(&state, &job_id).await;
    assert_eq!((job.status.as_str(), job.processed_repos), ("completed", 2));
    assert!(
        started.elapsed() >= Duration::from_secs(1),
        "the second request waited for the reset: {:?}",
        started.elapsed()
    );
    assert_eq!(
        job_rate_limited(&state, &job_id).await,
        0,
        "no 429 was spent"
    );
}

/// While one PDS cools after a 429, every other PDS keeps fetching, even
/// with a job-wide cap of one request in flight: a request waiting out a
/// cooldown holds no permit.
#[tokio::test]
async fn other_pds_hosts_keep_flowing_while_one_cools() {
    let slow = MockServer::start().await;
    let fast = MockServer::start().await;
    let state = pipeline_state(&slow, &[POST]).await;
    set_setting(&state, "backfill_concurrent_pds", "1").await;
    set_setting(&state, "backfill_concurrent_dids_per_pds", "1").await;
    let (slow_pds, fast_pds) = (slow.uri(), fast.uri());
    Mock::given(method("GET"))
        .and(path_regex(r"^/did:plc:[a-z0-9]+$"))
        .respond_with(move |req: &wiremock::Request| {
            let did = req.url.path().trim_start_matches('/').to_string();
            let pds = if did == "did:plc:slow" {
                &slow_pds
            } else {
                &fast_pds
            };
            ResponseTemplate::new(200).set_body_json(did_doc(&did, pds))
        })
        .mount(&slow)
        .await;
    fail_records(
        &slow,
        "did:plc:slow",
        POST,
        ResponseTemplate::new(429).insert_header("retry-after", "4"),
        1,
    )
    .await;
    mount_records(&slow, "did:plc:slow", POST, 1).await;
    forbid_other_record_fetches(&slow).await;
    let fast_dids: Vec<String> = (0..20).map(|i| format!("did:plc:fast{i:02}")).collect();
    for did in &fast_dids {
        mount_records(&fast, did, POST, 1).await;
    }
    forbid_other_record_fetches(&fast).await;

    let mut dids = vec!["did:plc:slow".to_string()];
    dids.extend(fast_dids.iter().cloned());
    let job_id = create_backfill_job(&jobs(&state), Some(POST), &dids)
        .await
        .expect("create job");
    let started = std::time::Instant::now();
    let run = {
        let state = state.clone();
        let job_id = job_id.clone();
        tokio::spawn(async move { run_to_end(&state, &job_id, DEFAULT_DISCOVERY_WINDOW).await })
    };

    // Wait for the slow host's 429, then for the fast host to finish.
    let completed_on = |pds: String| {
        let state = state.clone();
        let job_id = job_id.clone();
        async move {
            crate::db::query_as::<(i64,)>(&adapt_sql(
                "SELECT COUNT(*) FROM happyview_backfill_completions WHERE job_id = ? AND pds_endpoint = ?",
                state.db_backend,
            ))
            .bind(&job_id)
            .bind(&pds)
            .fetch_one(&state.db)
            .await
            .expect("completions")
            .0
        }
    };
    let mut fast_done_at = None;
    while started.elapsed() < Duration::from_secs(4) {
        if completed_on(fast.uri()).await == 20 {
            fast_done_at = Some(started.elapsed());
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let fast_done_at = fast_done_at.expect("the fast PDS finished while the slow one cooled");
    assert_eq!(
        completed_on(slow.uri()).await,
        0,
        "the slow PDS is still cooling at {fast_done_at:?}"
    );
    assert_eq!(record_requests(&slow, "did:plc:slow").await, 1);

    run.await.expect("job");
    let job = job_row(&state, &job_id).await;
    assert_eq!(
        (job.status.as_str(), job.processed_repos),
        ("completed", 21)
    );
    assert!(started.elapsed() >= Duration::from_secs(4));
    assert_eq!(record_requests(&slow, "did:plc:slow").await, 2);
}

/// What `assert_pending_retries_requeue` seeds and checks, so it runs on
/// both backends with DIDs of its own.
async fn assert_pending_retries_requeue(
    state: &AppState,
    mock: &MockServer,
    tag: &str,
) -> Vec<String> {
    let job_id = format!("resumed-{tag}");
    seed_job(
        state,
        &job_id,
        Some(POST),
        "network",
        "resolving_and_fetching",
        2,
        true,
    )
    .await;
    // Pending retries an earlier version left behind, their units already
    // completed and gone from the queue: more than the window holds.
    let mut dids = Vec::new();
    for i in 0..30 {
        let did = format!("did:plc:p{i:02}{tag}");
        seed_failure(state, &job_id, &did, POST, "rate_limited", "pending", 1).await;
        mount_records(mock, &did, POST, 1).await;
        dids.push(did);
    }
    // One retry has already used two of its three attempts. If a restart
    // started it over, it would be tried again; it is given up instead.
    let worn = format!("did:plc:worn{tag}");
    seed_failure(
        state,
        &job_id,
        &worn,
        POST,
        "pds_server_error",
        "pending",
        2,
    )
    .await;
    fail_records(mock, &worn, POST, ResponseTemplate::new(503), 100).await;
    dids.push(worn.clone());
    // A row nobody should touch: it is another collection's, and given up.
    seed_failure(
        state,
        &job_id,
        &format!("did:plc:done{tag}"),
        POST,
        "repo_not_found",
        "failed",
        1,
    )
    .await;
    forbid_other_record_fetches(mock).await;

    // Sample the queue's size throughout the run.
    let done = Arc::new(AtomicBool::new(false));
    let peak = Arc::new(std::sync::atomic::AtomicI64::new(0));
    let sampler = {
        let (state, job_id, done, peak) = (
            state.clone(),
            job_id.clone(),
            Arc::clone(&done),
            Arc::clone(&peak),
        );
        tokio::spawn(async move {
            while !done.load(Ordering::Relaxed) {
                let n = count_for_job(&state, "happyview_backfill_queue", &job_id).await;
                peak.fetch_max(n, Ordering::Relaxed);
                tokio::time::sleep(Duration::from_millis(2)).await;
            }
        })
    };
    run_to_end(state, &job_id, 10).await;
    done.store(true, Ordering::Relaxed);
    sampler.await.expect("sampler");

    assert!(
        peak.load(Ordering::Relaxed) <= 10,
        "requeued retries count against the window: peak {}",
        peak.load(Ordering::Relaxed)
    );
    let job = job_row(state, &job_id).await;
    assert_eq!(
        (
            job.status.as_str(),
            job.total_repos,
            job.processed_repos,
            job.total_records
        ),
        ("completed", 31, 31, 30)
    );
    let set = failure_set(state, &job_id).await;
    assert_eq!(
        set.iter().filter(|r| r.4 == "recovered").count(),
        30,
        "{set:?}"
    );
    assert_eq!(
        set.iter()
            .find(|r| r.0 == worn)
            .map(|r| (r.3.as_str(), r.4.as_str())),
        Some(("pds_server_error", "failed"))
    );
    assert_eq!(failure_attempts(state, &job_id, &worn).await, 3);
    assert_eq!(
        record_requests(mock, &worn).await,
        1,
        "the third attempt was its last"
    );
    assert_eq!(
        set.iter().filter(|r| r.4 == "failed").count(),
        2,
        "the given-up row stays as it was"
    );
    dids.push(job_id);
    dids
}

/// HAP-476: on resume, pending retries are queued again a window's room at a
/// time, and keep their attempts. Before, all of them were queued at once
/// past the window (3,078,734 on one resume) with their attempts reset to 1.
#[tokio::test]
async fn pending_retries_are_queued_again_within_the_window_with_their_attempts() {
    let mock = MockServer::start().await;
    let state = pipeline_state(&mock, &[POST]).await;
    mount_plc(&mock).await;
    assert_pending_retries_requeue(&state, &mock, "s").await;
}

#[tokio::test]
async fn pending_retries_are_queued_again_within_the_window_with_their_attempts_on_postgres() {
    let mock = MockServer::start().await;
    let Some(state) = postgres_pipeline_state(&mock).await else {
        crate::test_support::unavailable(crate::test_support::NO_DATABASE);
        return;
    };
    mount_plc(&mock).await;
    let tag = Uuid::new_v4().simple().to_string();
    let mut seeded = assert_pending_retries_requeue(&state, &mock, &tag).await;
    let job_id = seeded.pop().expect("job id");
    let dids: Vec<&str> = seeded.iter().map(String::as_str).collect();
    delete_postgres_job(&state, &job_id, &dids).await;
}

/// A queue left larger than its window by an earlier version is worked
/// through with a bounded number of units in memory, and nothing new is
/// queued until it is below the window.
#[tokio::test]
async fn an_oversized_queue_drains_before_anything_new_is_queued() {
    let mock = MockServer::start().await;
    let state = pipeline_state(&mock, &[POST]).await;
    mount_plc(&mock).await;
    seed_job(
        &state,
        "oversized",
        Some(POST),
        "network",
        "resolving_and_fetching",
        2,
        true,
    )
    .await;
    let pds = mock.uri();
    for i in 0..40 {
        let did = format!("did:plc:q{i:02}");
        seed_unit(&state, "oversized", POST, &did, Some(&pds)).await;
        mount_records(&mock, &did, POST, 1).await;
    }
    crate::db::query("UPDATE happyview_backfill_jobs SET total_repos = 40 WHERE id = 'oversized'")
        .execute(&state.db)
        .await
        .expect("seed total");
    for i in 0..5 {
        let did = format!("did:plc:r{i:02}");
        seed_failure(
            &state,
            "oversized",
            &did,
            POST,
            "rate_limited",
            "pending",
            1,
        )
        .await;
        mount_records(&mock, &did, POST, 1).await;
    }
    forbid_other_record_fetches(&mock).await;

    // Record the queue's size each time a requeued unit first appears.
    let done = Arc::new(AtomicBool::new(false));
    let first_requeue_at = Arc::new(std::sync::atomic::AtomicI64::new(-1));
    let sampler = {
        let (state, done, seen) = (
            state.clone(),
            Arc::clone(&done),
            Arc::clone(&first_requeue_at),
        );
        tokio::spawn(async move {
            while !done.load(Ordering::Relaxed) && seen.load(Ordering::Relaxed) < 0 {
                let (requeued, queued): (i64, i64) = crate::db::query_as(
                    "SELECT (SELECT COUNT(*) FROM happyview_backfill_queue WHERE job_id = 'oversized' AND did LIKE 'did:plc:r%'), \
                            (SELECT COUNT(*) FROM happyview_backfill_queue WHERE job_id = 'oversized')",
                )
                .fetch_one(&state.db)
                .await
                .expect("sample");
                if requeued > 0 {
                    seen.store(queued, Ordering::Relaxed);
                }
                tokio::time::sleep(Duration::from_millis(2)).await;
            }
        })
    };
    run_to_end(&state, "oversized", 10).await;
    done.store(true, Ordering::Relaxed);
    sampler.await.expect("sampler");

    let at = first_requeue_at.load(Ordering::Relaxed);
    assert!(
        (0..=10).contains(&at),
        "retries were queued again only once the queue was within its window: {at}"
    );
    let job = job_row(&state, "oversized").await;
    assert_eq!(
        (job.status.as_str(), job.total_repos, job.processed_repos),
        ("completed", 45, 45)
    );
}

#[test]
fn the_dispatcher_holds_a_bounded_number_of_units() {
    let mut waiting = WaitingUnits::new(3);
    for i in 0..3 {
        assert!(waiting.has_room());
        waiting.push(
            "https://pds.test".to_string(),
            WorkUnit::new(format!("did:plc:{i}"), POST),
        );
    }
    assert!(!waiting.has_room(), "a full buffer receives nothing more");
    assert_eq!(waiting.len(), 3);

    assert_eq!(
        waiting_cap(&bounded_queue("w")),
        DEFAULT_DISCOVERY_WINDOW as usize
    );
    let tiny = JobQueue {
        window: Arc::new(QueueWindow::new(5, 0)),
        ..bounded_queue("w")
    };
    assert_eq!(waiting_cap(&tiny), MIN_WAITING_UNITS);
    assert_eq!(
        waiting_cap(&JobQueue::legacy("w")),
        MAX_WAITING_UNITS,
        "a legacy job's window is unbounded; the buffer is not"
    );
}

#[test]
fn a_unit_is_identified_by_its_did_and_collection_alone() {
    let fresh = WorkUnit::new("did:plc:x", POST);
    let retried = WorkUnit {
        attempts: 2,
        retry_at: Some(1),
        ..WorkUnit::new("did:plc:x", POST)
    };
    assert_eq!(fresh, retried);
    let set: HashSet<WorkUnit> = [fresh, retried].into_iter().collect();
    assert_eq!(set.len(), 1);
}

/// A fixed-window rate limiter shared by several mock PDS hosts, as one
/// operator's rate-limit store keyed by client IP would be: `budget`
/// requests per `window_secs`, counted across every host, answering with
/// the atproto PDS's headers.
#[derive(Clone)]
struct SharedLimiter {
    budget: u64,
    window_secs: u64,
    state: Arc<std::sync::Mutex<(u64, u64)>>,
    rate_limited: Arc<std::sync::atomic::AtomicU64>,
    served: Arc<std::sync::atomic::AtomicU64>,
    /// The windows any 429 fell in.
    limited_windows: Arc<std::sync::Mutex<std::collections::BTreeSet<u64>>>,
}

impl SharedLimiter {
    fn new(budget: u64, window_secs: u64) -> Self {
        Self {
            budget,
            window_secs,
            state: Arc::new(std::sync::Mutex::new((0, 0))),
            rate_limited: Arc::default(),
            served: Arc::default(),
            limited_windows: Arc::default(),
        }
    }

    fn respond(&self, req: &wiremock::Request) -> ResponseTemplate {
        let now = chrono::Utc::now().timestamp() as u64;
        let window = now - now % self.window_secs;
        let reset = window + self.window_secs;
        let used = {
            let mut st = self.state.lock().unwrap();
            if st.0 != window {
                *st = (window, 0);
            }
            st.1 += 1;
            st.1
        };
        let remaining = self.budget.saturating_sub(used);
        let headers = |t: ResponseTemplate| {
            t.insert_header("ratelimit-limit", self.budget.to_string())
                .insert_header("ratelimit-remaining", remaining.to_string())
                .insert_header("ratelimit-reset", reset.to_string())
        };
        if used > self.budget {
            self.rate_limited.fetch_add(1, Ordering::Relaxed);
            self.limited_windows.lock().unwrap().insert(window);
            return headers(ResponseTemplate::new(429))
                .insert_header("retry-after", (reset - now).to_string());
        }
        self.served.fetch_add(1, Ordering::Relaxed);
        let did = req
            .url
            .query_pairs()
            .find(|(k, _)| k == "repo")
            .map(|(_, v)| v.to_string())
            .unwrap_or_default();
        let value = serde_json::json!({"$type": POST, "text": did});
        let cid = crate::cid_verify::compute_record_cid(&value)
            .expect("cid")
            .to_string();
        headers(ResponseTemplate::new(200)).set_body_json(serde_json::json!({
            "records": [{"uri": format!("at://{did}/{POST}/r0"), "cid": cid, "value": value}]
        }))
    }
}

/// The concurrency [`crawl_hosts_sharing_one_budget`] runs at. A domain's
/// gate lets their product through at once.
const SHARED_PDS: u64 = 6;
const SHARED_DIDS_PER_PDS: u64 = 3;

/// Every host of a rate-limit domain shares one budget, behind one limiter.
/// Returns the job's 429s, the fetches the limiter served, and how many of
/// the limiter's windows had a 429 in them.
async fn crawl_hosts_sharing_one_budget(domains: &str) -> (u64, u64, usize) {
    const HOSTS: usize = 6;
    const UNITS_PER_HOST: usize = 6;
    let mut servers = Vec::new();
    for _ in 0..HOSTS {
        servers.push(MockServer::start().await);
    }
    let state = pipeline_state(&servers[0], &[POST]).await;
    set_setting(&state, "backfill_rate_limit_domains", domains).await;
    set_setting(&state, "backfill_concurrent_pds", &SHARED_PDS.to_string()).await;
    set_setting(
        &state,
        "backfill_concurrent_dids_per_pds",
        &SHARED_DIDS_PER_PDS.to_string(),
    )
    .await;
    let uris: Vec<String> = servers.iter().map(MockServer::uri).collect();
    Mock::given(method("GET"))
        .and(path_regex(r"^/did:plc:[a-z0-9]+$"))
        .respond_with(move |req: &wiremock::Request| {
            let did = req.url.path().trim_start_matches('/').to_string();
            // did:plc:h{host}u{unit}
            let host: usize = did["did:plc:h".len()..did.find('u').unwrap()]
                .parse()
                .unwrap();
            ResponseTemplate::new(200).set_body_json(did_doc(&did, &uris[host]))
        })
        .mount(&servers[0])
        .await;
    let limiter = SharedLimiter::new(10, 2);
    for server in &servers {
        let limiter = limiter.clone();
        Mock::given(method("GET"))
            .and(path("/xrpc/com.atproto.repo.listRecords"))
            .respond_with(move |req: &wiremock::Request| limiter.respond(req))
            .mount(server)
            .await;
    }
    let dids: Vec<String> = (0..UNITS_PER_HOST)
        .flat_map(|u| (0..HOSTS).map(move |h| format!("did:plc:h{h}u{u}")))
        .collect();
    let job_id = create_backfill_job(&jobs(&state), Some(POST), &dids)
        .await
        .expect("create job");
    run_to_end(&state, &job_id, DEFAULT_DISCOVERY_WINDOW).await;

    let job = job_row(&state, &job_id).await;
    let total = (HOSTS * UNITS_PER_HOST) as i32;
    assert_eq!(
        (job.status.as_str(), job.processed_repos, job.total_records),
        ("completed", total, total)
    );
    assert!(failure_set(&state, &job_id).await.is_empty());
    let rate_limited = limiter.rate_limited.load(Ordering::Relaxed);
    assert_eq!(job_rate_limited(&state, &job_id).await, rate_limited as i64);
    let limited_windows = limiter.limited_windows.lock().unwrap().len();
    (
        rate_limited,
        limiter.served.load(Ordering::Relaxed),
        limited_windows,
    )
}

/// Hosts sharing one budget are paced to it together: one gate for the
/// domain, so the budget runs out once, at the start.
/// Paced one host at a time, each spends the budget as its own.
///
/// What tells the two apart is how often the budget runs out, not how many
/// requests meet it when it does. The gate learns the budget is spent from a
/// response, so every request already through it can still meet a 429: up
/// to its whole in-flight cap, `backfill_concurrent_pds` times
/// `backfill_concurrent_dids_per_pds`, on a runner slow enough. One gate
/// then holds every host until the reset; a gate per host runs the shared
/// budget out window after window.
#[tokio::test]
async fn hosts_sharing_one_budget_are_paced_together_without_a_429_storm() {
    const IN_FLIGHT: u64 = SHARED_PDS * SHARED_DIDS_PER_PDS;
    // Every mock host is 127.0.0.1, so this puts them all in one domain.
    let (shared, served, shared_windows) = crawl_hosts_sharing_one_budget("127.0.0.1").await;
    assert_eq!(served, 36);
    let (separate, _, separate_windows) = crawl_hosts_sharing_one_budget("none").await;
    assert!(
        shared_windows < separate_windows && shared <= IN_FLIGHT * shared_windows as u64,
        "one gate for the domain: {shared} 429s in {shared_windows} windows; \
         a gate per host: {separate} in {separate_windows}"
    );
}

/// DID lookups the mock PLC directory received.
async fn plc_requests(mock: &MockServer) -> usize {
    mock.received_requests()
        .await
        .unwrap_or_default()
        .iter()
        .filter(|r| r.url.path().starts_with("/did:plc:"))
        .count()
}

/// A 429 from the PLC directory holds every lookup until its Retry-After,
/// so a resolver re-resolving a large requeued backlog backs off instead of
/// sending the rest of its lookups through the limit.
#[tokio::test]
async fn a_plc_rate_limit_holds_every_lookup_until_retry_after() {
    let mock = MockServer::start().await;
    let state = pipeline_state(&mock, &[POST]).await;
    set_setting(&state, "backfill_concurrent_resolution", "1").await;
    Mock::given(method("GET"))
        .and(path_regex(r"^/did:plc:[a-z0-9]+$"))
        .respond_with(ResponseTemplate::new(429).insert_header("retry-after", "2"))
        .up_to_n_times(1)
        .with_priority(1)
        .mount(&mock)
        .await;
    mount_plc(&mock).await;
    let dids: Vec<String> = (0..10).map(|i| format!("did:plc:lookup{i}")).collect();
    for did in &dids {
        mount_records(&mock, did, POST, 1).await;
    }
    forbid_other_record_fetches(&mock).await;
    let job_id = create_backfill_job(&jobs(&state), Some(POST), &dids)
        .await
        .expect("create job");
    let run = {
        let state = state.clone();
        let job_id = job_id.clone();
        tokio::spawn(async move { run_to_end(&state, &job_id, DEFAULT_DISCOVERY_WINDOW).await })
    };
    tokio::time::sleep(Duration::from_millis(1500)).await;
    assert_eq!(
        plc_requests(&mock).await,
        1,
        "no lookup is sent while the directory's Retry-After holds"
    );
    run.await.expect("job");
    let job = job_row(&state, &job_id).await;
    assert_eq!(
        (job.status.as_str(), job.processed_repos),
        ("completed", 10)
    );
    assert_eq!(plc_requests(&mock).await, 11);
}

/// A pause lands while every request is waiting out a long rate limit, and
/// the job stops within moments rather than at the limit's reset.
#[tokio::test]
async fn a_pause_during_a_long_cooldown_stops_the_job_promptly() {
    let mock = MockServer::start().await;
    let state = pipeline_state(&mock, &[POST]).await;
    mount_plc(&mock).await;
    fail_records(
        &mock,
        "did:plc:held",
        POST,
        ResponseTemplate::new(429).insert_header("retry-after", "300"),
        1,
    )
    .await;
    let job_id = create_backfill_job(&jobs(&state), Some(POST), &["did:plc:held".to_string()])
        .await
        .expect("create job");
    let pauser = {
        let (state, job_id, mock_uri) = (state.clone(), job_id.clone(), mock.uri());
        let _ = mock_uri;
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(500)).await;
            request_pause(&jobs(&state), &job_id).await;
        })
    };
    let started = std::time::Instant::now();
    run_to_end(&state, &job_id, DEFAULT_DISCOVERY_WINDOW).await;
    pauser.await.expect("pauser");
    assert!(
        started.elapsed() < Duration::from_secs(10),
        "the pause did not wait out the 300 s limit: {:?}",
        started.elapsed()
    );
    let job = job_row(&state, &job_id).await;
    assert_eq!((job.status.as_str(), job.processed_repos), ("paused", 0));
    assert!(
        failure_set(&state, &job_id).await.is_empty(),
        "a 429 is not a failure"
    );
    assert_eq!(
        count_for_job(&state, "happyview_backfill_queue", &job_id).await,
        1,
        "the unit stays queued"
    );
}

/// A PDS that keeps failing goes down: its units are given up without a
/// request each, as retryable failures retry-failed can pick up, and the
/// job finishes instead of backing off once per unit.
#[tokio::test]
async fn a_failing_pds_goes_down_and_gives_its_units_up_quickly() {
    let mock = MockServer::start().await;
    let state = pipeline_state(&mock, &[POST]).await;
    set_setting(&state, "backfill_concurrent_dids_per_pds", "1").await;
    mount_plc(&mock).await;
    Mock::given(method("GET"))
        .and(path("/xrpc/com.atproto.repo.listRecords"))
        .respond_with(ResponseTemplate::new(503))
        .mount(&mock)
        .await;
    let dids: Vec<String> = (0..20).map(|i| format!("did:plc:dead{i:02}")).collect();
    let job_id = create_backfill_job(&jobs(&state), Some(POST), &dids)
        .await
        .expect("create job");
    run_to_end(&state, &job_id, DEFAULT_DISCOVERY_WINDOW).await;

    let job = job_row(&state, &job_id).await;
    assert_eq!(
        (job.status.as_str(), job.processed_repos),
        ("completed", 20)
    );
    let set = failure_set(&state, &job_id).await;
    assert_eq!(set.len(), 20);
    assert!(
        set.iter()
            .all(|r| r.3 == "pds_server_error" && r.4 == "failed"),
        "{set:?}"
    );
    let requests = mock
        .received_requests()
        .await
        .unwrap_or_default()
        .iter()
        .filter(|r| r.url.path() == "/xrpc/com.atproto.repo.listRecords")
        .count();
    assert!(
        requests < 20,
        "once down, units are given up without a request each: {requests} requests"
    );
}
