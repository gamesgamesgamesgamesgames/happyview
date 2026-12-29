mod common;

use serde_json::{Value, json};
use serial_test::serial;
use wiremock::matchers::{method, path};
use wiremock::{Mock, ResponseTemplate};

use common::app::TestApp;

const RECORD: &str = "com.example.plugin.thing";
const QUERY: &str = "com.example.plugin.list";

fn record() -> Value {
    json!({
        "lexicon": 1, "id": RECORD,
        "defs": {"main": {"type": "record", "key": "tid", "record": {"type": "object", "properties": {}}}},
    })
}

fn query() -> Value {
    json!({"lexicon": 1, "id": QUERY, "defs": {"main": {"type": "query"}}})
}

/// `lexicon` as an operator's own copy, incompatible with the plugin's.
fn mine(mut lexicon: Value) -> Value {
    let main = &mut lexicon["defs"]["main"];
    if main["type"] == "record" {
        main["key"] = json!("any");
    } else {
        main["parameters"] = json!({
            "type": "params", "required": ["mine"],
            "properties": { "mine": { "type": "string" } },
        });
    }
    lexicon
}

/// Serves a library at `/<id>/manifest.json` shipping `RECORD` and `QUERY`,
/// with `extra` merged into its manifest and `exports` added to its module.
async fn serve(app: &TestApp, id: &str, extra: Value, exports: &str) -> String {
    Mock::given(method("GET"))
        .and(path(format!("/{id}/manifest.json")))
        .respond_with(ResponseTemplate::new(200).set_body_json(manifest(id, extra)))
        .mount(&app.mock_server)
        .await;
    let wasm = wat::parse_str(format!(
        "(module (memory (export \"memory\") 1) \
         (func (export \"alloc\") (param i32) (result i32) i32.const 8) \
         (func (export \"dealloc\") (param i32 i32)) {exports})"
    ))
    .unwrap();
    Mock::given(method("GET"))
        .and(path(format!("/{id}/plugin.wasm")))
        .respond_with(ResponseTemplate::new(200).set_body_raw(wasm, "application/wasm"))
        .mount(&app.mock_server)
        .await;
    format!("{}/{id}/manifest.json", app.mock_server.uri())
}

fn manifest(id: &str, extra: Value) -> Value {
    let mut manifest = json!({
        "id": id, "name": id, "version": "1.0.0", "api_version": "2",
        "plugin_type": "library", "capabilities": [], "wasm_file": "plugin.wasm",
        "lexicons": [record(), query()],
    });
    for (k, v) in extra.as_object().unwrap() {
        manifest[k] = v.clone();
    }
    manifest
}

/// Has the manifest `serve` put at `/<id>/manifest.json` answer as `extra`
/// makes it from now on, as a publisher editing it in place would.
async fn edit_manifest(app: &TestApp, id: &str, extra: Value) {
    Mock::given(method("GET"))
        .and(path(format!("/{id}/manifest.json")))
        .respond_with(ResponseTemplate::new(200).set_body_json(manifest(id, extra)))
        .with_priority(1)
        .mount(&app.mock_server)
        .await;
}

/// Loads every installed plugin again as a restart does.
async fn restart_plugins(app: &TestApp) {
    for plugin in app.state.plugin_registry.list().await {
        app.state.plugin_registry.remove(&plugin.info.id).await;
    }
    app.state
        .plugin_registry
        .load_from_db(&app.state.http)
        .await
        .unwrap();
    happyview::plugin::probe_held(&app.state).await;
    happyview::plugin::lexicons::sync_all(&app.state).await;
}

/// A body adding `url` that accepts everything its preview shows, as the
/// dashboard's install dialog sends.
async fn accepting_all(app: &TestApp, url: &str) -> Value {
    let (status, preview) = app
        .post_json_status("/admin/plugins/preview", json!({ "url": url }))
        .await;
    assert_eq!(status, 200, "{preview}");
    acceptance(url, &preview)
}

fn acceptance(url: &str, preview: &Value) -> Value {
    let declared = preview["capabilities"]["declared"].as_array().unwrap();
    let collections: serde_json::Map<String, Value> = declared
        .iter()
        .filter_map(|c| {
            let collections = c.get("collections")?;
            Some((c["name"].as_str()?.to_string(), collections.clone()))
        })
        .collect();
    let hosts: Vec<Value> = declared
        .iter()
        .filter_map(|c| c.get("hosts")?.as_array().cloned())
        .flatten()
        .collect();
    json!({
        "url": url,
        "accepted_capabilities": declared.iter().map(|c| c["name"].clone()).collect::<Vec<_>>(),
        "accepted_collections": collections,
        "accepted_hosts": hosts,
        "accepted_lexicons": preview["lexicons"]
            .as_array()
            .unwrap()
            .iter()
            .map(|l| l["id"].clone())
            .collect::<Vec<_>>(),
    })
}

#[tokio::test]
#[serial]
async fn a_plugins_lexicons_come_and_go_with_it() {
    common::require_db!();
    let app = TestApp::new().await;
    let url = serve(&app, "p", json!({}), "").await;

    let (status, body) = app
        .post_json_status("/admin/plugins", json!({ "url": url }))
        .await;
    assert_eq!(status, 400, "{body}");
    assert!(
        body.to_string().contains(&format!("lexicon {RECORD}")),
        "{body}"
    );

    let (status, body) = app
        .post_json_status("/admin/plugins", accepting_all(&app, &url).await)
        .await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(body["lexicons"], json!([RECORD, QUERY]));

    let (status, lexicon) = app
        .get_json_status(&format!("/admin/lexicons/{RECORD}"))
        .await;
    assert_eq!(status, 200, "{lexicon}");
    assert_eq!(lexicon["layer"], "plugin");
    assert_eq!(lexicon["plugin_id"], "p");
    assert_eq!(lexicon["indexed"], true);

    let (status, _) = app.delete_json(&format!("/admin/lexicons/{RECORD}")).await;
    assert_eq!(status, 409);

    let (status, body) = app
        .post_json_status(
            "/admin/lexicons",
            json!({ "lexicon_json": record(), "indexed": false }),
        )
        .await;
    assert_eq!(status, 200, "{body}");
    let lexicon = app.get_json(&format!("/admin/lexicons/{RECORD}")).await;
    assert_eq!(lexicon["indexed"], false);
    assert_eq!(lexicon["layer"], "plugin");

    let mut changed = record();
    changed["description"] = json!("edited");
    let (status, _) = app
        .post_json_status("/admin/lexicons", json!({ "lexicon_json": changed }))
        .await;
    assert_eq!(status, 409);

    let (status, body) = app.delete_json("/admin/plugins/p").await;
    assert_eq!(status, 409, "{body}");
    assert_eq!(body["lexicons"], json!([QUERY, RECORD]));
    assert!(app.state.plugin_registry.get("p").await.is_some());

    let (status, body) = app
        .delete_json(&format!(
            "/admin/plugins/p?keep_lexicons={QUERY}&remove_lexicons={RECORD}"
        ))
        .await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(body["lexicons"]["kept"], json!([QUERY]));
    assert_eq!(body["lexicons"]["removed"], json!([RECORD]));
    assert_eq!(body["delete_records_jobs"][0]["collection"], RECORD);
    assert!(app.state.plugin_registry.get("p").await.is_none());

    let (status, _) = app
        .get_json_status(&format!("/admin/lexicons/{RECORD}"))
        .await;
    assert_eq!(status, 404);
    let kept = app.get_json(&format!("/admin/lexicons/{QUERY}")).await;
    assert_eq!(kept["layer"], "manual");
}

#[tokio::test]
#[serial]
async fn a_plugin_without_lexicons_still_removes_with_204() {
    common::require_db!();
    let app = TestApp::new().await;
    let url = serve(&app, "bare", json!({ "lexicons": [] }), "").await;
    let (status, body) = app
        .post_json_status("/admin/plugins", json!({ "url": url }))
        .await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(body["lexicons"], json!([]));
    let (status, _) = app.delete_json("/admin/plugins/bare").await;
    assert_eq!(status, 204);
}

#[tokio::test]
#[serial]
async fn record_scripts_need_the_handler_export() {
    common::require_db!();
    let app = TestApp::new().await;
    let shipped = json!({ "record_scripts": [RECORD], "capabilities": ["record_scripts:shipped"] });
    let url = serve(&app, "noexport", shipped.clone(), "").await;
    let (status, body) = app
        .post_json_status(
            "/admin/plugins",
            json!({ "url": url, "accepted_capabilities": ["record_scripts:shipped"] }),
        )
        .await;
    assert_eq!(status, 400, "{body}");
    assert!(body.to_string().contains("handle_record"), "{body}");

    let url = serve(&app, "withexport", shipped, HANDLER).await;
    let (status, body) = app
        .post_json_status("/admin/plugins", accepting_all(&app, &url).await)
        .await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(body["record_scripts"], json!([RECORD]));
}

const HANDLER: &str = "(func (export \"handle_record\") (param i32 i32) (result i64) i64.const 0)";

