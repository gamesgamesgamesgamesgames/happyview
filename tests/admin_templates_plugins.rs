//! `/admin/templates` for a template that needs plugins: each one it needs
//! is installed from the registry with the caller's consent, before the
//! template's own files, and the ways that can stop part way.

mod common;

use axum::body::Body;
use axum::http::Request;
use flate2::Compression;
use flate2::write::GzEncoder;
use http_body_util::BodyExt;
use serde_json::{Value, json};
use tower::ServiceExt;
use wiremock::matchers::{method, path, query_param};
use wiremock::{Mock, MockServer, ResponseTemplate};

use common::app::TestApp;
use happyview::plugin::official_registry::RegistryConfig;

const PUBLISHER: &str = "did:plc:templatepluginpublisher";
const LIMITED: (&str, &str) = ("user-template-plugins", "did:plc:templateplugins");
const SAVED_PATH: &str = "src/lexicons/com/example/bookmarks/saved.json";
const JOB_PATH: &str = "src/jobs/bookmarks.sweep.lua";

fn module_bytes(name: &str, version: &str) -> Vec<u8> {
    let tag: u32 = format!("{name}@{version}")
        .bytes()
        .fold(7u32, |h, b| h.wrapping_mul(31).wrapping_add(u32::from(b)));
    wat::parse_str(format!(
        "(module (memory (export \"memory\") 1) \
         (global i32 (i32.const {})) \
         (func (export \"alloc\") (param i32) (result i32) i32.const 8) \
         (func (export \"dealloc\") (param i32 i32)))",
        tag as i32
    ))
    .unwrap()
}

/// A project named `claimer` ships the lexicon `saved()`.
fn manifest_bytes(name: &str, version: &str) -> Vec<u8> {
    let mut manifest = json!({
        "id": name, "name": name, "version": version, "api_version": "2",
        "plugin_type": "library", "capabilities": [], "wasm_file": "plugin.wasm",
    });
    if name == "claimer" {
        manifest["lexicons"] = json!([serde_json::from_str::<Value>(&saved()).unwrap()]);
    }
    serde_json::to_vec(&manifest).unwrap()
}

fn cid(bytes: &[u8]) -> String {
    happyview::cid_verify::raw_cid(bytes).unwrap().to_string()
}

fn version_uri(name: &str, version: &str) -> String {
    format!("at://{PUBLISHER}/software.release.version/{name}:{version}")
}

fn xrpc(name: &str) -> String {
    format!("/xrpc/at.happyproto.registry.{name}")
}

fn version_view(name: &str, version: &str) -> Value {
    json!({
        "uri": version_uri(name, version),
        "cid": format!("bafyversion{version}"),
        "did": PUBLISHER,
        "name": name,
        "version": version,
        "manifest": {
            "uri": format!("at://{PUBLISHER}/software.release.manifest/{name}:{version}"),
            "cid": format!("bafymanifestrecord{version}"),
        },
        "artifact": {
            "$type": "at.happyproto.plugin.v1",
            "package": { "$type": "blob", "ref": { "$link": cid(&module_bytes(name, version)) } },
            "manifest": { "$type": "blob", "ref": { "$link": cid(&manifest_bytes(name, version)) } },
            "pluginType": "library",
        },
        "changelog": { "uri": "at://x/site.standard.document/1", "title": version, "markdown": format!("- {version}") },
        "availability": "available",
        "suspect": false,
        "lifecycle": { "state": "active", "installable": true, "reason": null, "events": [] },
        "indexedAt": "2026-10-01T00:00:00Z",
    })
}

fn project_view(name: &str, latest: &str) -> Value {
    json!({
        "uri": format!("at://{PUBLISHER}/software.release.project/{name}"),
        "cid": "bafyproject",
        "did": PUBLISHER,
        "name": name,
        "sidecar": { "uri": "at://x/at.happyproto.registry.project/1" },
        "publication": { "uri": "at://x/site.standard.publication/1", "cid": "bafypub", "name": name, "url": "https://example.com" },
        "pluginType": "library",
        "keywords": [],
        "authors": [],
        "security": [],
        "channels": { "latest": {
            "version": latest,
            "uri": version_uri(name, latest),
            "cid": format!("bafyversion{latest}"),
            "state": "active",
            "availability": "available",
        }},
        "lifecycle": { "state": "active" },
        "indexedAt": "2026-10-01T00:00:00Z",
    })
}

/// A registry whose projects each publish `versions`, newest last, with
/// `latest` on the newest. Template packages are served beside it.
struct Registry {
    server: MockServer,
}

