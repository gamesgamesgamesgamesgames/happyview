//! Search, filters, sort and pages on `GET /admin/api-clients`,
//! `/admin/api-keys` and `/admin/linked-repos`, and the answers callers that
//! ask for none of them have always had.

mod common;

use common::app::TestApp;
use happyview::db::adapt_sql;
use serde_json::{Value, json};
use serial_test::serial;

fn names<'a>(list: &'a Value, field: &str) -> Vec<&'a str> {
    list.as_array()
        .expect("a list")
        .iter()
        .filter_map(|item| item[field].as_str())
        .collect()
}

async fn set(app: &TestApp, sql: &str, binds: &[&str]) {
    let sql = adapt_sql(sql, app.state.db_backend);
    let mut query = happyview::db::query(&sql);
    for bind in binds {
        query = query.bind(*bind);
    }
    query.execute(&app.state.db).await.unwrap();
}

async fn with_clients(app: &TestApp) {
    for (name, client_type) in [
        ("Zebra Reader", "public"),
        ("alpha writer", "confidential"),
        ("Mango Reader", "public"),
    ] {
        let (status, body) = app
            .post_json_status(
                "/admin/api-clients",
                json!({
                    "name": name,
                    "client_id_url": format!("https://{}.example/client-metadata.json", name.replace(' ', "-").to_lowercase()),
                    "client_uri": "https://apps.example",
                    "redirect_uris": ["https://apps.example/callback"],
                    "client_type": client_type,
                }),
            )
            .await;
        assert_eq!(status, 201, "{body}");
    }
    for (name, created_at) in [
        ("Zebra Reader", "2001-01-01T00:00:00Z"),
        ("alpha writer", "2002-01-01T00:00:00Z"),
        ("Mango Reader", "2003-01-01T00:00:00Z"),
    ] {
        set(
            app,
            "UPDATE happyview_api_clients SET created_at = ? WHERE name = ?",
            &[created_at, name],
        )
        .await;
    }
    set(
        app,
        "UPDATE happyview_api_clients SET is_active = 0 WHERE name = ?",
        &["Mango Reader"],
    )
    .await;
}

#[tokio::test]
#[serial]
async fn api_clients_search_filter_sort_and_page() {
    common::require_db!();
    let app = TestApp::new().await;
    with_clients(&app).await;

    let all = app.get_json("/admin/api-clients").await;
    assert!(all.is_array(), "the bare array it always was: {all}");
    assert_eq!(
        names(&all, "name"),
        ["Mango Reader", "alpha writer", "Zebra Reader"],
        "newest first, as before"
    );

    let readers = app
        .get_json("/admin/api-clients?q=reader&sort=name&dir=asc")
        .await;
    assert_eq!(names(&readers, "name"), ["Mango Reader", "Zebra Reader"]);

    let live_public = app
        .get_json("/admin/api-clients?client_type=public&active=true")
        .await;
    assert_eq!(names(&live_public, "name"), ["Zebra Reader"]);

    let first = app.get_json("/admin/api-clients?sort=name&limit=2").await;
    assert_eq!(
        names(&first["api_clients"], "name"),
        ["alpha writer", "Mango Reader"]
    );
    let cursor = first["cursor"].as_str().expect("a cursor");
    let rest = app
        .get_json(&format!(
            "/admin/api-clients?sort=name&limit=2&cursor={cursor}"
        ))
        .await;
    assert_eq!(names(&rest["api_clients"], "name"), ["Zebra Reader"]);
    assert_eq!(rest["cursor"], Value::Null);

    for query in ["sort=secret", "client_type=private"] {
        let (status, body) = app
            .get_json_status(&format!("/admin/api-clients?{query}"))
            .await;
        assert_eq!(status, 400, "{query}: {body}");
    }
}

#[tokio::test]
#[serial]
async fn api_keys_search_filter_sort_and_page() {
    common::require_db!();
    let app = TestApp::new().await;
    let mut ids = Vec::new();
    for (name, permissions) in [
        ("ci deploy", json!(["lexicons:create", "lexicons:read"])),
        ("Backup", json!(["records:read"])),
        ("ci monitor", json!(["stats:read"])),
    ] {
        let created = app
            .post_json(
                "/admin/api-keys",
                json!({ "name": name, "permissions": permissions }),
            )
            .await;
        ids.push(created["id"].as_str().expect("an id").to_string());
    }
    for (id, created_at) in ids.iter().zip([
        "2001-01-01T00:00:00Z",
        "2002-01-01T00:00:00Z",
        "2003-01-01T00:00:00Z",
    ]) {
        set(
            &app,
            "UPDATE happyview_api_keys SET created_at = ? WHERE id = ?",
            &[created_at, id],
        )
        .await;
    }
    let (status, _) = app
        .delete_json(&format!("/admin/api-keys/{}", ids[2]))
        .await;
    assert_eq!(status, 204);

    let all = app.get_json("/admin/api-keys").await;
    assert!(all.is_array(), "the bare array it always was: {all}");
    assert_eq!(
        names(&all, "name"),
        ["ci monitor", "Backup", "ci deploy"],
        "newest first, as before"
    );

    let ci = app.get_json("/admin/api-keys?q=CI&sort=name").await;
    assert_eq!(names(&ci, "name"), ["ci deploy", "ci monitor"]);

    let live = app
        .get_json("/admin/api-keys?revoked=false&sort=name")
        .await;
    assert_eq!(names(&live, "name"), ["Backup", "ci deploy"]);

    let readers = app
        .get_json("/admin/api-keys?permission=lexicons:read")
        .await;
    assert_eq!(names(&readers, "name"), ["ci deploy"]);

    let page = app
        .get_json("/admin/api-keys?sort=name&dir=desc&limit=1")
        .await;
    assert_eq!(names(&page["api_keys"], "name"), ["ci monitor"]);
    assert!(page["cursor"].is_string(), "{page}");

    // A key never used sorts after the ones that were, either way.
    set(
        &app,
        "UPDATE happyview_api_keys SET last_used_at = ? WHERE name = ?",
        &["2001-01-01T00:00:00Z", "Backup"],
    )
    .await;
    set(
        &app,
        "UPDATE happyview_api_keys SET last_used_at = ? WHERE name = ?",
        &["2002-01-01T00:00:00Z", "ci monitor"],
    )
    .await;
    for (dir, expected) in [
        ("asc", ["Backup", "ci monitor", "ci deploy"]),
        ("desc", ["ci monitor", "Backup", "ci deploy"]),
    ] {
        let used = app
            .get_json(&format!("/admin/api-keys?sort=last_used_at&dir={dir}"))
            .await;
        assert_eq!(names(&used, "name"), expected, "dir={dir}");
    }
}

