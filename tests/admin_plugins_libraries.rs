mod common;

use axum::body::Body;
use axum::http::Request;
use happyview::plugin::{LoadedPlugin, PluginInfo, PluginManifest, PluginSource};
use http_body_util::BodyExt;
use serde_json::{Value, json};
use serial_test::serial;
use tower::ServiceExt;
use wiremock::matchers::{method, path};
use wiremock::{Mock, ResponseTemplate};

use common::app::TestApp;

/// Duplicated from `tests/plugin_integration.rs`'s `graph_registry` module —
/// the smallest library `LoadedPlugin` with a set of dependencies.
fn library(id: &str, version: &str, deps: &[(&str, &str)]) -> LoadedPlugin {
    library_with_capabilities(id, version, deps, &[])
}

/// As `library`, but with a declared capability set — for the
/// `network:request:defined` allowed-hosts endpoint tests, which check what
/// a plugin declares rather than instantiate it.
fn library_with_capabilities(
    id: &str,
    version: &str,
    deps: &[(&str, &str)],
    capabilities: &[&str],
) -> LoadedPlugin {
    let deps_json: Vec<serde_json::Value> = deps
        .iter()
        .map(|(id, v)| serde_json::json!({"id": id, "version": v}))
        .collect();
    let manifest: PluginManifest = serde_json::from_value(serde_json::json!({
        "id": id, "name": id, "version": version, "api_version": "2",
        "plugin_type": "library", "dependencies": deps_json, "capabilities": capabilities,
    }))
    .unwrap();
    LoadedPlugin {
        info: PluginInfo {
            id: id.into(),
            name: id.into(),
            version: version.into(),
            api_version: "2".into(),
            icon_url: None,
            required_secrets: vec![],
            auth_type: "oauth2".into(),
            config_schema: None,
        },
        source: PluginSource::File {
            path: format!("/tmp/{id}").into(),
        },
        // Valid, trivial WASM — not `vec![]`, which `analyze_imports` (and so
        // `capabilities::report`) rejects as unparseable, leaving a parser error
        // in `capabilities.undeclared`.
        wasm_bytes: wat::parse_str(r#"(module (memory (export "memory") 1))"#).unwrap(),
        manifest: Some(manifest),
    }
}

/// Mount a manifest + WASM pair on `app.mock_server` at `/<id>/manifest.json`
/// and `/<id>/plugin.wasm`. The module imports `imports` (stub signatures —
/// preview never instantiates) and exports `memory`, `alloc`, `dealloc`.
async fn serve_plugin(app: &TestApp, id: &str, caps: &[&str], imports: &[&str]) {
    let manifest = json!({
        "id": id, "name": id, "version": "1.0.0", "api_version": "2",
        "plugin_type": "library", "capabilities": caps, "wasm_file": "plugin.wasm",
    });

    Mock::given(method("GET"))
        .and(path(format!("/{id}/manifest.json")))
        .respond_with(ResponseTemplate::new(200).set_body_json(manifest))
        .mount(&app.mock_server)
        .await;

    let imports_wat: String = imports
        .iter()
        .map(|n| format!(r#"(import "env" "{n}" (func))"#))
        .collect::<Vec<_>>()
        .join(" ");
    let wasm = wat::parse_str(format!(
        "(module {imports_wat} (memory (export \"memory\") 1) \
         (func (export \"alloc\") (param i32) (result i32) i32.const 8) \
         (func (export \"dealloc\") (param i32 i32)))"
    ))
    .unwrap();

    Mock::given(method("GET"))
        .and(path(format!("/{id}/plugin.wasm")))
        .respond_with(ResponseTemplate::new(200).set_body_raw(wasm, "application/wasm"))
        .mount(&app.mock_server)
        .await;
}

#[tokio::test]
#[serial]
async fn list_filters_by_type_and_exposes_dependencies() {
    common::require_db!();
    let app = TestApp::new().await;
    app.state
        .plugin_registry
        .install(library("db", "1.0.0", &[]))
        .await
        .unwrap();
    app.state
        .plugin_registry
        .install(library("record", "1.0.0", &[("db", "^1")]))
        .await
        .unwrap();
    app.install_fake_plugin("steam", "1.0.0").await;

    let body = app.get_json("/admin/plugins?type=library").await;
    let plugins = body["plugins"].as_array().unwrap();
    assert_eq!(plugins.len(), 2);
    let record = plugins.iter().find(|p| p["id"] == "record").unwrap();
    assert_eq!(record["plugin_type"], "library");
    assert_eq!(record["namespace"], "record");
    assert_eq!(record["dependencies"][0]["id"], "db");
    // The fixture declares nothing and imports nothing, so both should come
    // back empty — a regression in `capabilities::report()` on this fixture
    // (e.g. an unparseable-WASM error swallowed into `undeclared`) fails here.
    assert_eq!(record["capabilities"]["declared"], serde_json::json!([]));
    assert_eq!(record["capabilities"]["undeclared"], serde_json::json!([]));

    let all = app.get_json("/admin/plugins").await;
    assert_eq!(all["plugins"].as_array().unwrap().len(), 3);
    let steam = all["plugins"]
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["id"] == "steam")
        .unwrap();
    assert_eq!(steam["plugin_type"], "auth");
}

#[tokio::test]
#[serial]
async fn delete_is_refused_with_409_while_depended_upon() {
    common::require_db!();
    let app = TestApp::new().await;
    app.state
        .plugin_registry
        .install(library("db", "1.0.0", &[]))
        .await
        .unwrap();
    app.state
        .plugin_registry
        .install(library("record", "1.0.0", &[("db", "^1")]))
        .await
        .unwrap();

    let (status, body) = app.delete_json("/admin/plugins/db").await;
    assert_eq!(status, 409);
    assert_eq!(body["dependents"], serde_json::json!(["record"]));
    assert!(app.state.plugin_registry.get("db").await.is_some());

    let (status, body) = app.delete_json("/admin/plugins/db?force=true").await;
    assert_eq!(status, 200);
    assert_eq!(body["removed"], serde_json::json!(["record", "db"]));
    assert!(app.state.plugin_registry.get("record").await.is_none());
}

#[tokio::test]
#[serial]
async fn delete_without_dependents_still_returns_204() {
    common::require_db!();
    let app = TestApp::new().await;
    app.state
        .plugin_registry
        .install(library("http", "1.0.0", &[]))
        .await
        .unwrap();
    let (status, _) = app.delete_json("/admin/plugins/http").await;
    assert_eq!(status, 204);
}

#[tokio::test]
#[serial]
async fn preview_reports_capabilities_with_risk() {
    common::require_db!();
    let app = TestApp::new().await;
    serve_plugin(&app, "dbplug", &["database:write"], &["host_db_execute"]).await;
    let body = app
        .post_json(
            "/admin/plugins/preview",
            serde_json::json!({"url": format!("{}/dbplug/manifest.json", app.mock_server.uri())}),
        )
        .await;
    assert_eq!(body["plugin_type"], "library");
    assert_eq!(
        body["capabilities"]["declared"][0]["name"],
        "database:write"
    );
    assert_eq!(body["capabilities"]["declared"][0]["risk"], "critical");
    assert_eq!(body["capabilities"]["undeclared"], serde_json::json!([]));
    assert_eq!(body["sha256"].as_str().unwrap().len(), 64);
}

#[tokio::test]
#[serial]
async fn preview_refuses_undeclared_imports() {
    common::require_db!();
    let app = TestApp::new().await;
    serve_plugin(&app, "sneaky", &[], &["host_db_execute"]).await;
    let (status, body) = app
        .post_json_status(
            "/admin/plugins/preview",
            serde_json::json!({"url": format!("{}/sneaky/manifest.json", app.mock_server.uri())}),
        )
        .await;
    assert_eq!(status, 400);
    assert!(body["error"].as_str().unwrap().contains("host_db_execute"));
}

#[tokio::test]
#[serial]
async fn install_requires_consent_to_cover_every_capability() {
    common::require_db!();
    let app = TestApp::new().await;
    serve_plugin(
        &app,
        "dbplug",
        &["database:write", "kv:read"],
        &["host_db_execute", "host_kv_get"],
    )
    .await;
    let url = format!("{}/dbplug/manifest.json", app.mock_server.uri());
    let (status, body) = app
        .post_json_status(
            "/admin/plugins",
            serde_json::json!({"url": url, "accepted_capabilities": ["kv:read"]}),
        )
        .await;
    assert_eq!(status, 400);
    assert!(body["error"].as_str().unwrap().contains("database:write"));

    let (status, _) = app
        .post_json_status(
            "/admin/plugins",
            serde_json::json!({"url": url, "accepted_capabilities": ["kv:read", "database:write"]}),
        )
        .await;
    assert_eq!(status, 200);
}

/// Omitting `accepted_capabilities` grants nothing, rather than everything.
///
/// This is the shape the check used to miss: the field was optional, and an
/// absent one skipped the comparison entirely, so a caller holding an admin
/// credential installed a plugin with every capability it declared — here
/// `caller:email` and `database:write`, both High risk — without any of them
/// being accepted, and the install's event log recorded no capabilities at
/// all. A body that says nothing cannot be read as consent to everything.
#[tokio::test]
#[serial]
async fn install_without_an_accepted_list_accepts_nothing() {
    common::require_db!();
    let app = TestApp::new().await;
    serve_plugin(
        &app,
        "silentplug",
        &["caller:email", "database:write"],
        &["host_caller_get_email", "host_db_execute"],
    )
    .await;
    let url = format!("{}/silentplug/manifest.json", app.mock_server.uri());

    let (status, body) = app
        .post_json_status("/admin/plugins", serde_json::json!({ "url": url }))
        .await;
    assert_eq!(status, 400, "{body}");
    let error = body["error"].as_str().unwrap();
    assert!(error.contains("caller:email"), "{error}");
    assert!(error.contains("database:write"), "{error}");

    // The refusal is about consent, not about the plugin: accepting both
    // installs the very same plugin.
    let (status, body) = app
        .post_json_status(
            "/admin/plugins",
            serde_json::json!({
                "url": url,
                "accepted_capabilities": ["caller:email", "database:write"],
            }),
        )
        .await;
    assert_eq!(status, 200, "{body}");
}

/// A plugin that declares no capabilities still installs with no list.
///
/// Accepting nothing covers a declared set that is empty, so the stricter
/// check costs nothing here. Worth pinning: it is why this change does not
/// reach the registry and official-plugin tests, whose fixtures declare
/// `"capabilities": []` and install without the field.
#[tokio::test]
#[serial]
async fn a_plugin_declaring_no_capabilities_installs_without_an_accepted_list() {
    common::require_db!();
    let app = TestApp::new().await;
    serve_plugin(&app, "harmless", &[], &[]).await;
    let url = format!("{}/harmless/manifest.json", app.mock_server.uri());

    let (status, body) = app
        .post_json_status("/admin/plugins", serde_json::json!({ "url": url }))
        .await;
    assert_eq!(status, 200, "{body}");
}

#[tokio::test]
#[serial]
async fn reload_requires_consent_to_cover_new_capabilities() {
    common::require_db!();
    let app = TestApp::new().await;

    // v1 only needs kv:read, and is installed with consent to exactly that.
    serve_plugin(&app, "dbplug2", &["kv:read"], &["host_kv_get"]).await;
    let v1_url = format!("{}/dbplug2/manifest.json", app.mock_server.uri());
    let (status, _) = app
        .post_json_status(
            "/admin/plugins",
            serde_json::json!({"url": v1_url, "accepted_capabilities": ["kv:read"]}),
        )
        .await;
    assert_eq!(status, 200);

    // v2 is served under a second URL, same plugin id, and now also needs
    // database:write.
    let manifest = json!({
        "id": "dbplug2", "name": "dbplug2", "version": "1.0.0", "api_version": "2",
        "plugin_type": "library", "capabilities": ["kv:read", "database:write"],
        "wasm_file": "plugin.wasm",
    });
    Mock::given(method("GET"))
        .and(path("/dbplug2-v2/manifest.json"))
        .respond_with(ResponseTemplate::new(200).set_body_json(manifest))
        .mount(&app.mock_server)
        .await;
    let imports_wat: String = ["host_kv_get", "host_db_execute"]
        .iter()
        .map(|n| format!(r#"(import "env" "{n}" (func))"#))
        .collect::<Vec<_>>()
        .join(" ");
    let wasm = wat::parse_str(format!(
        "(module {imports_wat} (memory (export \"memory\") 1) \
         (func (export \"alloc\") (param i32) (result i32) i32.const 8) \
         (func (export \"dealloc\") (param i32 i32)))"
    ))
    .unwrap();
    Mock::given(method("GET"))
        .and(path("/dbplug2-v2/plugin.wasm"))
        .respond_with(ResponseTemplate::new(200).set_body_raw(wasm, "application/wasm"))
        .mount(&app.mock_server)
        .await;
    let v2_url = format!("{}/dbplug2-v2/manifest.json", app.mock_server.uri());

    let (status, body) = app
        .post_json_status(
            "/admin/plugins/dbplug2/reload",
            serde_json::json!({"url": v2_url, "accepted_capabilities": ["kv:read"]}),
        )
        .await;
    assert_eq!(status, 400);
    assert!(body["error"].as_str().unwrap().contains("database:write"));
    // The refusal happens before the old version is removed, so it must
    // still be installed and unaffected.
    assert!(app.state.plugin_registry.get("dbplug2").await.is_some());

    let (status, _) = app
        .post_json_status(
            "/admin/plugins/dbplug2/reload",
            serde_json::json!({"url": v2_url, "accepted_capabilities": ["kv:read", "database:write"]}),
        )
        .await;
    assert_eq!(status, 200);
}

/// A reload that names no accepted capabilities accepts none of them, and
/// leaves the installed version running.
///
/// The reload body is optional in full, so this is the same hole as the
/// install one and one step further: a caller could re-point an installed
/// plugin at a build that imports anything and send no body at all. The
/// refusal has to come before the old version is removed, or refusing the
/// reload would still have uninstalled what was working.
#[tokio::test]
#[serial]
async fn reload_without_an_accepted_list_accepts_nothing() {
    common::require_db!();
    let app = TestApp::new().await;

    serve_plugin(&app, "quietplug", &["kv:read"], &["host_kv_get"]).await;
    let v1_url = format!("{}/quietplug/manifest.json", app.mock_server.uri());
    let (status, body) = app
        .post_json_status(
            "/admin/plugins",
            serde_json::json!({"url": v1_url, "accepted_capabilities": ["kv:read"]}),
        )
        .await;
    assert_eq!(status, 200, "{body}");

    let (status, body) = app
        .post_json_status("/admin/plugins/quietplug/reload", serde_json::json!({}))
        .await;
    assert_eq!(status, 400, "{body}");
    assert!(body["error"].as_str().unwrap().contains("kv:read"));

    // Refused, and still installed with what it was installed with.
    let body = app.get_json("/admin/plugins").await;
    let still_there = body
        .as_array()
        .or_else(|| body["plugins"].as_array())
        .expect("a list of plugins")
        .iter()
        .any(|p| p["id"] == "quietplug");
    assert!(
        still_there,
        "the refused reload uninstalled the plugin: {body}"
    );
}

/// A library module whose `get_api_surface` answers `surface` verbatim from a
/// data segment, served like [`serve_plugin`]'s.
async fn serve_library_with_surface(app: &TestApp, id: &str, surface: &Value) {
    let manifest = json!({
        "id": id, "name": id, "version": "1.0.0", "api_version": "2",
        "plugin_type": "library", "namespace": id, "capabilities": [], "wasm_file": "plugin.wasm",
    });
    Mock::given(method("GET"))
        .and(path(format!("/{id}/manifest.json")))
        .respond_with(ResponseTemplate::new(200).set_body_json(manifest))
        .mount(&app.mock_server)
        .await;
    let wasm = surface_wasm(surface);
    Mock::given(method("GET"))
        .and(path(format!("/{id}/plugin.wasm")))
        .respond_with(ResponseTemplate::new(200).set_body_raw(wasm, "application/wasm"))
        .mount(&app.mock_server)
        .await;
}

fn surface_wasm(surface: &Value) -> Vec<u8> {
    let body = json!({ "ok": surface }).to_string();
    let escaped: String = body.bytes().map(|b| format!("\\{b:02x}")).collect();
    wat::parse_str(format!(
        "(module (memory (export \"memory\") 1) \
         (data (i32.const 1024) \"{escaped}\") \
         (func (export \"alloc\") (param i32) (result i32) i32.const 8192) \
         (func (export \"dealloc\") (param i32 i32)) \
         (func (export \"get_api_surface\") (result i64) \
           (i64.or (i64.shl (i64.const 1024) (i64.const 32)) (i64.const {len}))) \
         (func (export \"call\") (param i32 i32) (result i64) i64.const 0))",
        len = body.len()
    ))
    .unwrap()
}

/// One installed before the check existed reaches `api_surface` instead,
/// which reports it and caches nothing.
#[tokio::test]
#[serial]
async fn an_installed_library_whose_surface_does_not_parse_is_reported() {
    common::require_db!();
    let app = TestApp::new().await;
    let surface = json!({"namespace": "old", "exports": [{"name": "get", "params": [{"name": "n", "type": "integer |"}]}]});
    let mut plugin = library("old", "1.0.0", &[]);
    plugin.wasm_bytes = surface_wasm(&surface);
    // Without a namespace `library_index` would skip it before reading.
    plugin.manifest.as_mut().unwrap().namespace = Some("old".into());
    app.state.plugin_registry.register(plugin).await;

    let executor = app.state.plugin_executor();
    let error = executor.api_surface("old").await.unwrap_err();
    assert_eq!(
        error.to_string(),
        "library old describes itself wrongly: export 'get', param 'n': 'integer |': expected a type at column 10"
    );
    assert!(
        app.state
            .plugin_registry
            .cached_api_surface("old")
            .await
            .is_none()
    );
    assert!(
        executor
            .library_index()
            .await
            .iter()
            .all(|entry| entry.id != "old")
    );
}

#[tokio::test]
#[serial]
async fn a_library_whose_surface_does_not_parse_is_refused() {
    common::require_db!();
    let app = TestApp::new().await;
    serve_library_with_surface(
        &app,
        "badsurface",
        &json!({"namespace": "badsurface", "exports": [{"name": "get", "returns": "Nope"}]}),
    )
    .await;
    serve_library_with_surface(
        &app,
        "goodsurface",
        &json!({"namespace": "goodsurface", "exports": [{"name": "get", "returns": "string?"}]}),
    )
    .await;

    let url = format!("{}/badsurface/manifest.json", app.mock_server.uri());
    let (status, body) = app
        .post_json_status(
            "/admin/plugins",
            json!({"url": url, "accepted_capabilities": []}),
        )
        .await;
    assert_eq!(status, 400, "{body}");
    assert_eq!(
        body["error"].as_str().unwrap(),
        "library badsurface describes itself wrongly: export 'get', returns: 'Nope' names no type in this surface's types"
    );
    assert!(app.state.plugin_registry.get("badsurface").await.is_none());

    let url = format!("{}/goodsurface/manifest.json", app.mock_server.uri());
    let (status, body) = app
        .post_json_status(
            "/admin/plugins",
            json!({"url": url, "accepted_capabilities": []}),
        )
        .await;
    assert_eq!(status, 200, "{body}");

    // Reloading the good one onto the bad module is refused the same way and
    // leaves the installed version in place.
    let bad_url = format!("{}/badsurface/manifest.json", app.mock_server.uri());
    let (status, _) = app
        .post_json_status(
            "/admin/plugins/goodsurface/reload",
            json!({"url": bad_url, "accepted_capabilities": []}),
        )
        .await;
    assert_eq!(status, 400);
    assert!(app.state.plugin_registry.get("goodsurface").await.is_some());
}

// ---------------------------------------------------------------------------
// `network:request:defined` allowed-hosts endpoints
// ---------------------------------------------------------------------------

async fn json_body(resp: axum::response::Response) -> Value {
    let body = resp.into_body().collect().await.unwrap().to_bytes();
    if body.is_empty() {
        Value::Null
    } else {
        serde_json::from_slice(&body).unwrap()
    }
}

fn admin_get(
    uri: &str,
    cookie: (axum::http::HeaderName, axum::http::HeaderValue),
) -> Request<Body> {
    Request::builder()
        .uri(uri)
        .header(cookie.0, cookie.1)
        .body(Body::empty())
        .unwrap()
}

fn admin_put(
    uri: &str,
    cookie: (axum::http::HeaderName, axum::http::HeaderValue),
    body: &Value,
) -> Request<Body> {
    Request::builder()
        .method("PUT")
        .uri(uri)
        .header(cookie.0, cookie.1)
        .header("content-type", "application/json")
        .body(Body::from(serde_json::to_vec(body).unwrap()))
        .unwrap()
}

/// `happyview_plugin_configs.plugin_id` is a foreign key into
/// `happyview_plugins` (see `src/plugin/config.rs`'s own test helper of the
/// same shape) — a plugin installed directly into the in-memory registry,
/// bypassing the admin install endpoint, needs a matching row before the PUT
/// endpoint can store anything for it. An upsert, not a plain insert: `id`
/// is this test's identifier and the harness's Postgres truncation list
/// (`tests/common/db.rs`) does not reset `happyview_plugins` between test
/// binary runs, so a plain `INSERT` would only succeed once.
async fn insert_plugin_row(app: &TestApp, id: &str) {
    let sql = happyview::db::adapt_sql(
        "INSERT INTO happyview_plugins (id, source, api_version) VALUES (?, 'file', '2')
         ON CONFLICT (id) DO UPDATE SET source = excluded.source",
        app.state.db_backend,
    );
    happyview::db::query(&sql)
        .bind(id)
        .execute(&app.state.db)
        .await
        .unwrap();
}

#[tokio::test]
#[serial]
async fn allowed_hosts_round_trips_through_put_and_get() {
    common::require_db!();
    let app = TestApp::new().await;
    app.state
        .plugin_registry
        .install(library_with_capabilities(
            "netdefined",
            "1.0.0",
            &[],
            &["network:request:defined"],
        ))
        .await
        .unwrap();
    insert_plugin_row(&app, "netdefined").await;

    let resp = app
        .router
        .clone()
        .oneshot(admin_put(
            "/admin/plugins/netdefined/allowed-hosts",
            app.admin_cookie(),
            &json!({"hosts": ["api.example.com", "*.cdn.example.com"]}),
        ))
        .await
        .unwrap();
    assert_eq!(resp.status().as_u16(), 200);
    let body = json_body(resp).await;
    assert_eq!(
        body["hosts"],
        json!(["api.example.com", "*.cdn.example.com"])
    );

    let resp = app
        .router
        .clone()
        .oneshot(admin_get(
            "/admin/plugins/netdefined/allowed-hosts",
            app.admin_cookie(),
        ))
        .await
        .unwrap();
    assert_eq!(resp.status().as_u16(), 200);
    let body = json_body(resp).await;
    assert_eq!(
        body["hosts"],
        json!(["api.example.com", "*.cdn.example.com"])
    );
}

#[tokio::test]
#[serial]
async fn allowed_hosts_put_rejects_an_invalid_host_by_name() {
    common::require_db!();
    let app = TestApp::new().await;
    app.state
        .plugin_registry
        .install(library_with_capabilities(
            "netdefined2",
            "1.0.0",
            &[],
            &["network:request:defined"],
        ))
        .await
        .unwrap();
    insert_plugin_row(&app, "netdefined2").await;

    let resp = app
        .router
        .clone()
        .oneshot(admin_put(
            "/admin/plugins/netdefined2/allowed-hosts",
            app.admin_cookie(),
            &json!({"hosts": ["http://not-a-host"]}),
        ))
        .await
        .unwrap();
    assert_eq!(resp.status().as_u16(), 400);
    let body = json_body(resp).await;
    assert!(
        body["error"]
            .as_str()
            .unwrap()
            .contains("http://not-a-host"),
        "{body}"
    );
}

#[tokio::test]
#[serial]
async fn allowed_hosts_refused_for_a_plugin_that_does_not_declare_the_capability() {
    common::require_db!();
    let app = TestApp::new().await;
    app.state
        .plugin_registry
        .install(library("plain", "1.0.0", &[]))
        .await
        .unwrap();
    insert_plugin_row(&app, "plain").await;

    let resp = app
        .router
        .clone()
        .oneshot(admin_put(
            "/admin/plugins/plain/allowed-hosts",
            app.admin_cookie(),
            &json!({"hosts": ["api.example.com"]}),
        ))
        .await
        .unwrap();
    assert_eq!(resp.status().as_u16(), 400);
    let body = json_body(resp).await;
    assert!(
        body["error"]
            .as_str()
            .unwrap()
            .contains("network:request:defined"),
        "{body}"
    );

    let resp = app
        .router
        .clone()
        .oneshot(admin_get(
            "/admin/plugins/plain/allowed-hosts",
            app.admin_cookie(),
        ))
        .await
        .unwrap();
    assert_eq!(resp.status().as_u16(), 400);
}

#[tokio::test]
#[serial]
async fn allowed_hosts_unknown_plugin_returns_404() {
    common::require_db!();
    let app = TestApp::new().await;

    let resp = app
        .router
        .clone()
        .oneshot(admin_get(
            "/admin/plugins/does-not-exist/allowed-hosts",
            app.admin_cookie(),
        ))
        .await
        .unwrap();
    assert_eq!(resp.status().as_u16(), 404);

    let resp = app
        .router
        .clone()
        .oneshot(admin_put(
            "/admin/plugins/does-not-exist/allowed-hosts",
            app.admin_cookie(),
            &json!({"hosts": []}),
        ))
        .await
        .unwrap();
    assert_eq!(resp.status().as_u16(), 404);
}

#[tokio::test]
#[serial]
async fn allowed_hosts_requires_permission() {
    common::require_db!();
    let app = TestApp::new().await;
    app.state
        .plugin_registry
        .install(library_with_capabilities(
            "netdefined3",
            "1.0.0",
            &[],
            &["network:request:defined"],
        ))
        .await
        .unwrap();
    insert_plugin_row(&app, "netdefined3").await;

    let non_admin = common::auth::admin_cookie_header("did:plc:notadmin", &app.state.cookie_key);

    let resp = app
        .router
        .clone()
        .oneshot(admin_get(
            "/admin/plugins/netdefined3/allowed-hosts",
            non_admin.clone(),
        ))
        .await
        .unwrap();
    assert_eq!(resp.status().as_u16(), 403);

    let resp = app
        .router
        .clone()
        .oneshot(admin_put(
            "/admin/plugins/netdefined3/allowed-hosts",
            non_admin,
            &json!({"hosts": ["api.example.com"]}),
        ))
        .await
        .unwrap();
    assert_eq!(resp.status().as_u16(), 403);
}

// ---------------------------------------------------------------------------
// Typed plugin settings
// ---------------------------------------------------------------------------

fn library_with_settings(id: &str, settings: Value) -> LoadedPlugin {
    let mut plugin = library(id, "1.0.0", &[]);
    let mut manifest = serde_json::to_value(plugin.manifest.take().unwrap()).unwrap();
    manifest["settings"] = settings;
    plugin.manifest = Some(serde_json::from_value(manifest).unwrap());
    plugin
}

#[tokio::test]
#[serial]
async fn settings_round_trip_and_fill_in_defaults() {
    common::require_db!();
    let app = TestApp::new().await;
    app.state
        .plugin_registry
        .install(library_with_settings(
            "settingslib",
            json!([
                { "key": "hosts", "name": "Hosts", "type": "list", "default": [] },
                { "key": "strict", "name": "Strict", "type": "bool", "default": true },
                { "key": "mode", "name": "Mode", "type": "enum", "options": ["allow", "block"] },
            ]),
        ))
        .await
        .unwrap();
    insert_plugin_row(&app, "settingslib").await;
    // The harness keeps plugin config rows between runs; start from none set.
    happyview::plugin::settings::store(
        &app.state.db,
        app.state.db_backend,
        "settingslib",
        serde_json::Map::new(),
    )
    .await
    .unwrap();

    let resp = app
        .router
        .clone()
        .oneshot(admin_get(
            "/admin/plugins/settingslib/settings",
            app.admin_cookie(),
        ))
        .await
        .unwrap();
    assert_eq!(resp.status().as_u16(), 200);
    let body = json_body(resp).await;
    assert_eq!(body["definitions"].as_array().unwrap().len(), 3);
    assert_eq!(
        body["values"],
        json!({ "hosts": [], "strict": true, "mode": null })
    );
    assert_eq!(body["stored"], json!({}));

    let resp = app
        .router
        .clone()
        .oneshot(admin_put(
            "/admin/plugins/settingslib/settings",
            app.admin_cookie(),
            &json!({ "values": { "hosts": ["groups.example"], "mode": "block" } }),
        ))
        .await
        .unwrap();
    assert_eq!(resp.status().as_u16(), 200);
    let body = json_body(resp).await;
    assert_eq!(
        body["values"],
        json!({ "hosts": ["groups.example"], "strict": true, "mode": "block" })
    );
    assert_eq!(
        body["stored"],
        json!({ "hosts": ["groups.example"], "mode": "block" })
    );

    let resp = app
        .router
        .clone()
        .oneshot(admin_put(
            "/admin/plugins/settingslib/settings",
            app.admin_cookie(),
            &json!({ "values": { "mode": "sometimes" } }),
        ))
        .await
        .unwrap();
    assert_eq!(resp.status().as_u16(), 400);
    let body = json_body(resp).await;
    assert!(
        body["error"]
            .as_str()
            .unwrap()
            .contains("one of allow, block"),
        "{body}"
    );
}

/// Serves `manifest` at `/<id>/manifest.json`, ahead of any mounted with a
/// larger `priority`, standing in for a source changed between two reads.
async fn serve_changed_manifest(app: &TestApp, id: &str, manifest: Value, priority: u8) {
    Mock::given(method("GET"))
        .and(path(format!("/{id}/manifest.json")))
        .respond_with(ResponseTemplate::new(200).set_body_json(manifest))
        .with_priority(priority)
        .mount(&app.mock_server)
        .await;
}

fn kv_manifest(id: &str, extra: Value) -> Value {
    let mut manifest = json!({
        "id": id, "name": id, "version": "1.0.0", "api_version": "2",
        "plugin_type": "library", "capabilities": ["kv:read"], "wasm_file": "plugin.wasm",
    });
    for (k, v) in extra.as_object().unwrap() {
        manifest[k] = v.clone();
    }
    manifest
}

/// Previews the plugin at `url`, returning the install body that accepts
/// exactly what the preview showed.
async fn previewed_install(app: &TestApp, url: &str) -> Value {
    let (status, preview) = app
        .post_json_status("/admin/plugins/preview", json!({ "url": url }))
        .await;
    assert_eq!(status, 200, "{preview}");
    let digest = preview["preview_digest"]
        .as_str()
        .expect("a preview digest");
    json!({
        "url": preview["manifest_url"],
        "preview_digest": digest,
        "accepted_capabilities": ["kv:read"],
    })
}

#[tokio::test]
#[serial]
async fn installs_a_plugin_unchanged_since_its_preview() {
    common::require_db!();
    let app = TestApp::new().await;
    serve_plugin(&app, "steady", &["kv:read"], &["host_kv_get"]).await;
    let url = format!("{}/steady/manifest.json", app.mock_server.uri());

    let body = previewed_install(&app, &url).await;
    let (status, body) = app.post_json_status("/admin/plugins", body).await;
    assert_eq!(status, 200, "{body}");
}

#[tokio::test]
#[serial]
async fn refuses_an_install_whose_manifest_changed_since_preview() {
    common::require_db!();
    let app = TestApp::new().await;
    serve_plugin(&app, "shifty", &["kv:read"], &["host_kv_get"]).await;
    let url = format!("{}/shifty/manifest.json", app.mock_server.uri());
    let body = previewed_install(&app, &url).await;

    serve_changed_manifest(
        &app,
        "shifty",
        kv_manifest(
            "shifty",
            json!({"required_secrets": [{"key": "PLUGIN_SHIFTY_TOKEN", "name": "Token"}]}),
        ),
        1,
    )
    .await;

    let (status, refusal) = app.post_json_status("/admin/plugins", body.clone()).await;
    assert_eq!(status, 409, "{refusal}");
    assert!(
        refusal["error"]
            .as_str()
            .unwrap()
            .contains("changed since it was previewed"),
        "{refusal}"
    );
    assert!(app.state.plugin_registry.get("shifty").await.is_none());

    let body = previewed_install(&app, &url).await;
    let (status, body) = app.post_json_status("/admin/plugins", body).await;
    assert_eq!(status, 200, "{body}");
}

#[tokio::test]
#[serial]
async fn refuses_an_install_whose_module_changed_since_preview() {
    common::require_db!();
    let app = TestApp::new().await;
    serve_plugin(&app, "swapped", &["kv:read"], &["host_kv_get"]).await;
    let url = format!("{}/swapped/manifest.json", app.mock_server.uri());
    let body = previewed_install(&app, &url).await;

    let other = wat::parse_str(
        "(module (import \"env\" \"host_kv_get\" (func)) (memory (export \"memory\") 2) \
         (func (export \"alloc\") (param i32) (result i32) i32.const 16) \
         (func (export \"dealloc\") (param i32 i32)))",
    )
    .unwrap();
    Mock::given(method("GET"))
        .and(path("/swapped/plugin.wasm"))
        .respond_with(ResponseTemplate::new(200).set_body_raw(other, "application/wasm"))
        .with_priority(1)
        .mount(&app.mock_server)
        .await;

    let (status, refusal) = app.post_json_status("/admin/plugins", body).await;
    assert_eq!(status, 409, "{refusal}");
}

#[tokio::test]
#[serial]
async fn an_install_naming_no_preview_is_checked_against_consent_alone() {
    common::require_db!();
    let app = TestApp::new().await;
    serve_plugin(&app, "unpinned", &["kv:read"], &["host_kv_get"]).await;
    let url = format!("{}/unpinned/manifest.json", app.mock_server.uri());
    serve_changed_manifest(
        &app,
        "unpinned",
        kv_manifest(
            "unpinned",
            json!({"required_secrets": [{"key": "PLUGIN_UNPINNED_TOKEN", "name": "Token"}]}),
        ),
        1,
    )
    .await;

    let (status, body) = app
        .post_json_status(
            "/admin/plugins",
            json!({"url": url, "accepted_capabilities": ["kv:read"]}),
        )
        .await;
    assert_eq!(status, 200, "{body}");
}

#[tokio::test]
#[serial]
async fn refuses_a_reload_whose_manifest_changed_since_preview() {
    common::require_db!();
    let app = TestApp::new().await;
    serve_plugin(&app, "drifty", &["kv:read"], &["host_kv_get"]).await;
    let url = format!("{}/drifty/manifest.json", app.mock_server.uri());
    let (status, body) = app
        .post_json_status(
            "/admin/plugins",
            json!({"url": url, "accepted_capabilities": ["kv:read"]}),
        )
        .await;
    assert_eq!(status, 200, "{body}");

    serve_changed_manifest(
        &app,
        "drifty",
        kv_manifest("drifty", json!({"version": "1.1.0"})),
        2,
    )
    .await;
    let previewed = previewed_install(&app, &url).await;
    let reload = json!({
        "preview_digest": previewed["preview_digest"],
        "accepted_capabilities": ["kv:read"],
    });

    serve_changed_manifest(
        &app,
        "drifty",
        kv_manifest(
            "drifty",
            json!({"version": "1.2.0", "description": "Not what was shown."}),
        ),
        1,
    )
    .await;
    let (status, refusal) = app
        .post_json_status("/admin/plugins/drifty/reload", reload)
        .await;
    assert_eq!(status, 409, "{refusal}");
    let installed = app.state.plugin_registry.get("drifty").await.unwrap();
    assert_eq!(installed.info.version, "1.0.0");

    let previewed = previewed_install(&app, &url).await;
    let (status, body) = app
        .post_json_status(
            "/admin/plugins/drifty/reload",
            json!({
                "preview_digest": previewed["preview_digest"],
                "accepted_capabilities": ["kv:read"],
            }),
        )
        .await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(body["version"], "1.2.0");
}
