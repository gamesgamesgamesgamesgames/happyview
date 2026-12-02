//! `GET /admin/lexicons`: search, filters, sort, counts and pages, and the
//! bare array a caller that asks for none of them has always had.

mod common;

use common::app::TestApp;
use happyview::db::{adapt_sql, now_rfc3339};
use serde_json::{Value, json};
use serial_test::serial;

fn record_lexicon(id: &str, description: &str) -> Value {
    json!({
        "lexicon": 1,
        "id": id,
        "defs": { "main": {
            "type": "record",
            "key": "tid",
            "description": description,
            "record": { "type": "object", "properties": { "title": { "type": "string" } } }
        } }
    })
}

fn query_lexicon(id: &str) -> Value {
    json!({
        "lexicon": 1,
        "id": id,
        "defs": { "main": { "type": "query", "output": { "encoding": "application/json" } } }
    })
}

async fn upload(app: &TestApp, lexicon: Value) {
    let (status, body) = app
        .post_json_status(
            "/admin/lexicons",
            json!({ "lexicon_json": lexicon, "backfill": false }),
        )
        .await;
    assert_eq!(status, 201, "{body}");
}

async fn seed_record(app: &TestApp, collection: &str, rkey: &str) {
    let did = "did:plc:lister";
    let sql = adapt_sql(
        "INSERT INTO happyview_records (uri, did, collection, rkey, record, cid, created_at) VALUES (?, ?, ?, ?, ?, ?, ?)",
        app.state.db_backend,
    );
    happyview::db::query(&sql)
        .bind(format!("at://{did}/{collection}/{rkey}"))
        .bind(did)
        .bind(collection)
        .bind(rkey)
        .bind(r#"{"title":"x"}"#)
        .bind("bafytest")
        .bind(now_rfc3339())
        .execute(&app.state.db)
        .await
        .unwrap();
}

fn ids(list: &Value) -> Vec<&str> {
    list.as_array()
        .expect("a list")
        .iter()
        .filter_map(|l| l["id"].as_str())
        .filter(|id| id.starts_with("com.lister."))
        .collect()
}

async fn with_lexicons() -> TestApp {
    let app = TestApp::new().await;
    upload(
        &app,
        record_lexicon("com.lister.post", "A post on the feed"),
    )
    .await;
    upload(&app, record_lexicon("com.lister.like", "A like")).await;
    upload(&app, query_lexicon("com.lister.getFeed")).await;
    app
}

#[tokio::test]
#[serial]
async fn without_parameters_the_list_is_the_bare_array_it_always_was() {
    common::require_db!();
    let app = with_lexicons().await;
    let list = app.get_json("/admin/lexicons").await;
    let mut found = ids(&list);
    found.sort();
    assert_eq!(
        found,
        ["com.lister.getFeed", "com.lister.like", "com.lister.post"]
    );
    let post = list
        .as_array()
        .unwrap()
        .iter()
        .find(|l| l["id"] == "com.lister.post")
        .unwrap();
    assert_eq!(post["description"], "A post on the feed");
    assert!(post.get("record_count").is_none(), "{post}");
}

#[tokio::test]
#[serial]
async fn q_matches_the_id_or_the_description() {
    common::require_db!();
    let app = with_lexicons().await;
    let by_description = app.get_json("/admin/lexicons?q=FEED").await;
    let mut found = ids(&by_description);
    found.sort();
    assert_eq!(found, ["com.lister.getFeed", "com.lister.post"]);
}

#[tokio::test]
#[serial]
async fn filters_and_sort_narrow_and_order_the_list() {
    common::require_db!();
    let app = with_lexicons().await;
    let records = app
        .get_json("/admin/lexicons?q=com.lister.&type=record&sort=id&dir=desc")
        .await;
    assert_eq!(ids(&records), ["com.lister.post", "com.lister.like"]);

    let none = app
        .get_json("/admin/lexicons?q=com.lister.&layer=project")
        .await;
    assert!(ids(&none).is_empty(), "{none}");

    let (status, body) = app.get_json_status("/admin/lexicons?sort=colour").await;
    assert_eq!(status, 400, "{body}");
}

#[tokio::test]
#[serial]
async fn counts_come_with_record_lexicons_when_asked_for() {
    common::require_db!();
    let app = with_lexicons().await;
    seed_record(&app, "com.lister.post", "1").await;
    seed_record(&app, "com.lister.post", "2").await;
    seed_record(&app, "com.lister.like", "1").await;

    let list = app
        .get_json("/admin/lexicons?q=com.lister.&counts=true&sort=record_count&dir=desc")
        .await;
    let rows = list.as_array().unwrap();
    let counted: Vec<(&str, Value)> = rows
        .iter()
        .map(|l| (l["id"].as_str().unwrap(), l["record_count"].clone()))
        .collect();
    assert_eq!(
        counted,
        [
            ("com.lister.post", json!(2)),
            ("com.lister.like", json!(1)),
            ("com.lister.getFeed", Value::Null),
        ]
    );
}

#[tokio::test]
#[serial]
async fn a_limit_pages_the_list_through_its_cursor() {
    common::require_db!();
    let app = with_lexicons().await;
    let first = app
        .get_json("/admin/lexicons?q=com.lister.&sort=id&limit=2")
        .await;
    assert_eq!(
        ids(&first["lexicons"]),
        ["com.lister.getFeed", "com.lister.like"]
    );
    let cursor = first["cursor"].as_str().expect("a cursor").to_string();

    let second = app
        .get_json(&format!(
            "/admin/lexicons?q=com.lister.&sort=id&limit=2&cursor={cursor}"
        ))
        .await;
    assert_eq!(ids(&second["lexicons"]), ["com.lister.post"]);
    assert_eq!(second["cursor"], Value::Null);
}

#[tokio::test]
#[serial]
async fn record_counts_need_the_records_permission() {
    common::require_db!();
    let app = with_lexicons().await;
    let created = app
        .post_json(
            "/admin/api-keys",
            json!({ "name": "lexicons-only", "permissions": ["lexicons:read"] }),
        )
        .await;
    let key = created["key"].as_str().expect("a key").to_string();
    let get = |path: &str| {
        axum::http::Request::builder()
            .uri(path)
            .header("authorization", format!("Bearer {key}"))
            .body(axum::body::Body::empty())
            .unwrap()
    };
    use tower::ServiceExt;
    for (path, status) in [
        ("/admin/lexicons", 200),
        ("/admin/lexicons?counts=true", 403),
        ("/admin/lexicons?sort=record_count", 403),
    ] {
        let resp = app.router.clone().oneshot(get(path)).await.unwrap();
        assert_eq!(resp.status().as_u16(), status, "{path}");
    }
}

#[tokio::test]
#[serial]
async fn the_indexed_filter_and_refusals() {
    common::require_db!();
    let app = with_lexicons().await;
    let (status, body) = app
        .post_json_status(
            "/admin/lexicons",
            json!({
                "lexicon_json": record_lexicon("com.lister.quiet", "Not watched"),
                "backfill": false,
                "indexed": false,
            }),
        )
        .await;
    assert_eq!(status, 201, "{body}");
    let quiet = app
        .get_json("/admin/lexicons?q=com.lister.&indexed=false")
        .await;
    assert_eq!(ids(&quiet), ["com.lister.quiet"]);

    let one = app
        .get_json("/admin/lexicons?q=com.lister.&sort=id&limit=0")
        .await;
    assert_eq!(ids(&one["lexicons"]), ["com.lister.getFeed"]);

    for query in [
        "cursor=o%2B1",
        "cursor=nope",
        "type=subscription",
        "layer=dashboard",
    ] {
        let (status, body) = app
            .get_json_status(&format!("/admin/lexicons?{query}"))
            .await;
        assert_eq!(status, 400, "{query}: {body}");
    }
}

#[tokio::test]
#[serial]
async fn times_sort_by_when_they_were_not_how_they_were_written() {
    common::require_db!();
    let app = with_lexicons().await;
    // Rows written by different paths store their times in different forms.
    for (id, updated_at) in [
        ("com.lister.post", "2026-12-02 10:00:00"),
        ("com.lister.like", "2026-12-02T09:00:00Z"),
        ("com.lister.getFeed", "2026-12-02T11:00:00+00:00"),
    ] {
        let sql = adapt_sql(
            "UPDATE happyview_lexicons SET updated_at = ? WHERE id = ?",
            app.state.db_backend,
        );
        happyview::db::query(&sql)
            .bind(updated_at)
            .bind(id)
            .execute(&app.state.db)
            .await
            .unwrap();
    }
    let list = app
        .get_json("/admin/lexicons?q=com.lister.&sort=updated_at")
        .await;
    assert_eq!(
        ids(&list),
        ["com.lister.like", "com.lister.post", "com.lister.getFeed"]
    );
}