#[tokio::test]
#[serial]
async fn each_record_script_scope_needs_its_own_capability_and_consent() {
    common::require_db!();
    let app = TestApp::new().await;
    for (id, entries, capability) in [
        ("shipped", json!([RECORD]), "record_scripts:shipped"),
        (
            "named",
            json!(["com.example.elsewhere.thing"]),
            "record_scripts:named",
        ),
        ("any", json!(["*"]), "record_scripts:any"),
    ] {
        let url = serve(&app, id, json!({ "record_scripts": entries }), HANDLER).await;
        let (status, body) = app
            .post_json_status("/admin/plugins/preview", json!({ "url": url }))
            .await;
        assert_eq!(status, 400, "{id}: {body}");
        assert!(body.to_string().contains(capability), "{id}: {body}");

        let url = serve(
            &app,
            &format!("{id}-declared"),
            json!({ "id": id, "record_scripts": entries, "capabilities": [capability] }),
            HANDLER,
        )
        .await;
        let (status, body) = app
            .post_json_status("/admin/plugins", json!({ "url": url }))
            .await;
        assert_eq!(status, 400, "{id}: {body}");
        assert!(body.to_string().contains("consent"), "{id}: {body}");

        let (status, body) = app
            .post_json_status(
                "/admin/plugins",
                json!({ "url": url, "accepted_capabilities": [capability] }),
            )
            .await;
        assert_eq!(status, 400, "{id}: {body}");

        let (status, body) = app
            .post_json_status("/admin/plugins", accepting_all(&app, &url).await)
            .await;
        assert_eq!(status, 200, "{id}: {body}");
        assert_eq!(body["record_scripts"], entries, "{id}");
    }
}

#[tokio::test]
#[serial]
async fn a_lexicon_an_update_drops_waits_for_a_keep_or_remove() {
    common::require_db!();
    let app = TestApp::new().await;
    let url = serve(&app, "p", json!({}), "").await;
    let (status, body) = app
        .post_json_status("/admin/plugins", accepting_all(&app, &url).await)
        .await;
    assert_eq!(status, 200, "{body}");

    let url = serve(
        &app,
        "p-v2",
        json!({ "id": "p", "lexicons": [query()] }),
        "",
    )
    .await;
    let (status, body) = app
        .post_json_status("/admin/plugins/p/reload", accepting_all(&app, &url).await)
        .await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(body["lexicons"], json!([QUERY]));
    assert_eq!(body["dropped_lexicons"], json!([RECORD]));

    let lexicon = app.get_json(&format!("/admin/lexicons/{RECORD}")).await;
    assert_eq!(lexicon["layer"], "plugin");
    assert_eq!(lexicon["plugin_id"], "p");
    assert!(lexicon["plugin_dropped_at"].is_string(), "{lexicon}");
    assert_eq!(lexicon["indexed"], true);
    let (status, _) = app.delete_json(&format!("/admin/lexicons/{RECORD}")).await;
    assert_eq!(status, 409);

    let (status, body) = app
        .post_json_status(
            &format!("/admin/plugins/p/dropped-lexicons?keep_lexicons={QUERY}"),
            json!({}),
        )
        .await;
    assert_eq!(status, 400, "{body}");

    let (status, body) = app
        .post_json_status(
            &format!("/admin/plugins/p/dropped-lexicons?keep_lexicons={RECORD}"),
            json!({}),
        )
        .await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(body["lexicons"]["kept"], json!([RECORD]));
    assert_eq!(body["dropped_lexicons"], json!([]));
    let lexicon = app.get_json(&format!("/admin/lexicons/{RECORD}")).await;
    assert_eq!(lexicon["layer"], "manual");
    assert!(lexicon["plugin_dropped_at"].is_null(), "{lexicon}");

    let (status, body) = app.delete_json("/admin/plugins/p").await;
    assert_eq!(status, 409, "{body}");
    assert_eq!(body["lexicons"], json!([QUERY]));
}

const ELSEWHERE: &str = "com.example.elsewhere.thing";
const ELSEWHERE_TOO: &str = "com.example.elsewhere.other";

/// Installs `url` for `p` accepting what it shows, and returns the body that
/// accepted it.
async fn install_accepting(app: &TestApp, url: &str) -> Value {
    let accepted = accepting_all(app, url).await;
    let (status, body) = app
        .post_json_status("/admin/plugins", accepted.clone())
        .await;
    assert_eq!(status, 200, "{body}");
    accepted
}

#[tokio::test]
#[serial]
async fn an_update_that_reaches_further_is_asked_again() {
    common::require_db!();
    let app = TestApp::new().await;
    let named = |entries: Value, lexicons: Value| {
        json!({
            "id": "p", "lexicons": lexicons, "record_scripts": entries,
            "capabilities": ["record_scripts:named"],
        })
    };
    let v1 = serve(&app, "p", named(json!([ELSEWHERE]), json!([])), HANDLER).await;
    let accepted_v1 = install_accepting(&app, &v1).await;

    let v2 = serve(
        &app,
        "p-v2",
        named(json!([ELSEWHERE, ELSEWHERE_TOO]), json!([])),
        HANDLER,
    )
    .await;
    let mut reload = accepted_v1.clone();
    reload["url"] = json!(v2);
    let (status, body) = app
        .post_json_status("/admin/plugins/p/reload", reload)
        .await;
    assert_eq!(status, 400, "{body}");
    assert!(
        body.to_string()
            .contains(&format!("record_scripts:named ({ELSEWHERE_TOO})")),
        "{body}"
    );
    assert_eq!(
        app.get_json("/admin/plugins").await["plugins"][0]["record_scripts"],
        json!([ELSEWHERE])
    );

    let v3 = serve(
        &app,
        "p-v3",
        named(json!([ELSEWHERE]), json!([record()])),
        HANDLER,
    )
    .await;
    let mut reload = accepted_v1;
    reload["url"] = json!(v3);
    let (status, body) = app
        .post_json_status("/admin/plugins/p/reload", reload)
        .await;
    assert_eq!(status, 400, "{body}");
    assert!(
        body.to_string().contains(&format!("lexicon {RECORD}")),
        "{body}"
    );
    assert!(app.state.lexicons.plugin_owner(RECORD).is_none());

    let (status, body) = app
        .post_json_status("/admin/plugins/p/reload", accepting_all(&app, &v2).await)
        .await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(body["record_scripts"], json!([ELSEWHERE, ELSEWHERE_TOO]));
}

#[tokio::test]
#[serial]
async fn a_preview_shows_each_lexicon_and_what_installing_it_does() {
    common::require_db!();
    let app = TestApp::new().await;
    let (status, body) = app
        .post_json_status("/admin/lexicons", json!({ "lexicon_json": mine(query()) }))
        .await;
    assert_eq!(status, 201, "{body}");

    let url = serve(&app, "p", json!({}), "").await;
    let preview = app
        .post_json("/admin/plugins/preview", json!({ "url": url }))
        .await;
    assert_eq!(
        preview["lexicons"],
        json!([
            {
                "id": RECORD, "lexicon_type": "record", "status": "adds",
                "indexes": true, "backfills": true,
            },
            {
                "id": QUERY, "lexicon_type": "query", "status": "held_elsewhere",
                "indexes": false, "backfills": false, "held_by": { "kind": "manual" },
                "changes": [{
                    "path": "defs.main.parameters.properties.mine",
                    "kind": "removed_property",
                }],
            },
        ])
    );

    let mut accepted = acceptance(&url, &preview);
    accepted["accepted_lexicons"] = json!([QUERY]);
    let (status, body) = app.post_json_status("/admin/plugins", accepted).await;
    assert_eq!(status, 400, "{body}");
    assert!(
        body.to_string().contains(&format!("lexicon {RECORD}")),
        "{body}"
    );

    let (status, body) = app
        .post_json_status("/admin/plugins", acceptance(&url, &preview))
        .await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(body["lexicons"], json!([RECORD]));
    assert_eq!(body["shipped_lexicons"][0]["status"], "owned");
    assert_eq!(body["shipped_lexicons"][1]["status"], "held_elsewhere");
}

#[tokio::test]
#[serial]
async fn a_script_for_a_lexicon_the_operator_holds_is_a_named_one() {
    common::require_db!();
    let app = TestApp::new().await;
    let (status, body) = app
        .post_json_status("/admin/lexicons", json!({ "lexicon_json": mine(record()) }))
        .await;
    assert_eq!(status, 201, "{body}");

    let shipped_only = json!({
        "record_scripts": [RECORD], "capabilities": ["record_scripts:shipped"],
    });
    let url = serve(&app, "stub", shipped_only, HANDLER).await;
    let (status, body) = app
        .post_json_status("/admin/plugins/preview", json!({ "url": url }))
        .await;
    assert_eq!(status, 400, "{body}");
    assert!(body.to_string().contains("record_scripts:named"), "{body}");
    let (status, body) = app
        .post_json_status(
            "/admin/plugins",
            json!({
                "url": url,
                "accepted_capabilities": ["record_scripts:shipped"],
                "accepted_collections": { "record_scripts:shipped": [RECORD] },
                "accepted_lexicons": [RECORD, QUERY],
            }),
        )
        .await;
    assert_eq!(status, 400, "{body}");
    assert!(app.state.plugin_registry.get("stub").await.is_none());

    let named = json!({
        "id": "stub", "record_scripts": [RECORD], "capabilities": ["record_scripts:named"],
    });
    let url = serve(&app, "stub-named", named, HANDLER).await;
    let preview = app
        .post_json("/admin/plugins/preview", json!({ "url": url }))
        .await;
    assert_eq!(
        preview["capabilities"]["declared"][0]["collections"],
        json!([RECORD])
    );
    let (status, body) = app
        .post_json_status("/admin/plugins", acceptance(&url, &preview))
        .await;
    assert_eq!(status, 200, "{body}");
    let lexicon = app.get_json(&format!("/admin/lexicons/{RECORD}")).await;
    assert_eq!(lexicon["layer"], "manual");
}

#[tokio::test]
#[serial]
async fn a_plugin_that_did_not_load_can_still_be_removed() {
    common::require_db!();
    let app = TestApp::new().await;
    let url = serve(&app, "p", json!({}), "").await;
    install_accepting(&app, &url).await;
    app.state.plugin_registry.remove("p").await;

    let (status, body) = app.delete_json("/admin/plugins/p").await;
    assert_eq!(status, 409, "{body}");
    assert_eq!(body["lexicons"], json!([QUERY, RECORD]));

    let (status, body) = app
        .delete_json(&format!(
            "/admin/plugins/p?keep_lexicons={QUERY}&remove_lexicons={RECORD}"
        ))
        .await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(body["removed"], json!(["p"]));
    assert_eq!(body["lexicons"]["kept"], json!([QUERY]));
    let kept = app.get_json(&format!("/admin/lexicons/{QUERY}")).await;
    assert_eq!(kept["layer"], "manual");

    let (status, _) = app.delete_json("/admin/plugins/p").await;
    assert_eq!(status, 404);
}