#[tokio::test]
#[serial]
async fn linked_repos_search_filter_sort_and_page() {
    common::require_db!();
    let app = TestApp::new().await;
    for reason in [
        "Publishing lexicons",
        "Mirror for backups",
        "Publishing feeds",
    ] {
        let (status, body) = app
            .post_json_status(
                "/admin/linked-repos",
                json!({ "reason": reason, "scopes": "atproto" }),
            )
            .await;
        assert_eq!(status, 200, "{body}");
    }
    set(
        &app,
        "UPDATE happyview_linked_repos SET status = 'active', handle = ?, created_at = ? WHERE reason = ?",
        &["mirror.example", "2000-01-01T00:00:00Z", "Mirror for backups"],
    )
    .await;

    let all = app.get_json("/admin/linked-repos").await;
    assert_eq!(all["linked_repos"].as_array().unwrap().len(), 3);
    assert!(all.get("cursor").is_none(), "{all}");

    let publishing = app.get_json("/admin/linked-repos?q=publishing").await;
    assert_eq!(publishing["linked_repos"].as_array().unwrap().len(), 2);

    let active = app.get_json("/admin/linked-repos?status=active").await;
    assert_eq!(
        names(&active["linked_repos"], "reason"),
        ["Mirror for backups"]
    );

    let oldest = app
        .get_json("/admin/linked-repos?sort=created_at&limit=1")
        .await;
    assert_eq!(
        names(&oldest["linked_repos"], "reason"),
        ["Mirror for backups"]
    );
    assert!(oldest["cursor"].is_string(), "{oldest}");

    // Grants without a handle sort after the ones with one.
    let by_handle = app
        .get_json("/admin/linked-repos?sort=handle&dir=desc")
        .await;
    assert_eq!(
        names(&by_handle["linked_repos"], "handle"),
        ["mirror.example"]
    );
    assert_eq!(by_handle["linked_repos"][0]["reason"], "Mirror for backups");

    let (status, body) = app
        .get_json_status("/admin/linked-repos?status=revoked")
        .await;
    assert_eq!(status, 400, "{body}");
}

#[tokio::test]
#[serial]
async fn searches_reach_key_prefixes_owners_and_never_another_users_keys() {
    common::require_db!();
    let app = TestApp::new().await;
    with_clients(&app).await;
    set(
        &app,
        "UPDATE happyview_api_clients SET owner_did = ? WHERE name = ?",
        &["did:plc:zebraowner", "Zebra Reader"],
    )
    .await;
    let by_owner = app.get_json("/admin/api-clients?q=ZEBRAOWNER").await;
    assert_eq!(names(&by_owner, "name"), ["Zebra Reader"]);
    // `dir` alone orders by name.
    let by_name = app.get_json("/admin/api-clients?dir=desc").await;
    assert_eq!(
        names(&by_name, "name"),
        ["Zebra Reader", "Mango Reader", "alpha writer"]
    );

    let mine = app
        .post_json(
            "/admin/api-keys",
            json!({ "name": "mine", "permissions": ["stats:read"] }),
        )
        .await;
    let prefix = mine["key_prefix"].as_str().expect("a prefix").to_string();
    let by_prefix = app.get_json(&format!("/admin/api-keys?q={prefix}")).await;
    assert_eq!(names(&by_prefix, "name"), ["mine"]);

    // Another user's key, with a name and permission that would match.
    set(
        &app,
        "INSERT INTO happyview_users (id, did, is_super, created_at) VALUES ('other-user', 'did:plc:other', 0, '2026-01-01T00:00:00Z')",
        &[],
    )
    .await;
    set(
        &app,
        "INSERT INTO happyview_api_keys (id, user_id, name, key_hash, key_prefix, permissions, created_at) \
         VALUES ('other-key', 'other-user', 'mine too', 'x', 'hv_other', '[\"stats:read\"]', '2026-01-01T00:00:00Z')",
        &[],
    )
    .await;
    for query in [
        "q=mine",
        "permission=stats:read",
        "q=hv_other",
        "sort=name&limit=10",
    ] {
        let list = app.get_json(&format!("/admin/api-keys?{query}")).await;
        let items = list.get("api_keys").unwrap_or(&list);
        assert!(
            !names(items, "name").contains(&"mine too"),
            "{query}: {list}"
        );
    }
}
