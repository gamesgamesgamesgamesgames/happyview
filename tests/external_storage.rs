//! An external `RecordStorage` claiming collections: every record read and
//! write for a claimed collection goes to it, through `state.records`, and
//! nothing for it lands in the local tables. Runs on in-memory SQLite: the
//! instance and the fake storage each have their own database.

mod common;

use std::sync::Arc;
use std::sync::atomic::Ordering;

use axum::body::Body;
use axum::http::{Request, StatusCode};
use happyview::AppState;
use happyview::db::DatabaseBackend;
use happyview::plugin::library::LibraryCallContext;
use happyview::plugin::{LoadedPlugin, PluginInfo, PluginManifest, PluginSource};
use happyview::record_store::{PreparedRecord, RecordStore};
use happyview_provider::{
    Action, Delta, IngestOutcome, Origin, RecordEvent, RecordKey, RecordStorage, SourceEvent,
};
use http_body_util::BodyExt;
use serde_json::{Value, json};
use tower::ServiceExt;

use common::echo_interpreter;
use common::fake_storage::FakeStorage;

/// Claimed by the fake storage.
const CLAIMED: &str = "games.gamesgamesgamesgames.game";
const CLAIMED_QUERY: &str = "games.gamesgamesgamesgames.listGames";
/// Stored locally.
const LOCAL: &str = "app.local.note";
const LOCAL_QUERY: &str = "app.local.listNotes";
const DID: &str = "did:plc:extstore";
const ADMIN: &str = "did:plc:extadmin";

fn uri(collection: &str, rkey: &str) -> String {
    format!("at://{DID}/{collection}/{rkey}")
}

fn key(collection: &str, rkey: &str) -> RecordKey {
    RecordKey {
        did: DID.to_string(),
        collection: collection.to_string(),
        rkey: rkey.to_string(),
    }
}

fn prepared(collection: &str, rkey: &str, body: Value) -> PreparedRecord {
    PreparedRecord {
        did: DID.to_string(),
        collection: collection.to_string(),
        rkey: rkey.to_string(),
        record_json: body.to_string(),
        cid: format!("cid-{rkey}"),
        rev: None,
    }
}

fn cid_of(body: &Value) -> String {
    happyview::cid_verify::compute_record_cid(body)
        .expect("cid")
        .to_string()
}

fn tid(n: i64) -> String {
    happyview::tid::tid_from_unix_microseconds(1_700_000_000_000_000 + n)
}

fn record_event(
    collection: &str,
    rkey: &str,
    action: Action,
    body: Option<Value>,
    rev: Option<String>,
    stored: bool,
) -> SourceEvent {
    SourceEvent::Record(RecordEvent {
        key: key(collection, rkey),
        action,
        cid: body.as_ref().map(cid_of),
        rev,
        body,
        time_us: None,
        origin: Origin::Live,
        stored,
    })
}

fn record_lexicon(id: &str) -> Value {
    json!({
        "lexicon": 1,
        "id": id,
        "defs": {"main": {"type": "record", "key": "tid",
            "record": {"type": "object", "properties": {"text": {"type": "string"}}}}}
    })
}

fn query_lexicon(id: &str) -> Value {
    json!({
        "lexicon": 1,
        "id": id,
        "defs": {"main": {"type": "query",
            "parameters": {"type": "params", "properties": {"limit": {"type": "integer"}}},
            "output": {"encoding": "application/json"}}}
    })
}

async fn put_lexicon(state: &AppState, lexicon: Value) {
    state
        .lexicons
        .put_manual(
            &state.db,
            state.db_backend,
            happyview::catalog::LexiconWrite {
                lexicon_json: lexicon,
                backfill: false,
                token_cost: None,
                rate_limited: true,
                authority_did: None,
                indexed: true,
            },
        )
        .await
        .expect("store a lexicon");
}

/// An instance on its own in-memory SQLite database with both collections'
/// lexicons and an admin, its record store routed to `storage` when given.
async fn instance(storage: Option<Arc<FakeStorage>>) -> AppState {
    let pool = happyview::test_support::migrated_memory_pool().await;
    let mut state = happyview::test_support::test_state_with_pool_on(pool, DatabaseBackend::Sqlite);
    if let Some(storage) = storage {
        state.records = state.records.clone().with_external(storage);
    }
    state.config.session_secret = "test-session-secret-0123456789abcdef".into();
    state
        .domain_cache
        .insert(happyview::domain::Domain {
            id: uuid::Uuid::new_v4().to_string(),
            url: "http://127.0.0.1:0".to_string(),
            is_primary: true,
            created_at: happyview::db::now_rfc3339(),
            updated_at: happyview::db::now_rfc3339(),
        })
        .await;
    for (record, query) in [(CLAIMED, CLAIMED_QUERY), (LOCAL, LOCAL_QUERY)] {
        put_lexicon(&state, record_lexicon(record)).await;
        put_lexicon(&state, query_lexicon(query)).await;
    }
    happyview::db::query(
        "INSERT INTO happyview_users (id, did, is_super, created_at) VALUES (?, ?, 1, ?)",
    )
    .bind(uuid::Uuid::new_v4().to_string())
    .bind(ADMIN)
    .bind(happyview::db::now_rfc3339())
    .execute(&state.db)
    .await
    .expect("seed the admin");
    state
}

async fn send(state: &AppState, request: Request<Body>) -> (StatusCode, Value) {
    let response = happyview::server::router(state.clone())
        .oneshot(request)
        .await
        .expect("request");
    let status = response.status();
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    (
        status,
        serde_json::from_slice(&bytes).unwrap_or(Value::Null),
    )
}

async fn get(state: &AppState, path: &str) -> (StatusCode, Value) {
    send(
        state,
        Request::get(path)
            .header("host", "127.0.0.1")
            .body(Body::empty())
            .unwrap(),
    )
    .await
}

async fn admin_delete(state: &AppState, uri: &str) -> (StatusCode, Value) {
    let (name, value) = common::auth::admin_cookie_header(ADMIN, &state.cookie_key);
    send(
        state,
        Request::delete(format!("/admin/records?uri={uri}"))
            .header("host", "127.0.0.1")
            .header(name, value)
            .body(Body::empty())
            .unwrap(),
    )
    .await
}

/// Rows in the instance's own record table, whatever the routing.
async fn local_rows(state: &AppState) -> i64 {
    happyview::db::query_scalar::<i64>("SELECT COUNT(*) FROM happyview_records_v2")
        .fetch_one(&state.db)
        .await
        .expect("count local rows")
}

async fn install_script(state: &AppState, trigger: &str, body: &str) {
    state
        .scripts
        .put_manual(
            &state.db,
            state.db_backend,
            happyview::catalog::ScriptWrite {
                id: trigger.to_string(),
                script_type: "lua".to_string(),
                body: body.to_string(),
                description: None,
            },
        )
        .await
        .expect("install script");
}