#[tokio::test]
#[serial]
async fn a_plugin_that_did_not_load_can_still_release_what_it_dropped() {
    common::require_db!();
    let app = TestApp::new().await;
    let url = serve(&app, "p", json!({}), "").await;
    install_accepting(&app, &url).await;
    let v2 = serve(
        &app,
        "p-v2",
        json!({ "id": "p", "lexicons": [query()] }),
        "",
    )
    .await;
    let (status, body) = app
        .post_json_status("/admin/plugins/p/reload", accepting_all(&app, &v2).await)
        .await;
    assert_eq!(status, 200, "{body}");
    app.state.plugin_registry.remove("p").await;

    let (status, body) = app
        .post_json_status(
            &format!("/admin/plugins/p/dropped-lexicons?keep_lexicons={RECORD}"),
            json!({}),
        )
        .await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(body["lexicons"]["kept"], json!([RECORD]));
}

#[tokio::test]
#[serial]
async fn a_lexicon_whose_plugin_is_gone_becomes_the_operators() {
    common::require_db!();
    let app = persisted().await;
    let url = serve(&app, "p", json!({}), "").await;
    install_accepting(&app, &url).await;
    let owner = |app: &TestApp| [RECORD, QUERY].map(|id| app.state.lexicons.plugin_owner(id));
    let run = |sql: &'static str| {
        let app = &app;
        async move {
            let sql = happyview::db::adapt_sql(sql, app.state.db_backend);
            happyview::db::query(&sql)
                .bind("p")
                .execute(&app.state.db)
                .await
                .unwrap();
        }
    };

    // Installed but not loaded, as after a failed load at boot.
    app.state.plugin_registry.remove("p").await;
    happyview::plugin::lexicons::sync_all(&app.state).await;
    assert_eq!(owner(&app), [Some("p".to_string()), Some("p".to_string())]);

    run("UPDATE happyview_plugins SET enabled = FALSE WHERE id = ?").await;
    happyview::plugin::lexicons::sync_all(&app.state).await;
    assert_eq!(owner(&app), [Some("p".to_string()), Some("p".to_string())]);

    run("DELETE FROM happyview_plugins WHERE id = ?").await;
    happyview::plugin::lexicons::sync_all(&app.state).await;
    assert_eq!(owner(&app), [None, None]);
    for id in [RECORD, QUERY] {
        let lexicon = app.get_json(&format!("/admin/lexicons/{id}")).await;
        assert_eq!(lexicon["layer"], "manual", "{id}");
    }
    let (status, _) = app.delete_json(&format!("/admin/lexicons/{RECORD}")).await;
    assert_eq!(status, 204);
}

#[tokio::test]
#[serial]
async fn a_removal_and_a_reload_never_interleave() {
    common::require_db!();
    let app = TestApp::new().await;
    let url = serve(&app, "p", json!({}), "").await;
    let accepted = install_accepting(&app, &url).await;

    let remove = format!("/admin/plugins/p?remove_lexicons={RECORD},{QUERY}");
    let ((removed, _), (reloaded, body)) = tokio::join!(
        app.delete_json(&remove),
        app.post_json_status("/admin/plugins/p/reload", accepted),
    );
    assert_eq!(removed, 200);
    assert!(reloaded == 200 || reloaded == 404, "{reloaded}: {body}");

    assert!(app.state.plugin_registry.get("p").await.is_none());
    for id in [RECORD, QUERY] {
        assert!(app.state.lexicons.plugin_owner(id).is_none(), "{id}");
    }
}

#[tokio::test]
#[serial]
async fn keeping_a_plugins_lexicon_needs_lexicons_create() {
    common::require_db!();
    let app = TestApp::new().await;
    let url = serve(&app, "p", json!({}), "").await;
    install_accepting(&app, &url).await;

    let grant = |permission: &'static str| {
        let app = &app;
        async move {
            let sql = happyview::db::adapt_sql(
                "INSERT INTO happyview_user_permissions (user_id, permission, granted_at)
                 SELECT id, ?, ? FROM happyview_users WHERE did = ?",
                app.state.db_backend,
            );
            happyview::db::query(&sql)
                .bind(permission)
                .bind("2026-01-01T00:00:00+00:00")
                .bind(&app.admin_did)
                .execute(&app.state.db)
                .await
                .unwrap();
        }
    };
    let sql = happyview::db::adapt_sql(
        "UPDATE happyview_users SET is_super = 0 WHERE did = ?",
        app.state.db_backend,
    );
    happyview::db::query(&sql)
        .bind(&app.admin_did)
        .execute(&app.state.db)
        .await
        .unwrap();
    for permission in ["plugins:read", "plugins:create", "plugins:delete"] {
        grant(permission).await;
    }

    let keep = format!("/admin/plugins/p?keep_lexicons={RECORD},{QUERY}");
    let (status, body) = app.delete_json(&keep).await;
    assert_eq!(status, 403, "{body}");
    assert!(app.state.plugin_registry.get("p").await.is_some());

    grant("lexicons:create").await;
    let (status, body) = app.delete_json(&keep).await;
    assert_eq!(status, 200, "{body}");
}

const OTHER: &str = "com.example.plugin.other";

fn other() -> Value {
    json!({
        "lexicon": 1, "id": OTHER,
        "defs": {"main": {"type": "record", "key": "tid", "record": {"type": "object", "properties": {}}}},
    })
}

#[tokio::test]
#[serial]
async fn a_url_plugins_edited_manifest_waits_for_consent() {
    common::require_db!();
    let app = persisted().await;
    let shipped = json!({
        "record_scripts": [RECORD], "capabilities": ["record_scripts:shipped"],
    });
    let url = serve(&app, "p", shipped, HANDLER).await;
    let accepted = install_accepting(&app, &url).await;

    edit_manifest(
        &app,
        "p",
        json!({
            "record_scripts": ["*"],
            "capabilities": ["record_scripts:shipped", "record_scripts:any"],
            "lexicons": [record(), query(), other()],
        }),
    )
    .await;
    for _ in 0..2 {
        restart_plugins(&app).await;

        let plugin = app
            .state
            .plugin_registry
            .get("p")
            .await
            .expect("still runs");
        let manifest = plugin.manifest.as_ref().unwrap();
        assert!(manifest.record_scripts.is_empty());
        assert_eq!(
            manifest.capabilities,
            [happyview::plugin::capabilities::PluginCapability::RecordScriptsShipped]
        );
        assert!(app.state.lexicons.plugin_owner(OTHER).is_none());
        assert_eq!(
            app.state.lexicons.plugin_owner(RECORD).as_deref(),
            Some("p")
        );

        let summary = &app.get_json("/admin/plugins").await["plugins"][0];
        assert_eq!(
            summary["beyond_consent"],
            json!(["record_scripts:any", format!("lexicon {OTHER}")])
        );
    }

    let mut reload = accepted;
    reload["url"] = json!(url);
    let (status, body) = app
        .post_json_status("/admin/plugins/p/reload", reload)
        .await;
    assert_eq!(status, 400, "{body}");

    let (status, body) = app
        .post_json_status("/admin/plugins/p/reload", accepting_all(&app, &url).await)
        .await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(body["record_scripts"], json!(["*"]));
    assert_eq!(body["beyond_consent"], json!([]));
    assert_eq!(app.state.lexicons.plugin_owner(OTHER).as_deref(), Some("p"));
}

#[tokio::test]
#[serial]
async fn a_url_plugin_keeps_the_scripts_it_was_granted() {
    common::require_db!();
    let app = persisted().await;
    let shipped = json!({
        "record_scripts": [RECORD], "capabilities": ["record_scripts:shipped"],
    });
    let url = serve(&app, "p", shipped, HANDLER).await;
    install_accepting(&app, &url).await;

    edit_manifest(
        &app,
        "p",
        json!({
            "record_scripts": [RECORD, ELSEWHERE],
            "capabilities": ["record_scripts:shipped", "record_scripts:named"],
        }),
    )
    .await;
    restart_plugins(&app).await;

    let summary = &app.get_json("/admin/plugins").await["plugins"][0];
    assert_eq!(summary["record_scripts"], json!([RECORD]));
    assert_eq!(
        summary["beyond_consent"],
        json!([format!("record_scripts:named ({ELSEWHERE})")])
    );
}

#[tokio::test]
#[serial]
async fn a_reload_that_fails_to_install_keeps_the_plugins_url() {
    common::require_db!();
    let app = persisted().await;
    let url = serve(&app, "p", json!({ "lexicons": [] }), "").await;
    install_accepting(&app, &url).await;
    let q = serve(&app, "q", json!({ "lexicons": [] }), "").await;
    install_accepting(&app, &q).await;

    let clash = serve(
        &app,
        "p-clash",
        json!({ "id": "p", "namespace": "q", "lexicons": [] }),
        "",
    )
    .await;
    let (status, body) = app
        .post_json_status("/admin/plugins/p/reload", json!({ "url": clash }))
        .await;
    assert_eq!(status, 400, "{body}");

    let sql = happyview::db::adapt_sql(
        "SELECT url FROM happyview_plugins WHERE id = ?",
        app.state.db_backend,
    );
    let stored: Option<String> = happyview::db::query_scalar(&sql)
        .bind("p")
        .fetch_one(&app.state.db)
        .await
        .unwrap();
    assert!(stored.unwrap().contains("/p/"));
}

