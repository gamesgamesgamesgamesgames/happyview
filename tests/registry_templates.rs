//! A template named by its registry project: resolved through the registry,
//! its package checked against the CID its version names, and installed
//! through `/admin/templates` or once from `HAPPYVIEW_DEFAULT_TEMPLATES`.

mod common;

use axum::body::Body;
use axum::http::Request;
use flate2::Compression;
use flate2::write::GzEncoder;
use serde_json::{Value, json};
use tower::ServiceExt;
use wiremock::matchers::{method, path, query_param};
use wiremock::{Mock, MockServer, ResponseTemplate};

use common::app::TestApp;
use happyview::admin::default_templates::{APPLIED_KEY, apply};
use happyview::plugin::official_registry::RegistryConfig;

const PUBLISHER: &str = "did:plc:templatepublisher";
const SAVED_PATH: &str = "src/lexicons/com/example/bookmarks/saved.json";

fn cid(bytes: &[u8]) -> String {
    happyview::cid_verify::raw_cid(bytes).unwrap().to_string()
}

fn xrpc(name: &str) -> String {
    format!("/xrpc/at.happyproto.registry.{name}")
}

fn saved() -> String {
    json!({
        "lexicon": 1,
        "id": "com.example.bookmarks.saved",
        "defs": {"main": {"type": "record", "key": "tid", "record": {"type": "object", "properties": {}}}},
    })
    .to_string()
}

fn package(id: &str, version: &str, extra: &str) -> Vec<u8> {
    let manifest = format!(
        "[template]\nid = \"{id}\"\nname = \"{id}\"\nversion = \"{version}\"\nlicense = \"MIT\"\nhappyview = \">=3.0.0-beta.1\"\n{extra}"
    );
    let saved = saved();
    let mut builder = tar::Builder::new(GzEncoder::new(Vec::new(), Compression::fast()));
    for (path, contents) in [
        ("template.toml", manifest.as_bytes()),
        (SAVED_PATH, saved.as_bytes()),
    ] {
        let mut header = tar::Header::new_gnu();
        header.set_size(contents.len() as u64);
        header.set_mode(0o644);
        header.set_cksum();
        builder.append_data(&mut header, path, contents).unwrap();
    }
    builder.into_inner().unwrap().finish().unwrap()
}

fn version_view(name: &str, version: &str, package_cid: &str) -> Value {
    json!({
        "uri": format!("at://{PUBLISHER}/software.release.version/{name}:{version}"),
        "cid": format!("bafyversion{version}"),
        "did": PUBLISHER,
        "name": name,
        "version": version,
        "manifest": {
            "uri": format!("at://{PUBLISHER}/software.release.manifest/{name}:{version}"),
            "cid": format!("bafymanifest{version}"),
        },
        "artifact": {
            "$type": "at.happyproto.template.v1",
            "package": { "$type": "blob", "ref": { "$link": package_cid }, "mimeType": "application/gzip", "size": 1 },
            "templateId": name,
            "happyview": ">=3.0.0-beta.1",
            "license": "MIT",
            "sections": {},
        },
        "availability": "available",
        "suspect": false,
        "lifecycle": { "state": "active", "installable": true, "events": [] },
        "indexedAt": "2026-12-01T00:00:00Z",
    })
}

fn module_bytes() -> Vec<u8> {
    wat::parse_str(
        "(module (memory (export \"memory\") 1) \
         (func (export \"alloc\") (param i32) (result i32) i32.const 8) \
         (func (export \"dealloc\") (param i32 i32)))",
    )
    .unwrap()
}

fn manifest_bytes(name: &str) -> Vec<u8> {
    serde_json::to_vec(&json!({
        "id": name, "name": name, "version": "1.0.0", "api_version": "2",
        "plugin_type": "library", "capabilities": ["wasi:clock"], "wasm_file": "plugin.wasm",
    }))
    .unwrap()
}