#[tokio::test]
async fn a_claimed_collection_is_read_from_the_external_storage() {
    let storage = Arc::new(FakeStorage::claiming(&[CLAIMED]).await);
    storage
        .seed(&[prepared(CLAIMED, "g1", json!({"text": "elsewhere"}))])
        .await;
    let state = instance(Some(storage.clone())).await;

    let (status, body) = get(
        &state,
        &format!("/xrpc/{CLAIMED_QUERY}?uri={}", uri(CLAIMED, "g1")),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["record"]["text"], "elsewhere");

    let listed = state
        .records
        .list_recent(CLAIMED, None, 20, 0)
        .await
        .unwrap();
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].uri, uri(CLAIMED, "g1"));

    assert_eq!(state.records.count_collection(CLAIMED).await.unwrap(), 1);
    assert_eq!(local_rows(&state).await, 0);
}

#[tokio::test]
async fn a_script_write_to_a_claimed_collection_is_a_pending_delta() {
    let storage = Arc::new(FakeStorage::claiming(&[CLAIMED]).await);
    let state = instance(Some(storage.clone())).await;
    // A script's PDS write lands in the index the way the PDS echo would.
    let mut written = prepared(
        CLAIMED,
        "w1",
        json!({"$type": CLAIMED, "title": "Pending", "createdAt": "2026-01-02T03:04:05.000Z"}),
    );
    written.cid = "bafy-pending".to_string();
    state
        .records
        .write_local(happyview::record_store::WriteKind::Echoed, &written)
        .await
        .unwrap();
    let body = json!({"uri": uri(CLAIMED, "w1"), "cid": written.cid});

    let deltas = storage.deltas();
    assert_eq!(deltas.len(), 1, "{deltas:?}");
    let (key, delta, for_rev) = &deltas[0];
    assert_eq!(key.uri(), body["uri"].as_str().unwrap());
    assert_eq!((key.did.as_str(), key.collection.as_str()), (DID, CLAIMED));
    assert_eq!(for_rev, &None);
    let Delta::Pending {
        cid,
        body: pending,
        created_at_us,
        ..
    } = delta
    else {
        panic!("not a pending delta: {delta:?}");
    };
    assert_eq!(cid, body["cid"].as_str().unwrap());
    let pending: Value = serde_json::from_str(pending).unwrap();
    assert_eq!(pending["title"], "Pending");
    assert_eq!(pending["$type"], CLAIMED);
    assert_eq!(*created_at_us, 1_767_323_045_000_000);
    assert_eq!(local_rows(&state).await, 0);
}

#[tokio::test]
async fn an_admin_delete_of_a_claimed_record_is_a_hide_delta() {
    let storage = Arc::new(FakeStorage::claiming(&[CLAIMED]).await);
    storage
        .seed(&[prepared(CLAIMED, "g1", json!({"text": "elsewhere"}))])
        .await;
    let state = instance(Some(storage.clone())).await;

    let (status, body) = admin_delete(&state, &uri(CLAIMED, "g1")).await;
    assert_eq!(status, StatusCode::NO_CONTENT, "{body}");
    assert_eq!(
        storage.deltas(),
        vec![(key(CLAIMED, "g1"), Delta::Hide, None)]
    );
}

/// A claimed delete clears this instance's delta unconditionally: a
/// Replace left on the deleted record does not outlive it, so a re-create
/// of the same key is served as the store holds it, not as the old hook
/// rewrote it.
#[tokio::test]
async fn a_claimed_delete_clears_the_delta_so_a_recreate_is_served_fresh() {
    let storage = Arc::new(FakeStorage::applying(&[CLAIMED]).await);
    let state = instance(Some(storage.clone())).await;
    let at = uri(CLAIMED, "r1");
    let served = |state: AppState| {
        let at = at.clone();
        async move {
            state
                .records
                .get(&at)
                .await
                .expect("read the record")
                .map(|record| {
                    serde_json::from_str::<Value>(&record.record).unwrap()["text"].clone()
                })
        }
    };

    storage
        .store(PreparedRecord {
            rev: Some(tid(1)),
            ..prepared(CLAIMED, "r1", json!({"text": "old"}))
        })
        .await;
    // A hook replaced the stored body.
    storage
        .apply_delta(
            &key(CLAIMED, "r1"),
            Delta::Replace {
                cid: "cid-hooked".to_string(),
                rev: Some(tid(1)),
                body: json!({"text": "hooked"}).to_string(),
            },
            Some(&tid(1)),
        )
        .await
        .unwrap();
    assert_eq!(served(state.clone()).await, Some(json!("hooked")));

    // The store's feed removes the record, then delivers the delete.
    storage.unstore(&at).await;
    let outcome = happyview::ingest::apply(
        &state,
        record_event(CLAIMED, "r1", Action::Delete, None, Some(tid(2)), true),
    )
    .await;
    assert_eq!(outcome, IngestOutcome::Matched);
    assert_eq!(
        storage.deltas().last(),
        Some(&(key(CLAIMED, "r1"), Delta::Proceed, None)),
        "the delete's clear is unconditional"
    );
    assert_eq!(
        storage.overlay(&at),
        None,
        "the Replace went with the record"
    );
    assert_eq!(served(state.clone()).await, None);

    // Re-created under the same key: the store serves the new body.
    storage
        .store(PreparedRecord {
            rev: Some(tid(3)),
            ..prepared(CLAIMED, "r1", json!({"text": "new"}))
        })
        .await;
    assert_eq!(served(state.clone()).await, Some(json!("new")));
    assert_eq!(local_rows(&state).await, 0);
}

/// A delete hook that returns nil asks to keep a record its storage has
/// deleted, which can't be done. That warns in the event log: once per
/// collection per hour with a count, or every time under verbose logging.
#[tokio::test]
async fn an_ignored_keep_on_delete_warns() {
    if !echo_interpreter::is_built() {
        eprintln!("skipping: {}", echo_interpreter::BUILD);
        return;
    }
    let storage = Arc::new(FakeStorage::claiming(&[CLAIMED]).await);
    let state = instance(Some(storage.clone())).await;
    state
        .plugin_registry
        .register(echo_interpreter::plugin("lua"))
        .await;
    install_script(&state, &format!("record.delete:{CLAIMED}"), "value:none").await;
    let warned = |state: AppState| async move {
        let rows: Vec<(String, String)> = happyview::db::query_as(
            "SELECT severity, detail FROM happyview_event_logs \
              WHERE event_type = 'record.skip_ignored' ORDER BY created_at, id",
        )
        .fetch_all(&state.db)
        .await
        .unwrap();
        rows.into_iter()
            .map(|(severity, detail)| {
                let detail: Value = serde_json::from_str(&detail).unwrap();
                (severity, detail["rkey"].clone(), detail["ignored"].clone())
            })
            .collect::<Vec<_>>()
    };
    let delete = |rkey: &str| record_event(CLAIMED, rkey, Action::Delete, None, Some(tid(2)), true);

    for rkey in ["d1", "d2", "d3"] {
        let outcome = happyview::ingest::apply(&state, delete(rkey)).await;
        assert_eq!(outcome, IngestOutcome::Matched, "the delete still applies");
    }
    assert_eq!(
        warned(state.clone()).await,
        [("warn".to_string(), json!("d1"), json!(1))],
        "one report for the collection, not one per delete"
    );

    state.verbose_event_logging.store(true, Ordering::Relaxed);
    for rkey in ["d4", "d5"] {
        let outcome = happyview::ingest::apply(&state, delete(rkey)).await;
        assert_eq!(outcome, IngestOutcome::Matched);
    }
    let rows = warned(state.clone()).await;
    assert_eq!(rows.len(), 3, "{rows:?}");
    assert_eq!(rows[1], ("warn".to_string(), json!("d4"), json!(1)));
    assert_eq!(rows[2], ("warn".to_string(), json!("d5"), json!(1)));
}