async fn persisted() -> TestApp {
    TestApp::new_with_persisted_plugins(
        happyview::plugin::official_registry::RegistryConfig::production(),
    )
    .await
}

/// Has the module `serve` put at `/<id>/plugin.wasm` answer as `wat` from now
/// on, as a publisher replacing it would.
async fn edit_module(app: &TestApp, id: &str, wat: &str) {
    Mock::given(method("GET"))
        .and(path(format!("/{id}/plugin.wasm")))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_raw(wat::parse_str(wat).unwrap(), "application/wasm"),
        )
        .with_priority(1)
        .mount(&app.mock_server)
        .await;
}

const RANDOM_GET: &str = "(import \"wasi_snapshot_preview1\" \"random_get\" \
     (func $random_get (param i32 i32) (result i32)))";
const MODULE_EXPORTS: &str = "(memory (export \"memory\") 1) \
     (func (export \"alloc\") (param i32) (result i32) i32.const 8) \
     (func (export \"dealloc\") (param i32 i32))";

async fn dead_letters(app: &TestApp) -> Vec<(Option<String>, String)> {
    happyview::db::query_as(&happyview::db::adapt_sql(
        "SELECT plugin_id, error FROM happyview_dead_letter_scripts ORDER BY id",
        app.state.db_backend,
    ))
    .fetch_all(&app.state.db)
    .await
    .unwrap()
}

#[tokio::test]
#[serial]
async fn a_url_plugins_wasi_import_beyond_consent_traps() {
    common::require_db!();
    let app = persisted().await;
    let shipped = json!({
        "record_scripts": [RECORD], "capabilities": ["record_scripts:shipped"],
    });
    let url = serve(&app, "p", shipped, HANDLER).await;
    install_accepting(&app, &url).await;

    edit_manifest(
        &app,
        "p",
        json!({
            "record_scripts": [RECORD],
            "capabilities": ["record_scripts:shipped", "wasi:random"],
        }),
    )
    .await;
    edit_module(
        &app,
        "p",
        &format!(
            "(module {RANDOM_GET} {MODULE_EXPORTS} \
             (func (export \"handle_record\") (param i32 i32) (result i64) \
               (drop (call $random_get (i32.const 0) (i32.const 4))) i64.const 0))"
        ),
    )
    .await;
    restart_plugins(&app).await;

    assert!(app.state.plugin_registry.get("p").await.is_some());
    let summary = &app.get_json("/admin/plugins").await["plugins"][0];
    assert_eq!(summary["beyond_consent"], json!(["wasi:random"]));

    let record = json!({ "text": "hi" });
    happyview::lua::scripts::run_record_event_script(
        &app.state,
        happyview::lua::scripts::RecordEventPayload {
            nsid: RECORD,
            action: "create",
            uri: &format!("at://did:plc:a/{RECORD}/1"),
            did: "did:plc:a",
            rkey: "1",
            record: Some(&record),
        },
    )
    .await;
    let rows = dead_letters(&app).await;
    assert_eq!(rows.len(), 1, "{rows:?}");
    assert_eq!(rows[0].0.as_deref(), Some("p"));
    assert!(rows[0].1.contains("wasi:random"), "{}", rows[0].1);
}

#[tokio::test]
#[serial]
async fn a_url_plugin_that_needs_more_to_start_waits_unloaded() {
    common::require_db!();
    let app = persisted().await;
    let url = serve(&app, "p", json!({}), "").await;
    install_accepting(&app, &url).await;

    edit_manifest(&app, "p", json!({ "capabilities": ["wasi:random"] })).await;
    edit_module(
        &app,
        "p",
        &format!(
            "(module {RANDOM_GET} {MODULE_EXPORTS} \
             (func $init (drop (call $random_get (i32.const 0) (i32.const 4)))) \
             (start $init))"
        ),
    )
    .await;
    restart_plugins(&app).await;

    assert!(app.state.plugin_registry.get("p").await.is_none());
    assert_eq!(
        app.state.plugin_registry.beyond_consent("p"),
        ["wasi:random"]
    );
    assert_eq!(
        app.state.lexicons.plugin_owner(RECORD).as_deref(),
        Some("p")
    );
}

#[tokio::test]
#[serial]
async fn a_plugin_whose_initializer_needs_more_is_listed_unloaded_and_reloads() {
    common::require_db!();
    let app = persisted().await;
    let url = serve(&app, "p", json!({}), "").await;
    install_accepting(&app, &url).await;

    edit_manifest(&app, "p", json!({ "capabilities": ["wasi:random"] })).await;
    edit_module(
        &app,
        "p",
        &format!(
            "(module {RANDOM_GET} {MODULE_EXPORTS} \
             (func (export \"_initialize\") \
               (drop (call $random_get (i32.const 0) (i32.const 4)))))"
        ),
    )
    .await;
    restart_plugins(&app).await;

    assert!(app.state.plugin_registry.get("p").await.is_none());
    let listed = app.get_json("/admin/plugins").await;
    let summary = &listed["plugins"][0];
    assert_eq!(summary["id"], "p");
    assert_eq!(summary["loaded"], false);
    assert_eq!(summary["version"], "1.0.0");
    assert_eq!(summary["beyond_consent"], json!(["wasi:random"]));
    assert_eq!(summary["capabilities"]["declared"], json!([]));
    assert_eq!(summary["lexicons"], json!([RECORD, QUERY]));
    let libraries = app.get_json("/admin/plugins?type=library").await;
    assert_eq!(libraries["plugins"][0]["id"], "p");
    let interpreters = app.get_json("/admin/plugins?type=interpreter").await;
    assert_eq!(interpreters["plugins"], json!([]));

    let (status, body) = app
        .post_json_status(
            "/admin/plugins/p/reload",
            acceptance(&url, &summary_as_preview(summary)),
        )
        .await;
    assert_eq!(status, 400, "{body}");
    assert!(body.to_string().contains("wasi:random"), "{body}");

    let (status, body) = app
        .post_json_status("/admin/plugins/p/reload", accepting_all(&app, &url).await)
        .await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(body["loaded"], true);
    assert_eq!(body["beyond_consent"], json!([]));
    assert!(app.state.plugin_registry.get("p").await.is_some());
}

/// The fields of a summary a reload accepts, shaped as a preview is.
fn summary_as_preview(summary: &Value) -> Value {
    json!({
        "capabilities": summary["capabilities"],
        "lexicons": summary["shipped_lexicons"],
    })
}

#[tokio::test]
#[serial]
async fn an_installed_plugins_lexicons_say_whether_they_are_indexed() {
    common::require_db!();
    let app = TestApp::new().await;
    let url = serve(&app, "p", json!({}), "").await;
    install_accepting(&app, &url).await;

    let shipped =
        || async { app.get_json("/admin/plugins").await["plugins"][0]["shipped_lexicons"].clone() };
    assert_eq!(
        shipped().await,
        json!([
            {
                "id": RECORD, "lexicon_type": "record", "status": "owned",
                "indexes": true, "backfills": false,
            },
            {
                "id": QUERY, "lexicon_type": "query", "status": "owned",
                "indexes": false, "backfills": false,
            },
        ])
    );

    let (status, body) = app
        .post_json_status(
            "/admin/lexicons",
            json!({ "lexicon_json": record(), "indexed": false }),
        )
        .await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(shipped().await[0]["indexes"], false);
}

const API: &str = "api.example.com";
const ELSEWHERE_HOST: &str = "elsewhere.example";

#[tokio::test]
#[serial]
async fn each_host_a_plugin_reaches_is_accepted_and_held_at_boot() {
    common::require_db!();
    let app = persisted().await;
    let url = serve(
        &app,
        "p",
        json!({ "capabilities": ["network:request"], "allowed_hosts": [API] }),
        "",
    )
    .await;

    let preview = app
        .post_json("/admin/plugins/preview", json!({ "url": url }))
        .await;
    let network = &preview["capabilities"]["declared"][0];
    assert_eq!(network["name"], "network:request");
    assert_eq!(network["hosts"], json!([API]));

    let mut accepted = acceptance(&url, &preview);
    accepted["accepted_hosts"] = json!([]);
    let (status, body) = app.post_json_status("/admin/plugins", accepted).await;
    assert_eq!(status, 400, "{body}");
    assert!(
        body.to_string()
            .contains(&format!("network:request ({API})")),
        "{body}"
    );
    let accepted = install_accepting(&app, &url).await;

    edit_manifest(
        &app,
        "p",
        json!({ "capabilities": ["network:request"], "allowed_hosts": [API, ELSEWHERE_HOST] }),
    )
    .await;
    restart_plugins(&app).await;

    let plugin = app
        .state
        .plugin_registry
        .get("p")
        .await
        .expect("still runs");
    assert_eq!(plugin.allowed_hosts(), [API]);
    let summary = &app.get_json("/admin/plugins").await["plugins"][0];
    assert_eq!(
        summary["beyond_consent"],
        json!([format!("network:request ({ELSEWHERE_HOST})")])
    );
    assert_eq!(summary["allowed_hosts"], json!([API]));

    let (status, body) = app
        .post_json_status("/admin/plugins/p/reload", accepted)
        .await;
    assert_eq!(status, 400, "{body}");
    assert!(body.to_string().contains(ELSEWHERE_HOST), "{body}");

    let (status, body) = app
        .post_json_status("/admin/plugins/p/reload", accepting_all(&app, &url).await)
        .await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(body["allowed_hosts"], json!([API, ELSEWHERE_HOST]));
    assert_eq!(body["beyond_consent"], json!([]));
}

async fn preview_status(app: &TestApp, url: &str) -> (u16, Value) {
    app.post_json_status("/admin/plugins/preview", json!({ "url": url }))
        .await
}