fn plugin_view(name: &str) -> Value {
    json!({
        "uri": format!("at://{PUBLISHER}/software.release.version/{name}:1.0.0"),
        "cid": "bafyversionplugin",
        "did": PUBLISHER,
        "name": name,
        "version": "1.0.0",
        "manifest": {
            "uri": format!("at://{PUBLISHER}/software.release.manifest/{name}:1.0.0"),
            "cid": "bafymanifestplugin",
        },
        "artifact": {
            "$type": "at.happyproto.plugin.v1",
            "package": { "$type": "blob", "ref": { "$link": cid(&module_bytes()) } },
            "manifest": { "$type": "blob", "ref": { "$link": cid(&manifest_bytes(name)) } },
            "pluginType": "library",
        },
        "availability": "available",
        "suspect": false,
        "lifecycle": { "state": "active", "installable": true, "events": [] },
        "indexedAt": "2026-12-01T00:00:00Z",
    })
}

struct Registry {
    server: MockServer,
}

impl Registry {
    async fn start() -> Self {
        Self {
            server: MockServer::start().await,
        }
    }

    fn config(&self) -> RegistryConfig {
        RegistryConfig {
            registry: Some(happyview::plugin::registry_source::RegistrySource {
                base_url: self.server.uri(),
                limit: 100,
            }),
            disabled: false,
        }
    }

    /// Publish `view` as `name`'s `version`, and on its `latest` channel.
    async fn publish(&self, name: &str, version: &str, view: Value) {
        Mock::given(method("GET"))
            .and(path(xrpc("getVersion")))
            .and(query_param("did", PUBLISHER))
            .and(query_param("name", name))
            .and(query_param("version", version))
            .respond_with(ResponseTemplate::new(200).set_body_json(view.clone()))
            .mount(&self.server)
            .await;
        Mock::given(method("GET"))
            .and(path(xrpc("resolveChannel")))
            .and(query_param("did", PUBLISHER))
            .and(query_param("name", name))
            .and(query_param("channel", "latest"))
            .respond_with(ResponseTemplate::new(200).set_body_json(view))
            .mount(&self.server)
            .await;
    }

    /// Serve `bytes` as the artifact `cid` names, whatever they hash to.
    async fn serve(&self, cid: &str, bytes: Vec<u8>) {
        Mock::given(method("GET"))
            .and(path(xrpc("getArtifact")))
            .and(query_param("cid", cid))
            .respond_with(ResponseTemplate::new(200).set_body_raw(bytes, "application/gzip"))
            .mount(&self.server)
            .await;
    }

    /// Publish a template `name` at `version`, its package served by CID.
    async fn template(&self, name: &str, version: &str, extra: &str) -> Vec<u8> {
        let bytes = package(name, version, extra);
        self.serve(&cid(&bytes), bytes.clone()).await;
        self.publish(name, version, version_view(name, version, &cid(&bytes)))
            .await;
        bytes
    }

    /// Publish a library plugin `name` 1.0.0, declaring `wasi:clock`.
    async fn plugin(&self, name: &str) {
        self.serve(&cid(&module_bytes()), module_bytes()).await;
        self.serve(&cid(&manifest_bytes(name)), manifest_bytes(name))
            .await;
        self.publish(name, "1.0.0", plugin_view(name)).await;
    }

    async fn fetches(&self) -> usize {
        self.server
            .received_requests()
            .await
            .unwrap_or_default()
            .iter()
            .filter(|r| r.url.path() == xrpc("getArtifact"))
            .count()
    }
}

fn reference(name: &str, version: Option<&str>) -> Value {
    match version {
        Some(version) => json!({ "did": PUBLISHER, "name": name, "version": version }),
        None => json!({ "did": PUBLISHER, "name": name }),
    }
}

fn message(body: &Value) -> &str {
    body["message"]
        .as_str()
        .or(body["error"].as_str())
        .unwrap_or_default()
}