#[tokio::test]
async fn a_stored_event_writes_only_the_hook_delta() {
    if !echo_interpreter::is_built() {
        happyview::test_support::unavailable(echo_interpreter::BUILD);
        return;
    }
    let storage = Arc::new(FakeStorage::claiming(&[CLAIMED]).await);
    let state = instance(Some(storage.clone())).await;
    state
        .plugin_registry
        .register(echo_interpreter::plugin("lua"))
        .await;
    let body = json!({"$type": CLAIMED, "text": "arrived"});
    let cid = cid_of(&body);

    // Skip: the record hook returns nil.
    install_script(&state, &format!("record.create:{CLAIMED}"), "value:none").await;
    let outcome = happyview::ingest::apply(
        &state,
        record_event(
            CLAIMED,
            "s1",
            Action::Create,
            Some(body.clone()),
            Some(tid(1)),
            true,
        ),
    )
    .await;
    assert_eq!(outcome, IngestOutcome::Skipped);

    // Replace: the record hook returns a body of its own.
    install_script(
        &state,
        &format!("record.create:{CLAIMED}"),
        r#"returns:{"text":"hooked"}"#,
    )
    .await;
    let outcome = happyview::ingest::apply(
        &state,
        record_event(
            CLAIMED,
            "s2",
            Action::Create,
            Some(body.clone()),
            Some(tid(2)),
            true,
        ),
    )
    .await;
    assert_eq!(outcome, IngestOutcome::Matched);

    // Proceed: no hook for updates.
    let outcome = happyview::ingest::apply(
        &state,
        record_event(
            CLAIMED,
            "s3",
            Action::Update,
            Some(body.clone()),
            Some(tid(3)),
            true,
        ),
    )
    .await;
    assert_eq!(outcome, IngestOutcome::Matched);

    // A batch takes the same path and writes nothing locally either.
    let batch = happyview::ingest::apply_batch(
        &state,
        vec![record_event(
            CLAIMED,
            "s4",
            Action::Update,
            Some(body.clone()),
            Some(tid(4)),
            true,
        )],
    )
    .await;
    assert_eq!(batch.outcomes, vec![IngestOutcome::Matched]);

    // A delete clears this instance's delta, unconditionally.
    let outcome = happyview::ingest::apply(
        &state,
        record_event(CLAIMED, "s1", Action::Delete, None, Some(tid(5)), true),
    )
    .await;
    assert_eq!(outcome, IngestOutcome::Matched);

    // Only the claiming store's own feed may deliver its records.
    let outcome = happyview::ingest::apply(
        &state,
        record_event(
            CLAIMED,
            "s6",
            Action::Create,
            Some(body.clone()),
            Some(tid(6)),
            false,
        ),
    )
    .await;
    assert_eq!(outcome, IngestOutcome::Invalid);

    assert_eq!(
        storage.deltas(),
        vec![
            (key(CLAIMED, "s1"), Delta::Hide, Some(tid(1))),
            (
                key(CLAIMED, "s2"),
                Delta::Replace {
                    cid: cid.clone(),
                    rev: Some(tid(2)),
                    body: r#"{"text":"hooked"}"#.to_string(),
                },
                Some(tid(2)),
            ),
            (key(CLAIMED, "s3"), Delta::Proceed, Some(tid(3))),
            (key(CLAIMED, "s4"), Delta::Proceed, Some(tid(4))),
            // Unconditionally: whatever rev the delta was made at.
            (key(CLAIMED, "s1"), Delta::Proceed, None),
        ]
    );
    assert_eq!(local_rows(&state).await, 0);
}

#[tokio::test]
async fn plugin_queries_read_claimed_collections_from_the_route() {
    let storage = Arc::new(FakeStorage::claiming(&[CLAIMED]).await);
    storage
        .seed(&[
            prepared(CLAIMED, "g1", json!({"text": "one"})),
            prepared(CLAIMED, "g2", json!({"text": "two"})),
        ])
        .await;
    let state = instance(Some(storage.clone())).await;
    // A local record of the claimed collection, which no read may see.
    RecordStore::new(state.db.clone(), state.db_backend)
        .write_network(
            &state.db,
            &[prepared(CLAIMED, "stale", json!({"text": "local"}))],
        )
        .await
        .unwrap();
    let plugin = happyview::plugin::loader::load_from_file(std::path::Path::new(
        "tests/fixtures/sdk_objects",
    ))
    .await
    .expect("sdk_objects fixture not built");
    state.plugin_registry.install(plugin).await.unwrap();
    let call = |function: &'static str, args: Vec<Value>| {
        let state = state.clone();
        async move {
            state
                .plugin_executor()
                .call_library(
                    "sdk_objects",
                    function,
                    &args,
                    &LibraryCallContext::default(),
                    0,
                )
                .await
                .unwrap_or_else(|e| panic!("{function}: {e}"))
        }
    };

    let page = call("records_query", vec![json!({"collection": CLAIMED})]).await;
    let mut uris: Vec<String> = page["records"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| r["uri"].as_str().unwrap().to_string())
        .collect();
    uris.sort();
    assert_eq!(uris, vec![uri(CLAIMED, "g1"), uri(CLAIMED, "g2")]);
    assert_eq!(
        call("records_count", vec![json!({"collection": CLAIMED})]).await,
        json!(2)
    );
    let got = call("records_get", vec![json!(uri(CLAIMED, "g2"))]).await;
    assert_eq!(got["record"]["text"], "two");
    assert_eq!(
        call("records_get", vec![json!(uri(CLAIMED, "stale"))]).await,
        Value::Null
    );
    let found = call(
        "records_search",
        vec![json!({"collection": CLAIMED, "field": "text", "query": "on"})],
    )
    .await;
    assert_eq!(found.as_array().unwrap().len(), 1);
    assert_eq!(found[0]["uri"], uri(CLAIMED, "g1"));
}

#[tokio::test]
async fn external_storage_down_is_503_and_local_reads_work() {
    let storage = Arc::new(FakeStorage::claiming(&[CLAIMED]).await);
    storage
        .seed(&[prepared(CLAIMED, "g1", json!({"text": "elsewhere"}))])
        .await;
    let state = instance(Some(storage.clone())).await;
    state
        .records
        .write_network(&state.db, &[prepared(LOCAL, "n1", json!({"text": "here"}))])
        .await
        .unwrap();
    storage.down.store(true, Ordering::SeqCst);

    let path = format!("/xrpc/{CLAIMED_QUERY}?uri={}", uri(CLAIMED, "g1"));
    let (status, body) = get(&state, &path).await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{path}: {body}");
    assert_eq!(
        body,
        json!({"error": "ServiceUnavailable", "message": "the record store is unavailable"})
    );
    assert!(
        state
            .records
            .list_recent(CLAIMED, None, 20, 0)
            .await
            .is_err()
    );

    let (status, body) = get(
        &state,
        &format!("/xrpc/{LOCAL_QUERY}?uri={}", uri(LOCAL, "n1")),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["record"]["text"], "here");
    let listed = state.records.list_recent(LOCAL, None, 20, 0).await.unwrap();
    assert_eq!(listed.len(), 1);
}