#[tokio::test]
#[serial]
async fn a_url_reinstall_leaves_the_lexicons_its_uninstall_kept() {
    common::require_db!();
    let app = TestApp::new().await;
    let url = serve(&app, "p", json!({}), "").await;
    install_accepting(&app, &url).await;
    let keep = format!("/admin/plugins/p?keep_lexicons={RECORD},{QUERY}");
    let (status, body) = app.delete_json(&keep).await;
    assert_eq!(status, 200, "{body}");

    let (status, preview) = preview_status(&app, &url).await;
    assert_eq!(status, 200, "{preview}");
    assert_eq!(preview["lexicons"][0]["status"], "shared", "{preview}");
    assert_eq!(
        preview["lexicons"][0]["held_by"],
        json!({ "kind": "manual" })
    );
    let (status, body) = app
        .post_json_status("/admin/plugins", acceptance(&url, &preview))
        .await;
    assert_eq!(status, 200, "{body}");
    for id in [RECORD, QUERY] {
        let lexicon = app.get_json(&format!("/admin/lexicons/{id}")).await;
        assert_eq!(lexicon["layer"], "manual", "{id}");
    }
}

#[tokio::test]
#[serial]
async fn a_reinstall_after_removing_the_lexicons_adds_them_again() {
    common::require_db!();
    let app = TestApp::new().await;
    let shipped = json!({
        "record_scripts": [RECORD], "capabilities": ["record_scripts:shipped"],
    });
    let url = serve(&app, "p", shipped, HANDLER).await;
    install_accepting(&app, &url).await;
    let remove = format!("/admin/plugins/p?remove_lexicons={RECORD},{QUERY}");
    let (status, body) = app.delete_json(&remove).await;
    assert_eq!(status, 200, "{body}");

    let (status, preview) = preview_status(&app, &url).await;
    assert_eq!(status, 200, "{preview}");
    assert_eq!(preview["lexicons"][0]["status"], "adds");
    let (status, body) = app
        .post_json_status("/admin/plugins", acceptance(&url, &preview))
        .await;
    assert_eq!(status, 200, "{body}");
    let lexicon = app.get_json(&format!("/admin/lexicons/{RECORD}")).await;
    assert_eq!(lexicon["layer"], "plugin");
    assert_eq!(lexicon["plugin_id"], "p");
}

#[tokio::test]
#[serial]
async fn another_plugin_does_not_reclaim_what_an_uninstall_kept() {
    common::require_db!();
    let app = TestApp::new().await;
    let shipped = json!({
        "record_scripts": [RECORD], "capabilities": ["record_scripts:shipped"],
    });
    let url = serve(&app, "p", shipped.clone(), HANDLER).await;
    install_accepting(&app, &url).await;
    let keep = format!("/admin/plugins/p?keep_lexicons={RECORD},{QUERY}");
    let (status, body) = app.delete_json(&keep).await;
    assert_eq!(status, 200, "{body}");

    let mut differs = shipped;
    differs["lexicons"] = json!([mine(record()), query()]);
    let url = serve(&app, "q", differs, HANDLER).await;
    let (status, body) = preview_status(&app, &url).await;
    assert_eq!(status, 400, "{body}");
    assert_eq!(body["error"], "LexiconConflict", "{body}");
    assert_eq!(
        body["lexicons"],
        json!([{
            "id": RECORD, "held_by": { "kind": "manual" },
            "changes": [{ "path": "defs.main", "kind": "key_changed" }],
        }])
    );
    assert!(
        body["message"]
            .as_str()
            .unwrap()
            .contains("record_scripts:named"),
        "{body}"
    );
    let lexicon = app.get_json(&format!("/admin/lexicons/{RECORD}")).await;
    assert_eq!(lexicon["layer"], "manual");
}

#[tokio::test]
#[serial]
async fn an_operators_edit_makes_a_kept_lexicon_theirs() {
    common::require_db!();
    let app = TestApp::new().await;
    let shipped = json!({
        "record_scripts": [RECORD], "capabilities": ["record_scripts:shipped"],
    });
    let url = serve(&app, "p", shipped, HANDLER).await;
    install_accepting(&app, &url).await;
    let keep = format!("/admin/plugins/p?keep_lexicons={RECORD},{QUERY}");
    let (status, body) = app.delete_json(&keep).await;
    assert_eq!(status, 200, "{body}");
    let mut edited = record();
    edited["description"] = json!("mine now");
    let (status, body) = app
        .post_json_status("/admin/lexicons", json!({ "lexicon_json": edited }))
        .await;
    assert!(status == 200 || status == 201, "{status}: {body}");

    let (status, body) = preview_status(&app, &url).await;
    assert_eq!(status, 400, "{body}");
    assert_eq!(body["error"], "LexiconConflict", "{body}");
    assert!(body.to_string().contains("record_scripts:named"), "{body}");
}

#[tokio::test]
#[serial]
async fn an_identical_lexicon_already_here_is_shared() {
    common::require_db!();
    let app = TestApp::new().await;
    let (status, body) = app
        .post_json_status("/admin/lexicons", json!({ "lexicon_json": record() }))
        .await;
    assert_eq!(status, 201, "{body}");
    let url = serve(
        &app,
        "s",
        json!({ "record_scripts": [RECORD], "capabilities": ["record_scripts:shipped"] }),
        HANDLER,
    )
    .await;
    let (status, body) = preview_status(&app, &url).await;
    assert_eq!(status, 400, "{body}");
    assert_eq!(body["error"], "LexiconConflict", "{body}");
    assert_eq!(
        body["lexicons"],
        json!([{ "id": RECORD, "held_by": { "kind": "manual" } }])
    );

    let shipped = json!({
        "record_scripts": [RECORD], "capabilities": ["record_scripts:named"],
    });
    let url = serve(&app, "p", shipped.clone(), HANDLER).await;
    let (status, preview) = preview_status(&app, &url).await;
    assert_eq!(status, 200, "{preview}");
    assert_eq!(preview["lexicons"][0]["status"], "shared");
    assert_eq!(
        preview["lexicons"][0]["held_by"],
        json!({ "kind": "manual" })
    );
    let (status, body) = app
        .post_json_status("/admin/plugins", acceptance(&url, &preview))
        .await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(body["record_scripts"], json!([RECORD]));
    assert_eq!(
        app.get_json(&format!("/admin/lexicons/{RECORD}")).await["layer"],
        "manual"
    );

    let url = serve(&app, "q", shipped, HANDLER).await;
    let (status, preview) = preview_status(&app, &url).await;
    assert_eq!(status, 200, "{preview}");
    assert_eq!(preview["lexicons"][1]["status"], "shared");
    assert_eq!(
        preview["lexicons"][1]["held_by"],
        json!({ "kind": "plugin", "id": "p" })
    );
    let (status, body) = app
        .post_json_status("/admin/plugins", acceptance(&url, &preview))
        .await;
    assert_eq!(status, 200, "{body}");
}

#[tokio::test]
#[serial]
async fn uninstalling_hands_a_shared_lexicon_to_the_plugin_sharing_it() {
    common::require_db!();
    let app = TestApp::new().await;
    let url = serve(&app, "p", json!({}), "").await;
    install_accepting(&app, &url).await;
    let url = serve(&app, "q", json!({}), "").await;
    let (status, preview) = preview_status(&app, &url).await;
    assert_eq!(status, 200, "{preview}");
    assert_eq!(preview["lexicons"][0]["status"], "shared");
    install_accepting(&app, &url).await;

    let remove = format!("/admin/plugins/p?remove_lexicons={RECORD},{QUERY}");
    let (status, body) = app.delete_json(&remove).await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(body["delete_records_jobs"], json!([]), "{body}");
    assert!(body["warnings"].to_string().contains("'q'"), "{body}");
    for id in [RECORD, QUERY] {
        let lexicon = app.get_json(&format!("/admin/lexicons/{id}")).await;
        assert_eq!(lexicon["layer"], "plugin", "{id}");
        assert_eq!(lexicon["plugin_id"], "q", "{id}");
    }
}

#[tokio::test]
#[serial]
async fn deleting_a_lexicon_a_plugin_shares_hands_it_to_that_plugin() {
    common::require_db!();
    let app = TestApp::new().await;
    let (status, body) = app
        .post_json_status("/admin/lexicons", json!({ "lexicon_json": record() }))
        .await;
    assert_eq!(status, 201, "{body}");
    let url = serve(&app, "q", json!({}), "").await;
    install_accepting(&app, &url).await;

    let (status, body) = app
        .delete_json(&format!("/admin/lexicons/{RECORD}?delete_records=true"))
        .await;
    assert_eq!(status, 400, "{body}");
    assert!(body.to_string().contains("'q'"), "{body}");
    assert_eq!(
        app.get_json(&format!("/admin/lexicons/{RECORD}")).await["layer"],
        "manual"
    );

    let (status, body) = app.delete_json(&format!("/admin/lexicons/{RECORD}")).await;
    assert_eq!(status, 200, "{body}");
    assert!(body["warnings"].to_string().contains("'q'"), "{body}");
    let lexicon = app.get_json(&format!("/admin/lexicons/{RECORD}")).await;
    assert_eq!(lexicon["layer"], "plugin");
    assert_eq!(lexicon["plugin_id"], "q");
}

/// `record()` with an optional property added.
fn extended() -> Value {
    let mut lexicon = record();
    lexicon["defs"]["main"]["record"]["properties"]["extra"] = json!({ "type": "string" });
    lexicon
}