impl Registry {
    async fn start(projects: &[(&str, &[&str])]) -> Self {
        let server = MockServer::start().await;
        for (name, versions) in projects {
            let latest = versions.last().unwrap();
            for version in *versions {
                let module = module_bytes(name, version);
                let manifest = manifest_bytes(name, version);
                for bytes in [module, manifest] {
                    Mock::given(method("GET"))
                        .and(path(xrpc("getArtifact")))
                        .and(query_param("cid", cid(&bytes)))
                        .respond_with(ResponseTemplate::new(200).set_body_bytes(bytes))
                        .mount(&server)
                        .await;
                }
                Mock::given(method("GET"))
                    .and(path(xrpc("getVersion")))
                    .and(query_param("did", PUBLISHER))
                    .and(query_param("name", *name))
                    .and(query_param("version", *version))
                    .respond_with(
                        ResponseTemplate::new(200).set_body_json(version_view(name, version)),
                    )
                    .mount(&server)
                    .await;
            }
            Mock::given(method("GET"))
                .and(path(xrpc("resolveChannel")))
                .and(query_param("did", PUBLISHER))
                .and(query_param("name", *name))
                .respond_with(ResponseTemplate::new(200).set_body_json(version_view(name, latest)))
                .mount(&server)
                .await;
            Mock::given(method("GET"))
                .and(path(xrpc("listVersions")))
                .and(query_param("did", PUBLISHER))
                .and(query_param("name", *name))
                .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                    "versions": versions.iter().rev().map(|v| version_view(name, v)).collect::<Vec<_>>(),
                })))
                .mount(&server)
                .await;
            Mock::given(method("GET"))
                .and(path(xrpc("getProject")))
                .and(query_param("actor", PUBLISHER))
                .and(query_param("name", *name))
                .respond_with(ResponseTemplate::new(200).set_body_json(project_view(name, latest)))
                .mount(&server)
                .await;
        }
        Self { server }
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

    async fn serve(&self, name: &str, bytes: Vec<u8>) -> String {
        Mock::given(method("GET"))
            .and(path(format!("/packages/{name}")))
            .respond_with(ResponseTemplate::new(200).set_body_bytes(bytes))
            .mount(&self.server)
            .await;
        format!("{}/packages/{name}", self.server.uri())
    }
}

fn package(id: &str, requires: &str, files: &[(&str, &str)]) -> Vec<u8> {
    let manifest = format!(
        "[template]\nid = \"{id}\"\nname = \"{id}\"\nversion = \"1.0.0\"\nlicense = \"MIT\"\nhappyview = \">=3.0.0-beta.1\"\n\n[requires.libraries]\n{requires}"
    );
    let mut builder = tar::Builder::new(GzEncoder::new(Vec::new(), Compression::fast()));
    let mut all: Vec<(&str, &[u8])> = vec![("template.toml", manifest.as_bytes())];
    all.extend(files.iter().map(|(p, c)| (*p, c.as_bytes())));
    for (path, contents) in all {
        let mut header = tar::Header::new_gnu();
        header.set_size(contents.len() as u64);
        header.set_mode(0o644);
        header.set_cksum();
        builder.append_data(&mut header, path, contents).unwrap();
    }
    builder.into_inner().unwrap().finish().unwrap()
}

fn requires(name: &str, version: &str) -> String {
    format!("{name} = {{ did = \"{PUBLISHER}\", version = \"{version}\" }}\n")
}

fn saved() -> String {
    json!({
        "lexicon": 1,
        "id": "com.example.bookmarks.saved",
        "defs": {"main": {"type": "record", "key": "tid", "record": {"type": "object", "properties": {}}}},
    })
    .to_string()
}