/// The real Lua interpreter plugin, registered on `state` with the
/// `sdk_objects` library (`require("objects")`) and the `sdk_caller` one
/// (`require("caller")`), whose record reads and index writes go through the
/// host's record imports; `false` when `HAPPYVIEW_LUA_PLUGIN` does not name
/// the interpreter.
async fn register_lua(state: &AppState) -> bool {
    let Some(dir) = common::lua_plugin::plugin_dir() else {
        return false;
    };
    let plugin = happyview::plugin::loader::load_from_file(&dir)
        .await
        .expect("the Lua plugin should load");
    state.plugin_registry.register(plugin).await;
    for fixture in ["sdk_objects", "sdk_caller"] {
        let library = happyview::plugin::loader::load_from_file(
            &std::path::Path::new("tests/fixtures").join(fixture),
        )
        .await
        .unwrap_or_else(|e| panic!("{fixture} fixture not built: {e}"));
        state.plugin_registry.install(library).await.unwrap();
    }
    true
}

/// `CLAIMED_QUERY` answered by a Lua script whose `handle` body is `body`.
async fn install_query_script(state: &AppState, body: &str) {
    install_script(
        state,
        &format!("xrpc.query:{CLAIMED_QUERY}"),
        &format!(
            "local objects = require(\"objects\")\n\
             local caller = require(\"caller\")\n\
             function handle(input, ctx)\n{body}\nend"
        ),
    )
    .await;
}

/// The 503 a request answers while the claimed collection's storage is down.
fn assert_storage_unavailable(status: StatusCode, body: &Value) {
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{body}");
    assert_eq!(
        body,
        &json!({"error": "ServiceUnavailable", "message": "the record store is unavailable"})
    );
}

/// A script's read of a claimed collection answers the same 503 as the
/// default query does while the storage is down, not a script failure.
#[tokio::test]
async fn a_script_read_of_a_claimed_collection_answers_503_while_its_storage_is_down() {
    let storage = Arc::new(FakeStorage::claiming(&[CLAIMED]).await);
    storage
        .seed(&[prepared(CLAIMED, "g1", json!({"text": "elsewhere"}))])
        .await;
    let state = instance(Some(storage.clone())).await;
    if !register_lua(&state).await {
        return;
    }
    install_query_script(
        &state,
        &format!("return objects.records_query({{ collection = \"{CLAIMED}\" }})"),
    )
    .await;

    let (status, body) = get(&state, &format!("/xrpc/{CLAIMED_QUERY}")).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["records"][0]["uri"], uri(CLAIMED, "g1"));

    storage.down.store(true, Ordering::SeqCst);
    let (status, body) = get(&state, &format!("/xrpc/{CLAIMED_QUERY}")).await;
    assert_storage_unavailable(status, &body);
}

/// A script's index write to a claimed collection is a delta on the
/// storage, and answers 503 while the storage is down.
#[tokio::test]
async fn a_script_index_write_to_a_claimed_collection_answers_503_while_its_storage_is_down() {
    let storage = Arc::new(FakeStorage::claiming(&[CLAIMED]).await);
    let state = instance(Some(storage.clone())).await;
    if !register_lua(&state).await {
        return;
    }
    install_query_script(
        &state,
        &format!(
            "return caller.index_put({{ collection = \"{CLAIMED}\", rkey = \"w1\", \
             did = \"{DID}\", record = {{ text = \"indexed\" }} }})"
        ),
    )
    .await;

    let (status, body) = get(&state, &format!("/xrpc/{CLAIMED_QUERY}")).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(storage.deltas().len(), 1);

    storage.down.store(true, Ordering::SeqCst);
    let (status, body) = get(&state, &format!("/xrpc/{CLAIMED_QUERY}")).await;
    assert_storage_unavailable(status, &body);
    assert_eq!(local_rows(&state).await, 0);
}

/// A script's index delete of a claimed record hides it on the storage, and
/// answers 503 while the storage is down.
#[tokio::test]
async fn a_script_index_delete_of_a_claimed_record_answers_503_while_its_storage_is_down() {
    let storage = Arc::new(FakeStorage::claiming(&[CLAIMED]).await);
    storage
        .seed(&[prepared(CLAIMED, "g1", json!({"text": "elsewhere"}))])
        .await;
    let state = instance(Some(storage.clone())).await;
    if !register_lua(&state).await {
        return;
    }
    install_query_script(
        &state,
        &format!(
            "return {{ deleted = caller.index_delete({{ uri = \"{}\" }}) }}",
            uri(CLAIMED, "g1")
        ),
    )
    .await;

    let (status, body) = get(&state, &format!("/xrpc/{CLAIMED_QUERY}")).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(
        storage.deltas(),
        vec![(key(CLAIMED, "g1"), Delta::Hide, None)]
    );

    storage.down.store(true, Ordering::SeqCst);
    let (status, body) = get(&state, &format!("/xrpc/{CLAIMED_QUERY}")).await;
    assert_storage_unavailable(status, &body);
}

/// An admin delete of a claimed record answers 503 while the storage is
/// down, as a read of it does.
#[tokio::test]
async fn an_admin_delete_of_a_claimed_record_answers_503_while_its_storage_is_down() {
    let storage = Arc::new(FakeStorage::claiming(&[CLAIMED]).await);
    let state = instance(Some(storage.clone())).await;
    storage.down.store(true, Ordering::SeqCst);

    let (status, body) = admin_delete(&state, &uri(CLAIMED, "g1")).await;
    assert_storage_unavailable(status, &body);
}

async fn admin_get(state: &AppState, path: &str) -> (StatusCode, Value) {
    let (name, value) = common::auth::admin_cookie_header(ADMIN, &state.cookie_key);
    send(
        state,
        Request::get(path)
            .header("host", "127.0.0.1")
            .header(name, value)
            .body(Body::empty())
            .unwrap(),
    )
    .await
}

/// The admin stats answer 503 while a claimed collection's storage is down,
/// as a read of it does; with nothing claimed they count the local records.
#[tokio::test]
async fn admin_stats_answer_503_while_claimed_storage_is_down() {
    let storage = Arc::new(FakeStorage::claiming(&[CLAIMED]).await);
    storage
        .seed(&[prepared(CLAIMED, "g1", json!({"text": "elsewhere"}))])
        .await;
    let state = instance(Some(storage.clone())).await;
    let (status, body) = admin_get(&state, "/admin/stats").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["total_records"], 1);

    storage.down.store(true, Ordering::SeqCst);
    let (status, body) = admin_get(&state, "/admin/stats").await;
    assert_storage_unavailable(status, &body);

    let local = instance(None).await;
    local
        .records
        .write_network(&local.db, &[prepared(LOCAL, "n1", json!({"text": "here"}))])
        .await
        .unwrap();
    let (status, body) = admin_get(&local, "/admin/stats").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["total_records"], 1);
}

