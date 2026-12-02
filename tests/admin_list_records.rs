//! `GET /admin/records`: narrowing a collection by account, arrival time and
//! a field's value, in either order, and the listing callers already had.

mod common;

use common::app::TestApp;
use happyview::db::adapt_sql;
use serde_json::{Value, json};
use serial_test::serial;

const POST: &str = "com.recordlister.post";

async fn seed(app: &TestApp, did: &str, rkey: &str, title: &str, indexed_at: &str) {
    let sql = adapt_sql(
        "INSERT INTO happyview_records (uri, did, collection, rkey, record, cid, indexed_at, created_at) \
         VALUES (?, ?, ?, ?, ?, ?, ?, ?)",
        app.state.db_backend,
    );
    happyview::db::query(&sql)
        .bind(format!("at://{did}/{POST}/{rkey}"))
        .bind(did)
        .bind(POST)
        .bind(rkey)
        .bind(json!({ "$type": POST, "title": title, "meta": { "lang": "en" } }).to_string())
        .bind("bafytest")
        .bind(indexed_at)
        .bind(indexed_at)
        .execute(&app.state.db)
        .await
        .expect("seed a record");
}

/// Four records: alice's at 01:00 and 03:00, bob's at 02:00 and 04:00.
async fn with_records() -> TestApp {
    let app = TestApp::new().await;
    let (status, body) = app
        .post_json_status(
            "/admin/lexicons",
            json!({ "lexicon_json": {
                "lexicon": 1, "id": POST,
                "defs": { "main": { "type": "record", "key": "tid",
                    "record": { "type": "object", "properties": { "title": { "type": "string" } } } } }
            }, "backfill": false }),
        )
        .await;
    assert_eq!(status, 201, "{body}");
    seed(&app, "did:plc:alice", "a1", "first", "2026-12-01T01:00:00Z").await;
    seed(&app, "did:plc:bob", "b1", "second", "2026-12-01T02:00:00Z").await;
    seed(&app, "did:plc:alice", "a2", "third", "2026-12-01T03:00:00Z").await;
    seed(&app, "did:plc:bob", "b2", "first", "2026-12-01T04:00:00Z").await;
    app
}

fn rkeys(page: &Value) -> Vec<&str> {
    page["records"]
        .as_array()
        .expect("records")
        .iter()
        .filter_map(|r| r["rkey"].as_str())
        .collect()
}

#[tokio::test]
#[serial]
async fn without_filters_the_collection_is_newest_first() {
    common::require_db!();
    let app = with_records().await;
    let page = app
        .get_json(&format!("/admin/records?collection={POST}"))
        .await;
    assert_eq!(rkeys(&page), ["b2", "a2", "b1", "a1"]);
    assert!(page.get("cursor").is_none(), "{page}");
}

#[tokio::test]
#[serial]
async fn one_accounts_records() {
    common::require_db!();
    let app = with_records().await;
    let page = app
        .get_json(&format!(
            "/admin/records?collection={POST}&did=did:plc:alice"
        ))
        .await;
    assert_eq!(rkeys(&page), ["a2", "a1"]);
}

#[tokio::test]
#[serial]
async fn a_window_of_arrival_times_oldest_first() {
    common::require_db!();
    let app = with_records().await;
    let page = app
        .get_json(&format!(
            "/admin/records?collection={POST}&after=2026-12-01T02:00:00Z&before=2026-12-01T04:00:00Z&sort=indexed_at&dir=asc"
        ))
        .await;
    assert_eq!(rkeys(&page), ["b1", "a2"]);
}

#[tokio::test]
#[serial]
async fn records_whose_field_has_a_value() {
    common::require_db!();
    let app = with_records().await;
    let page = app
        .get_json(&format!(
            "/admin/records?collection={POST}&field=title&value=first"
        ))
        .await;
    assert_eq!(rkeys(&page), ["b2", "a1"]);

    let nested = app
        .get_json(&format!(
            "/admin/records?collection={POST}&field=meta.lang&value=en&did=did:plc:bob"
        ))
        .await;
    assert_eq!(rkeys(&nested), ["b2", "b1"]);
}

#[tokio::test]
#[serial]
async fn filters_page_through_their_cursor() {
    common::require_db!();
    let app = with_records().await;
    let first = app
        .get_json(&format!("/admin/records?collection={POST}&dir=asc&limit=3"))
        .await;
    assert_eq!(rkeys(&first), ["a1", "b1", "a2"]);
    let cursor = first["cursor"].as_str().expect("a cursor");
    let rest = app
        .get_json(&format!(
            "/admin/records?collection={POST}&dir=asc&limit=3&cursor={cursor}"
        ))
        .await;
    assert_eq!(rkeys(&rest), ["b2"]);
    assert!(rest.get("cursor").is_none(), "{rest}");
}

#[tokio::test]
#[serial]
async fn malformed_filters_are_refused() {
    common::require_db!();
    let app = with_records().await;
    for query in [
        "after=yesterday",
        "before=2026-13-01",
        "field=title",
        "value=first",
        "field=title;drop&value=x",
        "sort=rkey",
        "dir=sideways",
    ] {
        let (status, body) = app
            .get_json_status(&format!("/admin/records?collection={POST}&{query}"))
            .await;
        assert_eq!(status, 400, "{query}: {body}");
    }
}