async fn preview(app: &TestApp, registry: Value) -> (u16, Value) {
    app.post_json_status("/admin/templates/preview", json!({ "registry": registry }))
        .await
}

async fn installed(app: &TestApp) -> Value {
    app.get_json("/admin/templates").await
}

/// Remove the template `id`, keeping its files.
async fn remove(app: &TestApp, id: &str) -> u16 {
    let (name, value) = app.admin_cookie();
    let request = Request::builder()
        .method("DELETE")
        .uri(format!("/admin/templates/{id}"))
        .header(name, value)
        .header("content-type", "application/json")
        .body(Body::from(json!({ "keep_files": true }).to_string()))
        .unwrap();
    app.router
        .clone()
        .oneshot(request)
        .await
        .unwrap()
        .status()
        .as_u16()
}

async fn applied(app: &TestApp) -> Option<Vec<String>> {
    happyview::admin::settings::get_setting(&app.state.db, APPLIED_KEY, app.state.db_backend)
        .await
        .map(|v| serde_json::from_str(&v).expect("a JSON list"))
}

#[tokio::test]
async fn a_template_installs_from_its_registry_reference() {
    let registry = Registry::start().await;
    let app = TestApp::new_with_persisted_plugins(registry.config()).await;
    let bytes = registry.template("bookmarks", "1.0.0", "").await;

    let (status, first) = preview(&app, reference("bookmarks", None)).await;
    assert_eq!(status, 200, "{first}");
    assert_eq!(first["id"], "bookmarks", "{first}");
    assert_eq!(first["version"], "1.0.0", "{first}");
    assert_eq!(first["registry"]["did"], PUBLISHER, "{first}");
    assert_eq!(first["registry"]["channel"], "latest", "{first}");
    assert_eq!(first["registry"]["cid"], cid(&bytes), "{first}");
    assert!(first.get("url").is_none(), "{first}");

    let (status, body) = app
        .post_json_status(
            "/admin/templates",
            json!({ "registry": reference("bookmarks", None), "preview_digest": first["preview_digest"] }),
        )
        .await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(body["step"], "install", "{body}");

    let list = installed(&app).await;
    assert_eq!(list[0]["id"], "bookmarks", "{list}");
    assert_eq!(list[0]["did"], PUBLISHER, "{list}");
    assert_eq!(list[0]["name"], "bookmarks", "{list}");
    assert_eq!(list[0]["channel"], "latest", "{list}");
    assert_eq!(list[0]["cid"], cid(&bytes), "{list}");
    assert!(list[0].get("url").is_none(), "{list}");
    let files = happyview::project::deploy::template::current_files(&app.state)
        .await
        .unwrap();
    assert!(files.contains_key(SAVED_PATH));
}

#[tokio::test]
async fn a_version_named_outright_installs_with_no_channel() {
    let registry = Registry::start().await;
    let app = TestApp::new_with_persisted_plugins(registry.config()).await;
    registry.template("bookmarks", "1.0.0", "").await;

    let (status, first) = preview(&app, reference("bookmarks", Some("1.0.0"))).await;
    assert_eq!(status, 200, "{first}");
    assert!(first["registry"].get("channel").is_none(), "{first}");
}

#[tokio::test]
async fn a_package_that_does_not_match_its_cid_is_refused() {
    let registry = Registry::start().await;
    let app = TestApp::new_with_persisted_plugins(registry.config()).await;
    let named = cid(&package("bookmarks", "1.0.0", ""));
    let other = package("bookmarks", "1.0.0", "# another package\n");
    registry.serve(&named, other.clone()).await;
    registry
        .publish(
            "bookmarks",
            "1.0.0",
            version_view("bookmarks", "1.0.0", &named),
        )
        .await;

    let (status, body) = preview(&app, reference("bookmarks", None)).await;
    assert_eq!(status, 502, "{body}");
    assert!(message(&body).contains(&named), "{body}");
    assert!(message(&body).contains(&cid(&other)), "{body}");
    assert_eq!(installed(&app).await, json!([]));
}