/// The admin stats count each claimed collection once, and answer 503 when
/// the storage cancels its count, as a store bounding it with a statement
/// timeout does.
#[tokio::test]
async fn admin_stats_count_claimed_collections_once_and_answer_503_on_a_cancelled_count() {
    let storage = Arc::new(FakeStorage::claiming(&[CLAIMED]).await);
    storage
        .seed(&[prepared(CLAIMED, "g1", json!({"text": "elsewhere"}))])
        .await;
    let state = instance(Some(storage.clone())).await;
    let (status, body) = admin_get(&state, "/admin/stats").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["total_records"], 1);
    assert_eq!(storage.counts.load(Ordering::SeqCst), 1);

    storage.counts_canceled.store(true, Ordering::SeqCst);
    let (status, body) = admin_get(&state, "/admin/stats").await;
    assert_storage_unavailable(status, &body);
}

/// A failure of the instance's own record tables is a 500 on the admin
/// stats, as on a local read, even with an external storage configured
/// and reachable.
#[tokio::test]
async fn admin_stats_answer_500_when_the_local_record_tables_fail() {
    let storage = Arc::new(FakeStorage::claiming(&[CLAIMED]).await);
    let mut state = instance(Some(storage.clone())).await;
    // Only the record store's pool is closed, so the admin is still found.
    let closed = happyview::test_support::memory_pool().await;
    closed.close().await;
    state.records = RecordStore::new(closed, DatabaseBackend::Sqlite).with_external(storage);

    let (status, body) = admin_get(&state, "/admin/stats").await;
    assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR, "{body}");
}

/// The admin record listing of a claimed collection answers 503 while its
/// storage is down; a local collection's listing still answers.
#[tokio::test]
async fn admin_record_listing_answers_503_while_claimed_storage_is_down() {
    let storage = Arc::new(FakeStorage::claiming(&[CLAIMED]).await);
    let state = instance(Some(storage.clone())).await;
    storage.down.store(true, Ordering::SeqCst);

    let (status, body) = admin_get(&state, &format!("/admin/records?collection={CLAIMED}")).await;
    assert_storage_unavailable(status, &body);
    let (status, body) = admin_get(&state, &format!("/admin/records?collection={LOCAL}")).await;
    assert_eq!(status, StatusCode::OK, "{body}");
}

/// An account deletion for a DID whose only records are in a claimed
/// collection is checked against the account's PDS as a locally held one
/// is: with the PDS saying the account is active, nothing is purged.
#[tokio::test]
async fn an_account_held_only_by_storage_gets_the_pds_check() {
    use wiremock::matchers::{method, path, query_param};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    let mock = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path(format!("/{DID}")))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "id": DID,
            "service": [{
                "id": "#atproto_pds",
                "type": "AtprotoPersonalDataServer",
                "serviceEndpoint": mock.uri(),
            }],
        })))
        .mount(&mock)
        .await;
    Mock::given(method("GET"))
        .and(path("/xrpc/com.atproto.sync.getRepoStatus"))
        .and(query_param("did", DID))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"did": DID, "active": true})))
        .expect(1)
        .mount(&mock)
        .await;

    let storage = Arc::new(FakeStorage::applying(&[CLAIMED]).await);
    storage
        .store(prepared(CLAIMED, "g1", json!({"text": "elsewhere"})))
        .await;
    let mut state = instance(Some(storage.clone())).await;
    state.config.plc_url = mock.uri();

    let outcome = happyview::ingest::apply(
        &state,
        SourceEvent::Account {
            did: DID.to_string(),
            active: false,
            status: Some("deleted".to_string()),
            as_of_us: None,
            seq: Some(10),
            time_us: None,
            collections: None,
        },
    )
    .await;
    assert_eq!(outcome, IngestOutcome::Matched);
    assert!(storage.forgotten.lock().unwrap().is_empty());
    assert!(
        state
            .records
            .get(&uri(CLAIMED, "g1"))
            .await
            .unwrap()
            .is_some()
    );
}

/// The `test_library` fixture, a library whose `sql_execute` runs raw SQL
/// through `host_db_execute`.
fn sql_library() -> LoadedPlugin {
    let manifest: PluginManifest = serde_json::from_value(json!({
        "id": "rawsql", "name": "rawsql", "version": "1.0.0", "api_version": "2",
        "plugin_type": "library", "namespace": "rawsql",
        "capabilities": ["library:call", "database:read", "database:write"],
    }))
    .unwrap();
    LoadedPlugin {
        info: PluginInfo {
            id: "rawsql".into(),
            name: "rawsql".into(),
            version: "1.0.0".into(),
            api_version: "2".into(),
            icon_url: None,
            required_secrets: vec![],
            auth_type: "oauth2".into(),
            config_schema: None,
        },
        source: PluginSource::File {
            path: "tests/fixtures/test_library".into(),
        },
        wasm_bytes: std::fs::read(
            "tests/fixtures/test_library/target/wasm32-unknown-unknown/release/test_library.wasm",
        )
        .expect(
            "test_library fixture not built. Run: bash scripts/build-plugin-fixtures.sh \
             (or cargo build --manifest-path tests/fixtures/test_library/Cargo.toml \
             --target wasm32-unknown-unknown --release). This target panics rather than \
             skipping, so a missing fixture fails several tests at once and reads like a \
             regression.",
        ),
        manifest: Some(manifest),
    }
}

#[tokio::test]
async fn raw_sql_writes_to_a_claimed_collection_are_refused() {
    let storage = Arc::new(FakeStorage::claiming(&[CLAIMED]).await);
    let state = instance(Some(storage.clone())).await;
    state.plugin_registry.register(sql_library()).await;
    let execute = |sql: String| {
        let state = state.clone();
        async move {
            state
                .plugin_executor()
                .call_library(
                    "rawsql",
                    "sql_execute",
                    &[json!(sql)],
                    &LibraryCallContext::default(),
                    0,
                )
                .await
        }
    };
    let insert = |collection: &str| {
        format!(
            "INSERT INTO happyview_records (uri, did, collection, rkey, record, cid, indexed_at, created_at) \
             VALUES ('{}', '{DID}', '{collection}', 'r1', '{{}}', 'c', NULL, '2026-01-01T00:00:00+00:00')",
            uri(collection, "r1")
        )
    };

    let err = execute(insert(CLAIMED)).await.unwrap_err().to_string();
    assert!(err.contains(CLAIMED), "{err}");
    assert!(
        err.contains(
            "writes to records of a collection stored outside this instance must go through save_local in happyview.record"
        ),
        "{err}"
    );
    let err = execute(format!(
        "DELETE FROM happyview_records WHERE uri = '{}'",
        uri(CLAIMED, "r1")
    ))
    .await
    .unwrap_err()
    .to_string();
    assert!(err.contains(CLAIMED), "{err}");
    // A write that names no collection cannot be checked, so it is refused.
    let err = execute("DELETE FROM happyview_records WHERE did = 'did:plc:x'".to_string())
        .await
        .unwrap_err()
        .to_string();
    assert!(err.contains("happyview_records"), "{err}");

    // A local collection is written as before.
    // Through the compat view's trigger, which SQLite does not count as an
    // affected row: the stored record is the evidence.
    execute(insert(LOCAL)).await.expect("a local write");
    assert!(
        state
            .records
            .get(&uri(LOCAL, "r1"))
            .await
            .unwrap()
            .is_some()
    );
    assert_eq!(local_rows(&state).await, 1);
}