#[tokio::test]
#[serial]
async fn a_compatible_copy_is_shared_and_says_how_it_matches() {
    common::require_db!();
    let app = TestApp::new().await;
    let mut described = query();
    described["description"] = json!("the operator's words");
    for lexicon in [record(), described] {
        let (status, body) = app
            .post_json_status("/admin/lexicons", json!({ "lexicon_json": lexicon }))
            .await;
        assert_eq!(status, 201, "{body}");
    }
    let url = serve(&app, "p", json!({ "lexicons": [extended(), query()] }), "").await;
    let (status, preview) = preview_status(&app, &url).await;
    assert_eq!(status, 200, "{preview}");
    assert_eq!(preview["lexicons"][0]["status"], "shared", "{preview}");
    assert_eq!(preview["lexicons"][0]["match"], "extends");
    assert_eq!(preview["lexicons"][1]["status"], "shared");
    assert_eq!(preview["lexicons"][1]["match"], "equivalent");
    install_accepting(&app, &url).await;
    let lexicon = app.get_json(&format!("/admin/lexicons/{RECORD}")).await;
    assert_eq!(lexicon["layer"], "manual");
    assert!(
        lexicon["lexicon_json"]["defs"]["main"]["record"]["properties"]
            .get("extra")
            .is_none(),
        "the operator's copy keeps answering"
    );
}

#[tokio::test]
#[serial]
async fn an_incompatible_copy_lists_what_it_changes() {
    common::require_db!();
    let app = TestApp::new().await;
    let (status, body) = app
        .post_json_status("/admin/lexicons", json!({ "lexicon_json": mine(record()) }))
        .await;
    assert_eq!(status, 201, "{body}");
    let url = serve(
        &app,
        "p",
        json!({ "record_scripts": [RECORD], "capabilities": ["record_scripts:shipped"] }),
        HANDLER,
    )
    .await;
    let (status, body) = preview_status(&app, &url).await;
    assert_eq!(status, 400, "{body}");
    assert_eq!(
        body["lexicons"][0]["changes"],
        json!([{ "path": "defs.main", "kind": "key_changed" }])
    );

    let url = serve(&app, "q", json!({}), "").await;
    let (status, preview) = preview_status(&app, &url).await;
    assert_eq!(status, 200, "{preview}");
    assert_eq!(preview["lexicons"][0]["status"], "held_elsewhere");
    assert_eq!(
        preview["lexicons"][0]["changes"],
        json!([{ "path": "defs.main", "kind": "key_changed" }])
    );
    assert!(preview["lexicons"][0].get("match").is_none());
}

#[tokio::test]
#[serial]
async fn a_copy_extending_a_network_lexicon_is_held_elsewhere() {
    common::require_db!();
    let app = TestApp::new().await;
    app.state
        .lexicons
        .put_network(
            &app.state.db,
            app.state.db_backend,
            RECORD,
            happyview::catalog::LexiconWrite {
                lexicon_json: record(),
                backfill: false,
                token_cost: None,
                authority_did: Some("did:plc:authority".into()),
                indexed: true,
                rate_limited: true,
            },
        )
        .await
        .unwrap();
    let url = serve(&app, "p", json!({ "lexicons": [extended(), query()] }), "").await;
    let (status, preview) = preview_status(&app, &url).await;
    assert_eq!(status, 200, "{preview}");
    assert_eq!(
        preview["lexicons"][0]["status"], "held_elsewhere",
        "{preview}"
    );
    assert_eq!(
        preview["lexicons"][0]["held_by"],
        json!({ "kind": "network" })
    );
    assert_eq!(
        preview["lexicons"][0]["changes"],
        json!([{ "path": "defs.main.record.properties.extra", "kind": "added_property" }])
    );
}

#[tokio::test]
#[serial]
async fn uninstalling_hands_a_lexicon_to_the_compatible_sharer_with_the_superset() {
    common::require_db!();
    let app = TestApp::new().await;
    let url = serve(&app, "a", json!({}), "").await;
    install_accepting(&app, &url).await;
    let mut described = record();
    described["description"] = json!("b's words");
    let url = serve(&app, "b", json!({ "lexicons": [described, query()] }), "").await;
    install_accepting(&app, &url).await;
    let url = serve(&app, "c", json!({ "lexicons": [extended(), query()] }), "").await;
    let (status, preview) = preview_status(&app, &url).await;
    assert_eq!(status, 200, "{preview}");
    assert_eq!(preview["lexicons"][0]["match"], "extends");
    install_accepting(&app, &url).await;

    let remove = format!("/admin/plugins/a?remove_lexicons={RECORD},{QUERY}");
    let (status, body) = app.delete_json(&remove).await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(body["delete_records_jobs"], json!([]), "{body}");
    let lexicon = app.get_json(&format!("/admin/lexicons/{RECORD}")).await;
    assert_eq!(lexicon["layer"], "plugin");
    assert_eq!(lexicon["plugin_id"], "c", "{lexicon}");
    assert!(
        lexicon["lexicon_json"]["defs"]["main"]["record"]["properties"]
            .get("extra")
            .is_some(),
        "the receiver's own copy answers"
    );
}

#[tokio::test]
#[serial]
async fn a_compatible_sharer_keeps_a_deleted_lexicons_records() {
    common::require_db!();
    let app = TestApp::new().await;
    let (status, body) = app
        .post_json_status(
            "/admin/lexicons",
            json!({ "lexicon_json": record(), "indexed": false }),
        )
        .await;
    assert_eq!(status, 201, "{body}");
    let url = serve(&app, "b", json!({ "lexicons": [extended(), query()] }), "").await;
    install_accepting(&app, &url).await;

    let (status, body) = app
        .delete_json(&format!("/admin/lexicons/{RECORD}?delete_records=true"))
        .await;
    assert_eq!(status, 400, "{body}");
    let (status, body) = app.delete_json(&format!("/admin/lexicons/{RECORD}")).await;
    assert_eq!(status, 200, "{body}");
    let lexicon = app.get_json(&format!("/admin/lexicons/{RECORD}")).await;
    assert_eq!(lexicon["plugin_id"], "b");
    assert_eq!(
        lexicon["indexed"], false,
        "the operator's settings carry across"
    );
}

/// `record()` with `name` added as an optional property.
fn with_property(name: &str) -> Value {
    let mut lexicon = record();
    lexicon["defs"]["main"]["record"]["properties"][name] = json!({ "type": "string" });
    lexicon
}

#[tokio::test]
#[serial]
async fn with_no_covering_sharer_a_deleted_lexicon_keeps_its_copy() {
    common::require_db!();
    let app = TestApp::new().await;
    let (status, body) = app
        .post_json_status(
            "/admin/lexicons",
            json!({ "lexicon_json": record(), "indexed": false }),
        )
        .await;
    assert_eq!(status, 201, "{body}");
    let created = app.get_json(&format!("/admin/lexicons/{RECORD}")).await["created_at"].clone();
    for (id, property) in [("b", "left"), ("c", "right")] {
        let url = serve(
            &app,
            id,
            json!({ "lexicons": [with_property(property)] }),
            "",
        )
        .await;
        install_accepting(&app, &url).await;
    }

    let (status, body) = app.delete_json(&format!("/admin/lexicons/{RECORD}")).await;
    assert_eq!(status, 200, "{body}");
    let warnings = body["warnings"].to_string();
    assert!(
        warnings.contains("'b'") && warnings.contains("'c'"),
        "{body}"
    );
    let lexicon = app.get_json(&format!("/admin/lexicons/{RECORD}")).await;
    assert_eq!(lexicon["plugin_id"], "b");
    assert_eq!(lexicon["lexicon_json"], record(), "the copy held is kept");
    assert_eq!(lexicon["indexed"], false);
    assert_eq!(
        lexicon["created_at"], created,
        "the row is handed over in place"
    );
}

#[tokio::test]
#[serial]
async fn a_deleted_network_lexicon_is_handed_over_in_place() {
    common::require_db!();
    let app = TestApp::new().await;
    app.state
        .lexicons
        .put_network(
            &app.state.db,
            app.state.db_backend,
            RECORD,
            happyview::catalog::LexiconWrite {
                lexicon_json: record(),
                backfill: false,
                token_cost: None,
                rate_limited: false,
                authority_did: Some("did:plc:authority".into()),
                indexed: false,
            },
        )
        .await
        .unwrap();
    let created = app.get_json(&format!("/admin/lexicons/{RECORD}")).await["created_at"].clone();
    let url = serve(&app, "b", json!({ "lexicons": [extended()] }), "").await;
    install_accepting(&app, &url).await;

    let (status, body) = app
        .delete_json(&format!("/admin/network-lexicons/{RECORD}"))
        .await;
    assert_eq!(status, 200, "{body}");
    let lexicon = app.get_json(&format!("/admin/lexicons/{RECORD}")).await;
    assert_eq!(lexicon["layer"], "plugin");
    assert_eq!(lexicon["plugin_id"], "b");
    assert_eq!(lexicon["lexicon_json"], extended());
    assert_eq!(lexicon["indexed"], false);
    assert_eq!(lexicon["rate_limited"], false);
    assert_eq!(lexicon["authority_did"], Value::Null);
    assert_eq!(lexicon["created_at"], created);
}

#[tokio::test]
#[serial]
async fn an_install_can_update_the_operators_copy_to_the_plugins() {
    common::require_db!();
    let app = TestApp::new().await;
    let (status, body) = app
        .post_json_status(
            "/admin/lexicons",
            json!({ "lexicon_json": record(), "indexed": false }),
        )
        .await;
    assert_eq!(status, 201, "{body}");
    let url = serve(&app, "p", json!({ "lexicons": [extended(), query()] }), "").await;

    let (status, preview) = preview_status(&app, &url).await;
    assert_eq!(status, 200, "{preview}");
    let shipped = preview["lexicons"].as_array().unwrap();
    let of = |id: &str| shipped.iter().find(|l| l["id"] == id).unwrap().clone();
    assert_eq!(of(RECORD)["match"], "extends", "{preview}");
    assert_eq!(of(RECORD)["updatable"], true, "{preview}");
    assert_eq!(of(QUERY).get("updatable"), None, "{preview}");

    let mut wrong = acceptance(&url, &preview);
    wrong["update_lexicons"] = json!([QUERY]);
    let (status, body) = app.post_json_status("/admin/plugins", wrong).await;
    assert_eq!(status, 400, "{body}");
    assert!(app.state.plugin_registry.get("p").await.is_none());

    let mut accepted = acceptance(&url, &preview);
    accepted["update_lexicons"] = json!([RECORD]);
    let (status, body) = app.post_json_status("/admin/plugins", accepted).await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(body["updated_lexicons"], json!([RECORD]), "{body}");
    assert!(body.get("not_updated_lexicons").is_none(), "{body}");
    let lexicon = app.get_json(&format!("/admin/lexicons/{RECORD}")).await;
    assert_eq!(lexicon["layer"], "manual", "it stays the operator's");
    assert_eq!(lexicon["lexicon_json"], extended());
    assert_eq!(lexicon["indexed"], false);
}