async fn send_as(app: &TestApp, did: &str, uri: &str, body: Value) -> (u16, Value) {
    let (name, value) = common::auth::admin_cookie_header(did, &app.state.cookie_key);
    let response = app
        .router
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri(uri)
                .header(name, value)
                .header("content-type", "application/json")
                .body(Body::from(body.to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    let status = response.status().as_u16();
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    (
        status,
        serde_json::from_slice(&bytes).unwrap_or(Value::Null),
    )
}

async fn exec(app: &TestApp, sql: &str, binds: &[&str]) {
    let sql = happyview::db::adapt_sql(sql, app.state.db_backend);
    let mut query = happyview::db::query(&sql);
    for bind in binds {
        query = query.bind(*bind);
    }
    query.execute(&app.state.db).await.unwrap();
}

async fn limited(app: &TestApp, permissions: &[&str]) {
    let at = "2026-01-01T00:00:00+00:00";
    exec(
        app,
        "INSERT INTO happyview_users (id, did, is_super, created_at) VALUES (?, ?, 0, ?)",
        &[LIMITED.0, LIMITED.1, at],
    )
    .await;
    for permission in permissions {
        exec(
            app,
            "INSERT INTO happyview_user_permissions (user_id, permission, granted_at) VALUES (?, ?, ?)",
            &[LIMITED.0, permission, at],
        )
        .await;
    }
}

async fn preview(app: &TestApp, url: &str) -> Value {
    let (status, body) = app
        .post_json_status("/admin/templates/preview", json!({ "url": url }))
        .await;
    assert_eq!(status, 200, "{body}");
    body
}

/// Consent to every plugin the preview would install, as it asks.
fn consent(preview: &Value) -> Value {
    let mut out = serde_json::Map::new();
    for plugin in preview["plugins"].as_array().unwrap() {
        if plugin["status"] == "install" {
            out.insert(
                plugin["name"].as_str().unwrap().to_string(),
                json!({ "preview_digest": plugin["preview"]["preview_digest"] }),
            );
        }
    }
    Value::Object(out)
}

fn message(body: &Value) -> &str {
    body["message"]
        .as_str()
        .or(body["error"].as_str())
        .unwrap_or_default()
}

async fn installed_templates(app: &TestApp) -> Vec<String> {
    app.get_json("/admin/templates")
        .await
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["id"].as_str().unwrap().to_string())
        .collect()
}

async fn has_plugin(app: &TestApp, id: &str) -> bool {
    app.state.plugin_registry.get(id).await.is_some()
}

#[tokio::test]
async fn a_template_installs_the_plugins_it_needs_with_consent() {
    let registry = Registry::start(&[("extra", &["1.0.0"])]).await;
    let app = TestApp::new_with_persisted_plugins(registry.config()).await;
    let saved = saved();
    let url = registry
        .serve(
            "bookmarks.tar.gz",
            package(
                "bookmarks",
                &requires("extra", ">=1.0.0"),
                &[(SAVED_PATH, saved.as_str())],
            ),
        )
        .await;

    let first = preview(&app, &url).await;
    assert_eq!(first["plugins"][0]["status"], "install", "{first}");
    assert_eq!(first["plugins"][0]["plugin_id"], "extra", "{first}");
    assert_eq!(first["build"]["deferred"], true, "{first}");

    limited(&app, &["project:deploy", "lexicons:create"]).await;
    let (status, body) = send_as(
        &app,
        LIMITED.1,
        "/admin/templates",
        json!({"url": url, "preview_digest": first["preview_digest"], "plugins": consent(&first)}),
    )
    .await;
    assert_eq!(status, 403, "{body}");
    assert!(message(&body).contains("plugins:create"), "{body}");

    let (status, body) = app
        .post_json_status(
            "/admin/templates",
            json!({"url": url, "preview_digest": first["preview_digest"]}),
        )
        .await;
    assert_eq!(status, 400, "{body}");
    assert!(message(&body).contains("plugins.extra"), "{body}");
    assert!(!has_plugin(&app, "extra").await);

    let (status, body) = app
        .post_json_status(
            "/admin/templates",
            json!({"url": url, "preview_digest": first["preview_digest"], "plugins": consent(&first)}),
        )
        .await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(body["installed_plugins"], json!(["extra"]), "{body}");
    assert!(has_plugin(&app, "extra").await);
    assert_eq!(installed_templates(&app).await, ["bookmarks"]);
    let files = happyview::project::deploy::template::current_files(&app.state)
        .await
        .unwrap();
    let toml = String::from_utf8(files["happyview.toml"].clone()).unwrap();
    assert!(toml.contains("[libraries]"), "{toml}");
    assert!(toml.contains(PUBLISHER), "{toml}");

    // A second template needing the same plugin finds it installed.
    let tags = registry
        .serve(
            "tags.tar.gz",
            package("tags", &requires("extra", ">=1.0.0"), &[]),
        )
        .await;
    let second = preview(&app, &tags).await;
    assert_eq!(second["plugins"][0]["status"], "satisfied", "{second}");
    assert_eq!(
        second["plugins"][0]["installed_version"], "1.0.0",
        "{second}"
    );
    let (status, body) = app
        .post_json_status(
            "/admin/templates",
            json!({"url": tags, "preview_digest": second["preview_digest"]}),
        )
        .await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(body["installed_plugins"], json!([]), "{body}");

    // One needing a newer release than the installed one is refused.
    let later = registry
        .serve(
            "later.tar.gz",
            package("later", &requires("extra", ">=2.0.0"), &[]),
        )
        .await;
    let third = preview(&app, &later).await;
    assert_eq!(third["plugins"][0]["status"], "update", "{third}");
    let (status, body) = app
        .post_json_status(
            "/admin/templates",
            json!({"url": later, "preview_digest": third["preview_digest"]}),
        )
        .await;
    assert_eq!(status, 409, "{body}");
    assert!(message(&body).contains("update it"), "{body}");
    assert_eq!(installed_templates(&app).await, ["bookmarks", "tags"]);
}

#[tokio::test]
async fn a_plugin_that_fails_to_install_stops_the_template() {
    let registry = Registry::start(&[("extra", &["1.0.0"]), ("faulty", &["1.0.0"])]).await;
    let app = TestApp::new_with_persisted_plugins(registry.config()).await;
    let url = registry
        .serve(
            "two.tar.gz",
            package(
                "two",
                &format!(
                    "{}{}",
                    requires("extra", ">=1.0.0"),
                    requires("faulty", ">=1.0.0")
                ),
                &[],
            ),
        )
        .await;
    let preview = preview(&app, &url).await;
    let mut plugins = consent(&preview);
    plugins["faulty"]["preview_digest"] = json!("0".repeat(64));
    let (status, body) = app
        .post_json_status(
            "/admin/templates",
            json!({"url": url, "preview_digest": preview["preview_digest"], "plugins": plugins}),
        )
        .await;
    assert_eq!(status, 409, "{body}");
    assert!(message(&body).contains("'faulty'"), "{body}");
    assert!(message(&body).contains("stay: extra"), "{body}");
    assert!(has_plugin(&app, "extra").await);
    assert!(!has_plugin(&app, "faulty").await);
    assert!(installed_templates(&app).await.is_empty());
}

#[tokio::test]
async fn a_template_that_fails_to_build_after_its_plugins_install_changes_nothing_else() {
    let registry = Registry::start(&[("extra", &["1.0.0"])]).await;
    let app = TestApp::new_with_persisted_plugins(registry.config()).await;
    let url = registry
        .serve(
            "jobs.tar.gz",
            package(
                "jobs",
                &requires("extra", ">=1.0.0"),
                &[(JOB_PATH, "return 1")],
            ),
        )
        .await;
    let preview = preview(&app, &url).await;
    assert_eq!(preview["build"]["deferred"], true, "{preview}");
    let (status, body) = app
        .post_json_status(
            "/admin/templates",
            json!({"url": url, "preview_digest": preview["preview_digest"], "plugins": consent(&preview)}),
        )
        .await;
    assert_eq!(status, 422, "{body}");
    assert_eq!(body["error"], "InvalidProject", "{body}");
    assert!(message(&body).contains("stay: extra"), "{body}");
    assert!(
        has_plugin(&app, "extra").await,
        "the plugin stays installed"
    );
    assert!(installed_templates(&app).await.is_empty());
    let files = happyview::project::deploy::template::current_files(&app.state)
        .await
        .unwrap();
    assert!(!files.contains_key(JOB_PATH));
}

#[tokio::test]
async fn a_lexicon_a_plugin_the_install_brings_relies_on_is_not_replaced_incompatibly() {
    let registry = Registry::start(&[("claimer", &["1.0.0"])]).await;
    let app = TestApp::new_with_persisted_plugins(registry.config()).await;
    let query = json!({
        "lexicon": 1,
        "id": "com.example.bookmarks.saved",
        "defs": {"main": {"type": "query"}},
    })
    .to_string();
    let url = registry
        .serve(
            "query.tar.gz",
            package(
                "query",
                &requires("claimer", ">=1.0.0"),
                &[(SAVED_PATH, query.as_str())],
            ),
        )
        .await;
    let preview = preview(&app, &url).await;
    let mut plugins = consent(&preview);
    plugins["claimer"]["accepted_lexicons"] = json!(["com.example.bookmarks.saved"]);
    let (status, body) = app
        .post_json_status(
            "/admin/templates",
            json!({"url": url, "preview_digest": preview["preview_digest"], "plugins": plugins}),
        )
        .await;
    assert_eq!(status, 409, "{body}");
    assert_eq!(body["error"], "LexiconClaimed", "{body}");
    assert!(message(&body).contains("stay: claimer"), "{body}");
    assert!(installed_templates(&app).await.is_empty());
}