async fn query_raw(state: &AppState, sql: &str) -> Result<Value, String> {
    state
        .plugin_executor()
        .call_library(
            "rawsql",
            "sql_query",
            &[json!(sql)],
            &LibraryCallContext::default(),
            0,
        )
        .await
        .map_err(|e| e.to_string())
}

#[tokio::test]
async fn raw_reads_of_record_views_use_the_raw_route() {
    let storage = Arc::new(FakeStorage::claiming_with_raw(&[CLAIMED]).await);
    storage
        .seed(&[prepared(
            CLAIMED,
            "only-in-storage",
            json!({"text": "from storage"}),
        )])
        .await;
    let state = instance(Some(storage.clone())).await;
    state.plugin_registry.register(sql_library()).await;

    let out = query_raw(&state, "SELECT rkey FROM happyview_records")
        .await
        .expect("a routed read");
    let rows = out.as_array().expect("rows");
    assert_eq!(rows.len(), 1, "{out}");
    assert_eq!(rows[0]["rkey"], "only-in-storage");

    // The refs view is routed too: a read of it answers with the routed
    // read's own error (no such column), tagged with the backend.
    let err = query_raw(&state, "SELECT no_such_column FROM happyview_record_refs")
        .await
        .unwrap_err();
    assert!(
        err.contains("record views on this instance are served by"),
        "{err}"
    );
    let out = query_raw(&state, "SELECT source_uri FROM happyview_record_refs")
        .await
        .expect("a routed read of the refs view");
    assert!(out.is_array(), "{out}");
}

