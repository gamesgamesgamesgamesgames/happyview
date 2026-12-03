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
        .bind(format!(
            r#"{{"$type":"{POST}","title":"{title}","pinned":{pinned},"meta":{{"lang":"en"}},"score":{score},"big":9007199254740993,"code":"1000"}}"#,
            pinned = title == "first",
            score = if title == "first" { "1e3" } else { "7" },
        ))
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
async fn a_filtered_listing_pages_through_its_cursor() {
    common::require_db!();
    let app = with_records().await;
    let first = app
        .get_json(&format!(
            "/admin/records?collection={POST}&did=did:plc:bob&dir=asc&limit=1"
        ))
        .await;
    assert_eq!(rkeys(&first), ["b1"]);
    let cursor = first["cursor"].as_str().expect("a cursor");
    let rest = app
        .get_json(&format!(
            "/admin/records?collection={POST}&did=did:plc:bob&dir=asc&limit=1&cursor={cursor}"
        ))
        .await;
    assert_eq!(rkeys(&rest), ["b2"]);
    assert!(rest.get("cursor").is_none(), "{rest}");
}

#[tokio::test]
#[serial]
async fn a_boolean_field_compares_as_true_or_false_on_either_backend() {
    common::require_db!();
    let app = with_records().await;
    let pinned = app
        .get_json(&format!(
            "/admin/records?collection={POST}&field=pinned&value=true"
        ))
        .await;
    assert_eq!(rkeys(&pinned), ["b2", "a1"]);
    let unpinned = app
        .get_json(&format!(
            "/admin/records?collection={POST}&field=pinned&value=false"
        ))
        .await;
    assert_eq!(rkeys(&unpinned), ["a2", "b1"]);
}

#[tokio::test]
#[serial]
async fn times_with_an_offset_mean_the_same_instant() {
    common::require_db!();
    let app = with_records().await;
    // 03:00 at +01:00 is 02:00 UTC.
    let page = app
        .get_json(&format!(
            "/admin/records?collection={POST}&after=2026-12-01T03:00:00%2B01:00&dir=asc"
        ))
        .await;
    assert_eq!(rkeys(&page), ["b1", "a2", "b2"]);
}

#[tokio::test]
#[serial]
async fn a_limit_outside_one_to_a_hundred_is_held_to_it() {
    common::require_db!();
    let app = with_records().await;
    for limit in ["0", "-5"] {
        let page = app
            .get_json(&format!("/admin/records?collection={POST}&limit={limit}"))
            .await;
        assert_eq!(rkeys(&page), ["b2"], "limit={limit}");
    }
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
        "cursor=-5",
        "cursor=abc",
    ] {
        let (status, body) = app
            .get_json_status(&format!("/admin/records?collection={POST}&{query}"))
            .await;
        assert_eq!(status, 400, "{query}: {body}");
    }
}

#[tokio::test]
#[serial]
async fn numbers_compare_as_numbers_on_either_backend() {
    common::require_db!();
    let app = with_records().await;
    // 1e3 in the body is 1000.
    let thousand = app
        .get_json(&format!(
            "/admin/records?collection={POST}&field=score&value=1000"
        ))
        .await;
    assert_eq!(rkeys(&thousand), ["b2", "a1"]);
    // An integer past 2^53 compares exactly.
    let big = app
        .get_json(&format!(
            "/admin/records?collection={POST}&field=big&value=9007199254740993&did=did:plc:alice"
        ))
        .await;
    assert_eq!(rkeys(&big), ["a2", "a1"]);
    // A quoted value compares as a string.
    let code = app
        .get_json(&format!(
            "/admin/records?collection={POST}&field=code&value=%221000%22&did=did:plc:bob"
        ))
        .await;
    assert_eq!(rkeys(&code), ["b2", "b1"]);
    let unquoted = app
        .get_json(&format!(
            "/admin/records?collection={POST}&field=code&value=1000"
        ))
        .await;
    assert!(rkeys(&unquoted).is_empty(), "{unquoted}");
}