#[tokio::test]
async fn a_version_that_is_not_a_template_or_may_not_be_installed_is_refused() {
    let registry = Registry::start().await;
    let app = TestApp::new_with_persisted_plugins(registry.config()).await;

    // A plugin's version under the asked name is no template.
    let bytes = package("extra", "1.0.0", "");
    let mut plugin = version_view("extra", "1.0.0", &cid(&bytes));
    plugin["artifact"]["$type"] = json!("at.happyproto.plugin.v1");
    registry.publish("extra", "1.0.0", plugin).await;
    let (status, body) = preview(&app, reference("extra", None)).await;
    assert_eq!(status, 404, "{body}");

    // A suspect version is not offered.
    let bytes = package("shady", "1.0.0", "");
    registry.serve(&cid(&bytes), bytes.clone()).await;
    let mut suspect = version_view("shady", "1.0.0", &cid(&bytes));
    suspect["suspect"] = json!(true);
    registry.publish("shady", "1.0.0", suspect).await;
    let (status, body) = preview(&app, reference("shady", None)).await;
    assert_eq!(status, 400, "{body}");
    assert!(message(&body).contains("suspect"), "{body}");

    // A package for another template, or another version, is refused.
    let bytes = package("other", "1.0.0", "");
    registry.serve(&cid(&bytes), bytes.clone()).await;
    registry
        .publish(
            "misnamed",
            "1.0.0",
            version_view("misnamed", "1.0.0", &cid(&bytes)),
        )
        .await;
    let (status, body) = preview(&app, reference("misnamed", None)).await;
    assert_eq!(status, 400, "{body}");
    assert!(message(&body).contains("'other'"), "{body}");

    let bytes = package("stale", "0.9.0", "");
    registry.serve(&cid(&bytes), bytes.clone()).await;
    registry
        .publish(
            "stale",
            "1.0.0",
            version_view("stale", "1.0.0", &cid(&bytes)),
        )
        .await;
    let (status, body) = preview(&app, reference("stale", None)).await;
    assert_eq!(status, 400, "{body}");
    assert!(message(&body).contains("0.9.0"), "{body}");
    assert_eq!(installed(&app).await, json!([]));
}

#[tokio::test]
async fn a_template_is_named_by_a_url_or_a_registry_project() {
    let registry = Registry::start().await;
    let app = TestApp::new_with_persisted_plugins(registry.config()).await;

    for body in [
        json!({}),
        json!({ "url": "https://example.com/t.tar.gz", "registry": reference("bookmarks", None) }),
        json!({ "registry": reference("bookmarks", None), "sha256": "00" }),
        json!({ "registry": { "did": PUBLISHER, "name": "bookmarks", "version": "1.0.0", "channel": "latest" } }),
    ] {
        let (status, reply) = app
            .post_json_status("/admin/templates/preview", body.clone())
            .await;
        assert_eq!(status, 400, "{body}: {reply}");
    }
}

#[tokio::test]
async fn a_default_template_is_installed_once_and_stays_removed() {
    let registry = Registry::start().await;
    let mut app = TestApp::new_with_persisted_plugins(registry.config()).await;
    registry
        .template(
            "bookmarks",
            "1.0.0",
            "[variables.BOOKMARKS_SCOPE]\ndescription = \"Who to index.\"\nrequired = true\n",
        )
        .await;
    let source = format!("{PUBLISHER}/bookmarks@latest");
    app.state.config.default_templates = vec![source.clone()];

    apply(&app.state).await;
    let list = installed(&app).await;
    assert_eq!(list[0]["id"], "bookmarks", "{list}");
    assert_eq!(list[0]["channel"], "latest", "{list}");
    assert_eq!(applied(&app).await, Some(vec![source.clone()]));

    let fetched = registry.fetches().await;
    apply(&app.state).await;
    assert_eq!(
        registry.fetches().await,
        fetched,
        "nothing is fetched again"
    );

    assert_eq!(remove(&app, "bookmarks").await, 200);
    apply(&app.state).await;
    assert_eq!(installed(&app).await, json!([]));
    assert_eq!(applied(&app).await, Some(vec![source]));
}