/// Writes through the record views run locally, as they did before the
/// route, even sent through `host_db_query` as Lua's `sql.raw` sends them.
#[tokio::test]
async fn raw_writes_of_unclaimed_records_through_the_views_stay_local() {
    let state = instance(Some(Arc::new(
        FakeStorage::claiming_with_raw(&[CLAIMED]).await,
    )))
    .await;
    state.plugin_registry.register(sql_library()).await;
    state
        .records
        .write_network(
            &state.db,
            &[prepared(LOCAL, "n1", json!({"text": "before"}))],
        )
        .await
        .unwrap();

    query_raw(
        &state,
        &format!(
            "UPDATE happyview_records SET record = '{{\"text\":\"after\"}}' WHERE collection = '{LOCAL}'"
        ),
    )
    .await
    .expect("a local update");
    let stored = state.records.get(&uri(LOCAL, "n1")).await.unwrap().unwrap();
    assert_eq!(stored.record, r#"{"text":"after"}"#);

    query_raw(
        &state,
        &format!("DELETE FROM happyview_records WHERE collection = '{LOCAL}'"),
    )
    .await
    .expect("a local delete");
    assert_eq!(local_rows(&state).await, 0);
}

/// The `sdk_objects` fixture, whose `table_query` runs through
/// `host_table_query` as Lua's `sql.from` does.
async fn install_objects(state: &AppState) {
    let plugin = happyview::plugin::loader::load_from_file(std::path::Path::new(
        "tests/fixtures/sdk_objects",
    ))
    .await
    .expect("sdk_objects fixture not built");
    state.plugin_registry.install(plugin).await.unwrap();
}

async fn table_query(state: &AppState, spec: Value) -> Result<Value, String> {
    state
        .plugin_executor()
        .call_library(
            "sdk_objects",
            "table_query",
            &[spec],
            &LibraryCallContext::default(),
            0,
        )
        .await
        .map_err(|e| e.to_string())
}

#[tokio::test]
async fn table_queries_of_record_views_use_the_raw_route() {
    let storage = Arc::new(FakeStorage::claiming_with_raw(&[CLAIMED]).await);
    storage
        .seed(&[prepared(
            CLAIMED,
            "only-in-storage",
            json!({"text": "from storage"}),
        )])
        .await;
    let state = instance(Some(storage.clone())).await;
    install_objects(&state).await;

    let out = table_query(&state, json!({"table": "happyview_records"}))
        .await
        .expect("a routed table query");
    let rows = out.as_array().expect("rows");
    assert_eq!(rows.len(), 1, "{out}");
    assert_eq!(rows[0]["rkey"], "only-in-storage");
    let out = table_query(
        &state,
        json!({"table": "happyview_records", "count": true,
               "filter": {"field": "rkey", "op": "=", "value": "only-in-storage"}}),
    )
    .await
    .expect("a routed count");
    assert_eq!(out, json!(1));
    let out = table_query(&state, json!({"table": "happyview_record_refs"}))
        .await
        .expect("a routed table query of the refs view");
    assert!(out.is_array(), "{out}");

    storage.down.store(true, Ordering::SeqCst);
    let err = table_query(&state, json!({"table": "happyview_records"}))
        .await
        .unwrap_err();
    assert!(err.contains(happyview::error::STORAGE_UNAVAILABLE), "{err}");
    // Other tables stay local.
    table_query(&state, json!({"table": "happyview_labels"}))
        .await
        .expect("a local table query");
}

#[tokio::test]
async fn a_raw_read_of_record_views_the_storage_refuses_is_forbidden() {
    let storage = Arc::new(FakeStorage::claiming_with_raw(&[CLAIMED]).await);
    let state = instance(Some(storage.clone())).await;
    state.plugin_registry.register(sql_library()).await;
    let sql = "SELECT rkey FROM happyview_records";
    query_raw(&state, sql).await.expect("an admitted read");
    *storage.refuse_raw.lock().unwrap() = Some("too costly".to_string());
    let err = query_raw(&state, sql).await.unwrap_err();
    assert!(err.contains("FORBIDDEN"), "{err}");
    assert!(err.contains("too costly"), "{err}");
    // Only reads bound for the raw route are asked about.
    query_raw(&state, "SELECT val FROM happyview_labels")
        .await
        .expect("a local read");
    assert_eq!(*storage.admitted.lock().unwrap(), [sql, sql]);
}

#[tokio::test]
async fn raw_reads_of_local_tables_stay_local() {
    let state = instance(Some(Arc::new(
        FakeStorage::claiming_with_raw(&[CLAIMED]).await,
    )))
    .await;
    state.plugin_registry.register(sql_library()).await;
    happyview::db::query(
        "INSERT INTO happyview_labels (src, uri, val, cts) VALUES ('did:plc:x', 'at://did:plc:x/a.b.c/1', 'spam', '2026-01-01T00:00:00Z')",
    )
    .execute(&state.db)
    .await
    .unwrap();
    let out = query_raw(&state, "SELECT val FROM happyview_labels")
        .await
        .expect("a local read");
    assert_eq!(out[0]["val"], "spam", "{out}");
}

#[tokio::test]
async fn mixed_raw_reads_are_refused() {
    let state = instance(Some(Arc::new(
        FakeStorage::claiming_with_raw(&[CLAIMED]).await,
    )))
    .await;
    state.plugin_registry.register(sql_library()).await;
    let err = query_raw(
        &state,
        "SELECT r.uri FROM happyview_records r JOIN happyview_labels l ON l.uri = r.uri",
    )
    .await
    .unwrap_err();
    assert!(err.contains("FORBIDDEN"), "{err}");
    assert!(
        err.contains(happyview::raw_sql_guard::RAW_MIXED_REFUSED),
        "{err}"
    );
}

#[tokio::test]
async fn record_view_reads_the_read_only_gate_cannot_vouch_for_are_refused() {
    let state = instance(Some(Arc::new(
        FakeStorage::claiming_with_raw(&[CLAIMED]).await,
    )))
    .await;
    state.plugin_registry.register(sql_library()).await;
    // The library holds database:write, so no earlier check refuses these.
    for sql in [
        "SELECT rkey FROM happyview_records FOR SHARE",
        "SELECT rkey FROM happyview_records INDEXED BY no_such_index",
        // The refs view has no claimed-write guard in front of it, so these
        // reach the routing arms themselves.
        "SELECT source_uri FROM happyview_record_refs FOR SHARE",
        "SELECT source_uri FROM happyview_record_refs INDEXED BY no_such_index",
    ] {
        let err = query_raw(&state, sql).await.unwrap_err();
        assert!(err.contains("FORBIDDEN"), "{sql}: {err}");
    }
}

#[tokio::test]
async fn routed_raw_reads_answer_storage_unavailable_while_down() {
    let storage = Arc::new(FakeStorage::claiming_with_raw(&[CLAIMED]).await);
    let state = instance(Some(storage.clone())).await;
    state.plugin_registry.register(sql_library()).await;
    storage.down.store(true, Ordering::SeqCst);
    let err = query_raw(&state, "SELECT uri FROM happyview_records")
        .await
        .unwrap_err();
    assert!(err.contains(happyview::error::STORAGE_UNAVAILABLE), "{err}");
}

#[tokio::test]
async fn a_failed_routed_read_says_which_backend_ran_it() {
    let state = instance(Some(Arc::new(
        FakeStorage::claiming_with_raw(&[CLAIMED]).await,
    )))
    .await;
    state.plugin_registry.register(sql_library()).await;
    let err = query_raw(&state, "SELECT no_such_column FROM happyview_records")
        .await
        .unwrap_err();
    assert!(err.contains("DB_ERROR"), "{err}");
    assert!(
        err.contains("record views on this instance are served by a sqlite database"),
        "{err}"
    );
}

#[tokio::test]
async fn without_a_raw_route_record_view_reads_stay_local() {
    let storage = Arc::new(FakeStorage::claiming(&[CLAIMED]).await);
    storage
        .seed(&[prepared(CLAIMED, "only-in-storage", json!({"text": "x"}))])
        .await;
    let state = instance(Some(storage)).await;
    state.plugin_registry.register(sql_library()).await;
    let out = query_raw(&state, "SELECT rkey FROM happyview_records")
        .await
        .expect("a local read");
    assert_eq!(out.as_array().map(Vec::len), Some(0), "{out}");
}

#[tokio::test]
async fn label_gc_asks_the_external_storage_for_claimed_uris() {
    let storage = Arc::new(FakeStorage::claiming(&[CLAIMED]).await);
    storage
        .seed(&[prepared(CLAIMED, "live", json!({"text": "kept"}))])
        .await;
    let state = instance(Some(storage.clone())).await;
    state
        .records
        .write_network(
            &state.db,
            &[prepared(LOCAL, "held", json!({"text": "here"}))],
        )
        .await
        .unwrap();
    let subjects = [
        uri(CLAIMED, "live"),
        uri(CLAIMED, "gone"),
        uri(LOCAL, "held"),
        uri(LOCAL, "orphan"),
        DID.to_string(),
    ];
    for subject in &subjects {
        happyview::db::query(
            "INSERT INTO happyview_labels (src, uri, val, cts) VALUES ('did:plc:lab', ?, 'spam', ?)",
        )
        .bind(subject)
        .bind(happyview::db::now_rfc3339())
        .execute(&state.db)
        .await
        .unwrap();
    }

    let deleted = happyview::labeler::delete_orphaned_labels(&state.records)
        .await
        .expect("the sweep runs");
    assert_eq!(deleted, 2);
    let mut remaining: Vec<(String,)> =
        happyview::db::query_as("SELECT uri FROM happyview_labels ORDER BY uri")
            .fetch_all(&state.db)
            .await
            .unwrap();
    remaining.sort();
    let mut expected = vec![
        (DID.to_string(),),
        (uri(CLAIMED, "live"),),
        (uri(LOCAL, "held"),),
    ];
    expected.sort();
    assert_eq!(remaining, expected);
    let mut asked = storage.asked_live.lock().unwrap().clone();
    asked.sort();
    assert_eq!(asked, vec![uri(CLAIMED, "gone"), uri(CLAIMED, "live")]);
}

/// A read/write cycle on a local collection, as the outputs a client and an
/// operator see.
async fn local_cycle(state: &AppState) -> Vec<Value> {
    let mut out = Vec::new();
    let body = json!({"$type": LOCAL, "text": "hello"});
    let outcome = happyview::ingest::apply(
        state,
        record_event(LOCAL, "c1", Action::Create, Some(body), Some(tid(1)), false),
    )
    .await;
    out.push(json!(format!("{outcome:?}")));
    let (status, body) = get(
        state,
        &format!("/xrpc/{LOCAL_QUERY}?uri={}", uri(LOCAL, "c1")),
    )
    .await;
    out.push(json!([status.as_u16(), body]));
    out.push(json!(state.records.count_collection(LOCAL).await.unwrap()));
    out.push(json!(state.records.count_all().await.unwrap()));
    out.push(json!(state.records.count_by_collection().await.unwrap()));
    let (status, body) = admin_delete(state, &uri(LOCAL, "c1")).await;
    out.push(json!([status.as_u16(), body]));
    let (status, body) = get(
        state,
        &format!("/xrpc/{LOCAL_QUERY}?uri={}", uri(LOCAL, "c1")),
    )
    .await;
    out.push(json!([status.as_u16(), body]));
    out
}

#[tokio::test]
async fn no_external_storage_means_no_behaviour_change() {
    // Recorded from this cycle before external storage existed.
    let expected = vec![
        json!("Matched"),
        json!([200, {"record": {"$type": LOCAL, "text": "hello", "uri": uri(LOCAL, "c1")}}]),
        json!(1),
        json!(1),
        json!([[LOCAL, 1]]),
        json!([204, null]),
        json!([404, {"error": "record not found"}]),
    ];
    let without = local_cycle(&instance(None).await).await;
    assert_eq!(without, expected);

    // An external storage claiming another collection changes nothing for
    // a local one.
    let storage = Arc::new(FakeStorage::claiming(&[CLAIMED]).await);
    let with = local_cycle(&instance(Some(storage.clone())).await).await;
    assert_eq!(with, expected);
    assert!(storage.deltas().is_empty());
}

/// A claimed record whose stored event's hook failed: the delivery failed
/// open (a Proceed delta) and left a dead letter. The claiming store holds
/// `stored` at rev `tid(10)`. Returns the dead letter's id.
async fn dead_lettered(state: &AppState, storage: &FakeStorage, stored: Value) -> String {
    state
        .plugin_registry
        .register(echo_interpreter::plugin("lua"))
        .await;
    let trigger = format!("record.create:{CLAIMED}");
    install_script(state, &trigger, "error:runtime").await;
    let body = json!({"$type": CLAIMED, "text": "arrived"});
    let outcome = happyview::ingest::apply(
        state,
        record_event(
            CLAIMED,
            "dl",
            Action::Create,
            Some(body),
            Some(tid(10)),
            true,
        ),
    )
    .await;
    assert_eq!(outcome, IngestOutcome::Matched, "fail-open");
    let mut record = prepared(CLAIMED, "dl", stored);
    record.rev = Some(tid(10));
    storage.seed(&[record]).await;

    let (name, value) = common::auth::admin_cookie_header(ADMIN, &state.cookie_key);
    let (status, list) = send(
        state,
        Request::get("/admin/dead-letters")
            .header("host", "127.0.0.1")
            .header(name, value)
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{list}");
    assert_eq!(
        list["dead_letters"].as_array().map(Vec::len),
        Some(1),
        "{list}"
    );
    list["dead_letters"][0]["id"].as_str().unwrap().to_string()
}

/// Retry dead letter `id` through the admin route, with the hook now `hook`.
async fn retry(state: &AppState, id: &str, hook: &str) {
    install_script(state, &format!("record.create:{CLAIMED}"), hook).await;
    let (name, value) = common::auth::admin_cookie_header(ADMIN, &state.cookie_key);
    let (status, body) = send(
        state,
        Request::post(format!("/admin/dead-letters/{id}/retry"))
            .header("host", "127.0.0.1")
            .header("content-type", "application/json")
            .header(name, value)
            .body(Body::from("{}"))
            .unwrap(),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
}

async fn open_dead_letters(state: &AppState) -> i64 {
    happyview::db::query_scalar::<i64>(
        "SELECT COUNT(*) FROM happyview_dead_letter_scripts WHERE resolved_at IS NULL",
    )
    .fetch_one(&state.db)
    .await
    .unwrap()
}

#[tokio::test]
async fn a_claimed_retry_whose_hook_now_skips_hides_the_version_it_was_made_from() {
    if !echo_interpreter::is_built() {
        happyview::test_support::unavailable(echo_interpreter::BUILD);
        return;
    }
    let storage = Arc::new(FakeStorage::claiming(&[CLAIMED]).await);
    let state = instance(Some(storage.clone())).await;
    let id = dead_lettered(
        &state,
        &storage,
        json!({"$type": CLAIMED, "text": "arrived"}),
    )
    .await;

    retry(&state, &id, "value:none").await;

    assert_eq!(
        storage.deltas().last(),
        Some(&(key(CLAIMED, "dl"), Delta::Hide, Some(tid(10))))
    );
    assert_eq!(open_dead_letters(&state).await, 0);
}

#[tokio::test]
async fn a_claimed_retry_leaves_a_record_changed_since_alone() {
    if !echo_interpreter::is_built() {
        happyview::test_support::unavailable(echo_interpreter::BUILD);
        return;
    }
    let storage = Arc::new(FakeStorage::claiming(&[CLAIMED]).await);
    let state = instance(Some(storage.clone())).await;
    let id = dead_lettered(
        &state,
        &storage,
        json!({"$type": CLAIMED, "text": "edited"}),
    )
    .await;
    let before = storage.deltas();

    retry(&state, &id, "value:none").await;

    assert_eq!(storage.deltas(), before, "no delta for a newer version");
    assert_eq!(open_dead_letters(&state).await, 0, "still resolved");
}

#[tokio::test]
async fn a_claimed_retry_whose_hook_now_replaces_names_the_replaced_body() {
    if !echo_interpreter::is_built() {
        happyview::test_support::unavailable(echo_interpreter::BUILD);
        return;
    }
    let storage = Arc::new(FakeStorage::claiming(&[CLAIMED]).await);
    let state = instance(Some(storage.clone())).await;
    let id = dead_lettered(
        &state,
        &storage,
        json!({"$type": CLAIMED, "text": "arrived"}),
    )
    .await;

    retry(&state, &id, r#"returns:{"text":"retried"}"#).await;

    let replaced = json!({"text": "retried"});
    assert_eq!(
        storage.deltas().last(),
        Some(&(
            key(CLAIMED, "dl"),
            Delta::Replace {
                cid: cid_of(&replaced),
                rev: None,
                body: replaced.to_string(),
            },
            Some(tid(10)),
        ))
    );
    assert_eq!(open_dead_letters(&state).await, 0);
}

/// A claimed collection's events in a batch report `changed` where their
/// delta applied: a create or update stored, not a refused or deleted one.
#[tokio::test]
async fn a_batch_reports_a_claimed_delta_that_applied_as_a_change() {
    use happyview_provider::Host;

    let storage = Arc::new(FakeStorage::claiming(&[CLAIMED]).await);
    let state = instance(Some(storage.clone())).await;
    let body = json!({"$type": CLAIMED, "text": "arrived"});
    let host = happyview::host::AppHost::new(state.clone());
    let batch = host
        .ingest_batch(vec![
            record_event(
                CLAIMED,
                "c1",
                Action::Create,
                Some(body.clone()),
                Some(tid(1)),
                true,
            ),
            record_event(
                CLAIMED,
                "c2",
                Action::Update,
                Some(body.clone()),
                Some(tid(2)),
                true,
            ),
            // Not from the claiming store's feed: refused, nothing applied.
            record_event(
                CLAIMED,
                "c3",
                Action::Create,
                Some(body.clone()),
                Some(tid(3)),
                false,
            ),
            record_event(CLAIMED, "c1", Action::Delete, None, Some(tid(4)), true),
        ])
        .await;
    assert_eq!(
        batch.outcomes,
        vec![
            IngestOutcome::Matched,
            IngestOutcome::Matched,
            IngestOutcome::Invalid,
            IngestOutcome::Matched,
        ]
    );
    assert_eq!(batch.changed, vec![true, true, false, false]);
    assert_eq!(
        storage.deltas(),
        vec![
            (key(CLAIMED, "c1"), Delta::Proceed, Some(tid(1))),
            (key(CLAIMED, "c2"), Delta::Proceed, Some(tid(2))),
            // A delete clears the delta whatever rev it was made at.
            (key(CLAIMED, "c1"), Delta::Proceed, None),
        ]
    );
    assert_eq!(local_rows(&state).await, 0);
}

/// HAP-270: a collection external storage claims isn't this instance's to
/// reconcile; a stale record there is the store's.
#[tokio::test]
async fn a_claimed_collection_is_not_reconciled_here() {
    let storage = Arc::new(FakeStorage::claiming(&[CLAIMED]).await);
    let state = instance(Some(storage.clone())).await;
    let options = happyview::jobs::native::reconcile_collection::Options {
        collection: CLAIMED.into(),
        dry_run: false,
        dids: None,
        pds_requests_per_second: None,
        allow_suspicious: vec![],
    };
    let refused = happyview::jobs::native::reconcile_collection::reconcile(&state, &options, None)
        .await
        .expect_err("a claimed collection is refused");
    assert!(refused.contains("shared record store"), "{refused}");
    assert!(
        happyview::jobs::native::reconcile_collection::refusal(&state, LOCAL).is_none(),
        "a local collection is reconciled here"
    );
}