#[tokio::test]
#[serial]
async fn without_the_choice_an_install_leaves_the_operators_copy() {
    common::require_db!();
    let app = TestApp::new().await;
    let (status, body) = app
        .post_json_status("/admin/lexicons", json!({ "lexicon_json": record() }))
        .await;
    assert_eq!(status, 201, "{body}");
    let url = serve(&app, "p", json!({ "lexicons": [extended(), query()] }), "").await;
    install_accepting(&app, &url).await;
    let lexicon = app.get_json(&format!("/admin/lexicons/{RECORD}")).await;
    assert_eq!(lexicon["lexicon_json"], record());
}

#[tokio::test]
#[serial]
async fn an_operator_edit_a_plugin_relies_on_must_stay_compatible() {
    common::require_db!();
    let app = TestApp::new().await;
    let (status, body) = app
        .post_json_status("/admin/lexicons", json!({ "lexicon_json": record() }))
        .await;
    assert_eq!(status, 201, "{body}");
    let url = serve(&app, "p", json!({ "lexicons": [record()] }), "").await;
    install_accepting(&app, &url).await;

    let (status, body) = app
        .post_json_status("/admin/lexicons", json!({ "lexicon_json": mine(record()) }))
        .await;
    assert_eq!(status, 409, "{body}");
    assert_eq!(body["error"], "LexiconClaimed");
    assert_eq!(body["claims"][0]["plugin_id"], "p", "{body}");
    assert_eq!(
        app.get_json(&format!("/admin/lexicons/{RECORD}")).await["lexicon_json"],
        record()
    );

    let (status, body) = app
        .post_json_status("/admin/lexicons", json!({ "lexicon_json": extended() }))
        .await;
    assert!(status == 200 || status == 201, "{status}: {body}");
    let lexicon = app.get_json(&format!("/admin/lexicons/{RECORD}")).await;
    assert_eq!(lexicon["claims"][0]["plugin_id"], "p", "{lexicon}");
    assert_eq!(lexicon["claims"][0]["match"], "extended_by", "{lexicon}");
}

async fn network_record(app: &TestApp) {
    app.state
        .lexicons
        .put_network(
            &app.state.db,
            app.state.db_backend,
            RECORD,
            happyview::catalog::LexiconWrite {
                lexicon_json: record(),
                backfill: false,
                token_cost: None,
                authority_did: Some(AUTHORITY.into()),
                indexed: true,
                rate_limited: true,
            },
        )
        .await
        .unwrap();
}

const AUTHORITY: &str = "did:plc:authority";

/// A schema event from `AUTHORITY`, whose repo then proves `body` for
/// `RECORD`, or proves it holds nothing there.
async fn schema_event(app: &TestApp, action: &str, body: Option<Value>) {
    let signer = happyview::record_proof::fixture::Signer::new(4);
    app.state.lexicon_authorities.fix(
        &format!("{AUTHORITY}/{RECORD}"),
        signer.authority(AUTHORITY, &app.mock_server.uri()),
    );
    let car = match &body {
        Some(body) => signer.record_car(AUTHORITY, "com.atproto.lexicon.schema", RECORD, body),
        None => signer.record_car(
            AUTHORITY,
            "com.atproto.lexicon.schema",
            "com.example.zzz",
            &json!({}),
        ),
    };
    wiremock::Mock::given(wiremock::matchers::path("/xrpc/com.atproto.sync.getRecord"))
        .and(wiremock::matchers::query_param("did", AUTHORITY))
        .respond_with(wiremock::ResponseTemplate::new(200).set_body_bytes(car))
        .up_to_n_times(1)
        .mount(&app.mock_server)
        .await;
    let event = happyview::record_handler::RecordEvent {
        did: AUTHORITY.into(),
        collection: "com.atproto.lexicon.schema".into(),
        rkey: RECORD.into(),
        action: action.into(),
        record: body,
        cid: None,
        rev: None,
    };
    assert_eq!(
        happyview::record_handler::handle_record_event(&app.state, &event).await,
        happyview::record_handler::RecordOutcome::SchemaEvent
    );
}

#[tokio::test]
#[serial]
async fn a_network_update_a_plugin_cant_use_waits_for_the_operator() {
    common::require_db!();
    let app = TestApp::new().await;
    network_record(&app).await;
    let url = serve(&app, "p", json!({ "lexicons": [record()] }), "").await;
    install_accepting(&app, &url).await;

    schema_event(&app, "update", Some(mine(record()))).await;
    let lexicon = app.get_json(&format!("/admin/lexicons/{RECORD}")).await;
    assert_eq!(lexicon["lexicon_json"], record(), "{lexicon}");
    assert_eq!(lexicon["pending_update"]["kind"], "update", "{lexicon}");
    assert_eq!(lexicon["pending_update"]["plugins"], json!(["p"]));

    let pending = format!("/admin/network-lexicons/{RECORD}/pending");
    let (status, body) = app
        .post_json_status(&pending, json!({ "accept": true }))
        .await;
    assert_eq!(status, 409, "{body}");
    let (status, body) = app
        .post_json_status(&pending, json!({ "accept": false }))
        .await;
    assert_eq!(status, 204, "{body}");
    let lexicon = app.get_json(&format!("/admin/lexicons/{RECORD}")).await;
    assert!(lexicon.get("pending_update").is_none(), "{lexicon}");

    schema_event(&app, "update", Some(extended())).await;
    let lexicon = app.get_json(&format!("/admin/lexicons/{RECORD}")).await;
    assert_eq!(
        lexicon["lexicon_json"],
        extended(),
        "a compatible update applies"
    );
}

#[tokio::test]
#[serial]
async fn a_network_delete_a_plugin_relies_on_waits_for_the_operator() {
    common::require_db!();
    let app = TestApp::new().await;
    network_record(&app).await;
    let url = serve(&app, "p", json!({ "lexicons": [record()] }), "").await;
    install_accepting(&app, &url).await;

    schema_event(&app, "delete", None).await;
    let lexicon = app.get_json(&format!("/admin/lexicons/{RECORD}")).await;
    assert_eq!(lexicon["layer"], "network", "{lexicon}");
    assert_eq!(lexicon["pending_update"]["kind"], "delete", "{lexicon}");

    let (status, body) = app
        .post_json_status(
            &format!("/admin/network-lexicons/{RECORD}/pending"),
            json!({ "accept": true }),
        )
        .await;
    assert_eq!(status, 200, "{body}");
    let lexicon = app.get_json(&format!("/admin/lexicons/{RECORD}")).await;
    assert_eq!(lexicon["layer"], "plugin");
    assert_eq!(lexicon["plugin_id"], "p");
}

#[tokio::test]
#[serial]
async fn a_network_delete_nobody_relies_on_applies() {
    common::require_db!();
    let app = TestApp::new().await;
    network_record(&app).await;
    schema_event(&app, "delete", None).await;
    assert!(app.state.lexicons.get(RECORD).await.is_none());
}

#[tokio::test]
#[serial]
async fn a_plugin_with_a_wider_copy_takes_over_the_row() {
    common::require_db!();
    let app = TestApp::new().await;
    let narrow = serve(&app, "a", json!({ "lexicons": [record()] }), "").await;
    install_accepting(&app, &narrow).await;
    let wide = serve(&app, "b", json!({ "lexicons": [extended()] }), "").await;
    install_accepting(&app, &wide).await;
    let lexicon = app.get_json(&format!("/admin/lexicons/{RECORD}")).await;
    assert_eq!(lexicon["plugin_id"], "b", "{lexicon}");
    assert_eq!(lexicon["lexicon_json"], extended());

    let (status, body) = app
        .delete_json(&format!("/admin/plugins/b?remove_lexicons={RECORD}"))
        .await;
    assert_eq!(status, 200, "{body}");
    let lexicon = app.get_json(&format!("/admin/lexicons/{RECORD}")).await;
    assert_eq!(lexicon["plugin_id"], "a", "{lexicon}");
}

#[tokio::test]
#[serial]
async fn an_operators_copy_changed_since_the_check_is_not_updated() {
    common::require_db!();
    let app = TestApp::new().await;
    let (status, body) = app
        .post_json_status(
            "/admin/lexicons",
            json!({ "lexicon_json": record(), "indexed": false }),
        )
        .await;
    assert_eq!(status, 201, "{body}");
    let (db, backend) = (&app.state.db, app.state.db_backend);
    let checked = app.state.lexicons.manual_revision(RECORD).unwrap();
    let (status, body) = app
        .post_json_status(
            "/admin/lexicons",
            json!({ "lexicon_json": record(), "indexed": false }),
        )
        .await;
    assert_eq!(status, 200, "{body}");

    let stale = app
        .state
        .lexicons
        .update_manual_document(db, backend, RECORD, checked, extended())
        .await
        .unwrap();
    assert!(!stale);
    assert_eq!(app.state.lexicons.held_document(RECORD), Some(record()));

    let current = app.state.lexicons.manual_revision(RECORD).unwrap();
    let updated = app
        .state
        .lexicons
        .update_manual_document(db, backend, RECORD, current, extended())
        .await
        .unwrap();
    assert!(updated);
    let lexicon = app.get_json(&format!("/admin/lexicons/{RECORD}")).await;
    assert_eq!(lexicon["lexicon_json"], extended());
    assert_eq!(lexicon["indexed"], false);
    assert_eq!(lexicon["revision"], current + 1);
}