#[tokio::test]
async fn a_default_template_installs_only_the_plugins_the_default_plugins_name() {
    let registry = Registry::start().await;
    let mut app = TestApp::new_with_persisted_plugins(registry.config()).await;
    registry.plugin("extra").await;
    registry
        .template(
            "bookmarks",
            "1.0.0",
            &format!(
                "\n[requires.libraries]\nextra = {{ did = \"{PUBLISHER}\", version = \">=1.0.0\" }}\n"
            ),
        )
        .await;
    let source = format!("{PUBLISHER}/bookmarks@1.0.0");
    app.state.config.default_templates = vec![source.clone()];

    // Not named in HAPPYVIEW_DEFAULT_PLUGINS, the plugin has no consent.
    apply(&app.state).await;
    assert!(app.state.plugin_registry.get("extra").await.is_none());
    assert_eq!(installed(&app).await, json!([]));
    assert_eq!(applied(&app).await, None, "nothing is recorded");

    app.state.config.default_plugins = vec![format!("{PUBLISHER}/extra@1.0.0")];
    apply(&app.state).await;

    assert!(app.state.plugin_registry.get("extra").await.is_some());
    assert_eq!(applied(&app).await, Some(vec![source]));
    assert_eq!(installed(&app).await[0]["id"], "bookmarks");
    let files = happyview::project::deploy::template::current_files(&app.state)
        .await
        .unwrap();
    let toml = String::from_utf8(files["happyview.toml"].clone()).unwrap();
    assert!(toml.contains("[libraries]"), "{toml}");
}

#[tokio::test]
async fn a_default_template_that_fails_is_retried_on_the_next_boot() {
    let registry = Registry::start().await;
    let mut app = TestApp::new_with_persisted_plugins(registry.config()).await;
    let source = format!("{PUBLISHER}/bookmarks@1.0.0");
    app.state.config.default_templates = vec![source.clone()];

    apply(&app.state).await;
    assert_eq!(applied(&app).await, None, "nothing is recorded");

    registry.template("bookmarks", "1.0.0", "").await;
    apply(&app.state).await;
    assert_eq!(installed(&app).await[0]["id"], "bookmarks");
    assert_eq!(applied(&app).await, Some(vec![source]));
}

#[tokio::test]
async fn a_default_template_already_installed_is_only_marked_applied() {
    let registry = Registry::start().await;
    let mut app = TestApp::new_with_persisted_plugins(registry.config()).await;
    registry.template("bookmarks", "1.0.0", "").await;
    let (_, first) = preview(&app, reference("bookmarks", Some("1.0.0"))).await;
    let (status, body) = app
        .post_json_status(
            "/admin/templates",
            json!({ "registry": reference("bookmarks", Some("1.0.0")), "preview_digest": first["preview_digest"] }),
        )
        .await;
    assert_eq!(status, 200, "{body}");

    registry.template("bookmarks", "2.0.0", "").await;
    let source = format!("{PUBLISHER}/bookmarks@2.0.0");
    app.state.config.default_templates = vec![source.clone()];
    apply(&app.state).await;

    assert_eq!(installed(&app).await[0]["version"], "1.0.0");
    assert_eq!(applied(&app).await, Some(vec![source]));
}

#[tokio::test]
async fn a_registry_answer_for_another_project_is_refused() {
    let registry = Registry::start().await;
    let app = TestApp::new_with_persisted_plugins(registry.config()).await;
    let bytes = package("other", "1.0.0", "");
    registry.serve(&cid(&bytes), bytes.clone()).await;
    registry
        .publish(
            "bookmarks",
            "1.0.0",
            version_view("other", "1.0.0", &cid(&bytes)),
        )
        .await;

    let (status, body) = preview(&app, reference("bookmarks", None)).await;
    assert_eq!(status, 502, "{body}");
    assert!(message(&body).contains("when asked for"), "{body}");
}

#[tokio::test]
async fn an_install_needs_the_digest_of_its_preview() {
    let registry = Registry::start().await;
    let app = TestApp::new_with_persisted_plugins(registry.config()).await;
    registry.template("bookmarks", "1.0.0", "").await;

    let (name, value) = app.admin_cookie();
    let response = app
        .router
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/admin/templates")
                .header(name, value)
                .header("content-type", "application/json")
                .body(Body::from(
                    json!({ "registry": reference("bookmarks", None) }).to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status().as_u16(), 422);
    let (status, body) = app
        .post_json_status(
            "/admin/templates",
            json!({ "registry": reference("bookmarks", None), "preview_digest": "stale" }),
        )
        .await;
    assert_eq!(status, 409, "{body}");
    assert_eq!(installed(&app).await, json!([]));
}

#[tokio::test]
async fn a_default_template_that_conflicts_with_the_project_is_not_installed() {
    let registry = Registry::start().await;
    let mut app = TestApp::new_with_persisted_plugins(registry.config()).await;
    registry.template("bookmarks", "1.0.0", "").await;
    // A dashboard lexicon with the template's NSID needs a choice.
    let (status, body) = app
        .post_json_status(
            "/admin/lexicons",
            json!({ "lexicon_json": {
                "lexicon": 1,
                "id": "com.example.bookmarks.saved",
                "defs": {"main": {"type": "record", "key": "tid", "description": "mine", "record": {"type": "object", "properties": {}}}},
            }}),
        )
        .await;
    assert_eq!(status, 201, "{body}");
    app.state.config.default_templates = vec![format!("{PUBLISHER}/bookmarks@1.0.0")];

    apply(&app.state).await;

    assert_eq!(installed(&app).await, json!([]));
    assert_eq!(applied(&app).await, None, "nothing is recorded");
}

#[tokio::test]
async fn an_installed_default_template_gets_its_unset_defaults_before_it_is_recorded() {
    let registry = Registry::start().await;
    let mut app = TestApp::new_with_persisted_plugins(registry.config()).await;
    registry
        .template(
            "bookmarks",
            "1.0.0",
            "[variables.BOOKMARKS_SCOPE]\ndescription = \"Who to index.\"\ndefault = \"all\"\n",
        )
        .await;
    let (_, first) = preview(&app, reference("bookmarks", Some("1.0.0"))).await;
    let (status, body) = app
        .post_json_status(
            "/admin/templates",
            json!({ "registry": reference("bookmarks", Some("1.0.0")), "preview_digest": first["preview_digest"] }),
        )
        .await;
    assert_eq!(status, 200, "{body}");
    // As if an install were cut short before it stored the default.
    let sql = happyview::db::adapt_sql(
        "DELETE FROM happyview_script_variables WHERE key = ?",
        app.state.db_backend,
    );
    happyview::db::query(&sql)
        .bind("BOOKMARKS_SCOPE")
        .execute(&app.state.db)
        .await
        .unwrap();
    let source = format!("{PUBLISHER}/bookmarks@1.0.0");
    app.state.config.default_templates = vec![source.clone()];

    apply(&app.state).await;

    let sql = happyview::db::adapt_sql(
        "SELECT key FROM happyview_script_variables WHERE key = ?",
        app.state.db_backend,
    );
    let row: Option<(String,)> = happyview::db::query_as(&sql)
        .bind("BOOKMARKS_SCOPE")
        .fetch_optional(&app.state.db)
        .await
        .unwrap();
    assert!(row.is_some(), "the default is stored");
    assert_eq!(applied(&app).await, Some(vec![source]));
}