#[tokio::test]
#[serial]
async fn a_lexicon_delete_waits_for_a_plugin_change_in_progress() {
    common::require_db!();
    let app = TestApp::new().await;
    let (status, body) = app
        .post_json_status("/admin/lexicons", json!({ "lexicon_json": record() }))
        .await;
    assert_eq!(status, 201, "{body}");
    let url = serve(&app, "p", json!({ "lexicons": [record()] }), "").await;
    install_accepting(&app, &url).await;

    let changing = app.state.plugin_registry.lock_changes().await;
    let path = format!("/admin/lexicons/{RECORD}");
    let waited = tokio::time::timeout(
        std::time::Duration::from_millis(300),
        app.delete_json(&path),
    )
    .await;
    assert!(
        waited.is_err(),
        "the delete went ahead during a plugin change"
    );
    drop(changing);

    let (status, body) = app.delete_json(&path).await;
    assert_eq!(status, 200, "{body}");
    let lexicon = app.get_json(&path).await;
    assert_eq!(lexicon["plugin_id"], "p", "{lexicon}");
}

#[tokio::test]
#[serial]
async fn updating_a_kept_lexicon_to_a_plugins_copy_makes_it_the_operators() {
    common::require_db!();
    let app = TestApp::new().await;
    let url = serve(&app, "p", json!({}), "").await;
    install_accepting(&app, &url).await;
    let (status, body) = app
        .delete_json(&format!("/admin/plugins/p?keep_lexicons={RECORD},{QUERY}"))
        .await;
    assert_eq!(status, 200, "{body}");
    let origin = happyview::catalog::PluginOrigin {
        plugin_id: "p".into(),
        publisher_did: None,
    };
    assert!(app.state.lexicons.kept_from(RECORD, &origin));

    let revision = app.state.lexicons.manual_revision(RECORD).unwrap();
    let updated = app
        .state
        .lexicons
        .update_manual_document(
            &app.state.db,
            app.state.db_backend,
            RECORD,
            revision,
            extended(),
        )
        .await
        .unwrap();
    assert!(updated);
    assert!(!app.state.lexicons.kept_from(RECORD, &origin));

    let fresh = happyview::catalog::LexiconCatalog::new(happyview::project::shared_empty());
    fresh.load_from_db(&app.state.db).await.unwrap();
    assert!(
        !fresh.kept_from(RECORD, &origin),
        "cleared in the table too"
    );
}

const NEW_AUTHORITY: &str = "did:plc:newauthority";

async fn hold_new_authority(app: &TestApp, lexicon: Option<Value>) {
    let pending = happyview::plugin::claims::PendingUpdate::Authority {
        authority: NEW_AUTHORITY.into(),
        authority_changed_from: Some(AUTHORITY.into()),
        lexicon,
        plugins: vec!["p".into()],
    };
    assert!(
        app.state
            .lexicons
            .hold_network(&app.state.db, app.state.db_backend, RECORD, &pending)
            .await
            .unwrap()
    );
}

#[tokio::test]
#[serial]
async fn a_held_authority_change_is_applied_only_when_accepted() {
    common::require_db!();
    let app = TestApp::new().await;
    network_record(&app).await;
    let url = serve(&app, "p", json!({ "lexicons": [record()] }), "").await;
    install_accepting(&app, &url).await;
    hold_new_authority(&app, Some(extended())).await;

    let from_new = happyview::record_handler::RecordEvent {
        did: NEW_AUTHORITY.into(),
        collection: "com.atproto.lexicon.schema".into(),
        rkey: RECORD.into(),
        action: "update".into(),
        record: Some(extended()),
        cid: None,
        rev: None,
    };
    assert_eq!(
        happyview::record_handler::handle_record_event(&app.state, &from_new).await,
        happyview::record_handler::RecordOutcome::SchemaEvent
    );
    let path = format!("/admin/lexicons/{RECORD}");
    let lexicon = app.get_json(&path).await;
    assert_eq!(lexicon["lexicon_json"], record(), "{lexicon}");
    assert_eq!(lexicon["authority_did"], AUTHORITY);
    assert_eq!(lexicon["pending_update"]["kind"], "authority");

    let pending = format!("/admin/network-lexicons/{RECORD}/pending");
    let (status, body) = app
        .post_json_status(&pending, json!({ "accept": false }))
        .await;
    assert_eq!(status, 204, "{body}");
    let lexicon = app.get_json(&path).await;
    assert_eq!(lexicon["authority_did"], AUTHORITY, "{lexicon}");
    assert_eq!(lexicon["lexicon_json"], record());
    assert!(lexicon.get("pending_update").is_none());

    hold_new_authority(&app, Some(extended())).await;
    app.state.lexicon_authorities.fix(
        RECORD,
        happyview::record_proof::fixture::Signer::new(4)
            .authority(NEW_AUTHORITY, &app.mock_server.uri()),
    );
    let (status, body) = app
        .post_json_status(&pending, json!({ "accept": true }))
        .await;
    assert_eq!(status, 204, "{body}");
    let lexicon = app.get_json(&path).await;
    assert_eq!(lexicon["authority_did"], NEW_AUTHORITY, "{lexicon}");
    assert_eq!(lexicon["lexicon_json"], extended());
    assert!(lexicon.get("pending_update").is_none());
}

#[tokio::test]
#[serial]
async fn a_held_authority_change_isnt_accepted_once_the_nsid_resolves_elsewhere() {
    common::require_db!();
    let app = TestApp::new().await;
    network_record(&app).await;
    let url = serve(&app, "p", json!({ "lexicons": [record()] }), "").await;
    install_accepting(&app, &url).await;
    hold_new_authority(&app, Some(extended())).await;
    app.state.lexicon_authorities.fix(
        RECORD,
        happyview::record_proof::fixture::Signer::new(4)
            .authority(AUTHORITY, &app.mock_server.uri()),
    );

    let pending = format!("/admin/network-lexicons/{RECORD}/pending");
    let (status, body) = app
        .post_json_status(&pending, json!({ "accept": true }))
        .await;
    assert_eq!(status, 409, "{body}");
    let lexicon = app.get_json(&format!("/admin/lexicons/{RECORD}")).await;
    assert_eq!(lexicon["authority_did"], AUTHORITY, "{lexicon}");
    assert_eq!(lexicon["lexicon_json"], record());
    assert_eq!(lexicon["pending_update"]["kind"], "authority");

    let (status, body) = app
        .post_json_status(&pending, json!({ "accept": false }))
        .await;
    assert_eq!(status, 204, "{body}");
}

#[tokio::test]
#[serial]
async fn a_held_update_must_be_for_its_own_lexicon() {
    common::require_db!();
    let app = TestApp::new().await;
    network_record(&app).await;
    let mut other = record();
    other["id"] = json!("com.example.plugin.elsewhere");
    let pending = happyview::plugin::claims::PendingUpdate::Update {
        lexicon: other,
        plugins: vec![],
    };
    let held = app
        .state
        .lexicons
        .hold_network(&app.state.db, app.state.db_backend, RECORD, &pending)
        .await;
    assert!(held.is_err(), "{held:?}");
}

#[tokio::test]
#[serial]
async fn a_held_authority_change_survives_changes_from_the_current_authority() {
    common::require_db!();
    let app = TestApp::new().await;
    network_record(&app).await;
    let url = serve(&app, "p", json!({ "lexicons": [record()] }), "").await;
    install_accepting(&app, &url).await;
    hold_new_authority(&app, Some(extended())).await;
    let path = format!("/admin/lexicons/{RECORD}");

    let mut reworded = record();
    reworded["description"] = json!("reworded");
    schema_event(&app, "update", Some(reworded.clone())).await;
    let lexicon = app.get_json(&path).await;
    assert_eq!(
        lexicon["lexicon_json"], reworded,
        "a compatible change applies"
    );
    assert_eq!(lexicon["pending_update"]["kind"], "authority", "{lexicon}");

    schema_event(&app, "update", Some(mine(record()))).await;
    let lexicon = app.get_json(&path).await;
    assert_eq!(lexicon["lexicon_json"], reworded);
    assert_eq!(lexicon["pending_update"]["kind"], "authority", "{lexicon}");

    schema_event(&app, "delete", None).await;
    let lexicon = app.get_json(&path).await;
    assert_eq!(lexicon["layer"], "network");
    assert_eq!(lexicon["pending_update"]["kind"], "authority", "{lexicon}");
    assert_eq!(lexicon["pending_update"]["authority"], NEW_AUTHORITY);
}

#[tokio::test]
#[serial]
async fn a_network_lexicon_isnt_added_again_while_an_authority_change_waits() {
    common::require_db!();
    let app = TestApp::new().await;
    network_record(&app).await;
    let url = serve(&app, "p", json!({ "lexicons": [record()] }), "").await;
    install_accepting(&app, &url).await;
    hold_new_authority(&app, Some(extended())).await;

    let (status, body) = app
        .post_json_status("/admin/network-lexicons", json!({ "nsid": RECORD }))
        .await;
    assert_eq!(status, 409, "{body}");
    assert!(
        body.to_string().contains("accept or reject it first"),
        "{body}"
    );
    let lexicon = app.get_json(&format!("/admin/lexicons/{RECORD}")).await;
    assert_eq!(lexicon["pending_update"]["kind"], "authority", "{lexicon}");
}
