//! `/admin/templates`: a template installed from a package URL into an
//! instance with no project, upgraded, and removed, each as a revision of
//! the project with origin `template`, and the refusals along the way.
//!
//! Runs on in-memory SQLite, and on Postgres too when `TEST_DATABASE_URL`
//! names one.

mod common;

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use axum::body::Body;
use axum::http::{Method, Request};
use flate2::Compression;
use flate2::write::GzEncoder;
use happyview::AppState;
use happyview::db::{DatabaseBackend, adapt_sql};
use happyview::plugin::registry_source::RegistrySource;
use http_body_util::BodyExt;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use tower::ServiceExt;

use happyview::project::deploy::drift::Files;

const ADMIN: (&str, &str) = ("user-template-admin", "did:plc:templateadmin");

const SAVED: &str = "com.example.bookmarks.saved";
const SAVED_PATH: &str = "src/lexicons/com/example/bookmarks/saved.json";
const TAG: &str = "com.example.bookmarks.tag";
const TAG_PATH: &str = "src/lexicons/com/example/bookmarks/tag.json";

type Served = Arc<Mutex<HashMap<String, Vec<u8>>>>;

struct App {
    state: AppState,
    router: axum::Router,
    served: Served,
    base: String,
}

struct Reply {
    status: u16,
    body: Value,
}

impl App {
    async fn send(&self, method: Method, uri: &str, body: Option<Value>) -> Reply {
        self.send_as(ADMIN.1, method, uri, body).await
    }

    async fn send_as(&self, did: &str, method: Method, uri: &str, body: Option<Value>) -> Reply {
        let (name, value) = common::auth::admin_cookie_header(did, &self.state.cookie_key);
        let request = Request::builder()
            .method(method)
            .uri(uri)
            .header("host", "127.0.0.1")
            .header(name, value);
        let request = match body {
            Some(body) => request
                .header("content-type", "application/json")
                .body(Body::from(body.to_string()))
                .unwrap(),
            None => request.body(Body::empty()).unwrap(),
        };
        let response = self.router.clone().oneshot(request).await.unwrap();
        let status = response.status().as_u16();
        let bytes = response.into_body().collect().await.unwrap().to_bytes();
        let body = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
        Reply { status, body }
    }

    fn serve(&self, name: &str, package: Vec<u8>) -> String {
        self.served
            .lock()
            .unwrap()
            .insert(name.to_string(), package);
        format!("{}/{name}", self.base)
    }

    async fn preview(&self, url: &str) -> Reply {
        self.send(
            Method::POST,
            "/admin/templates/preview",
            Some(json!({ "url": url })),
        )
        .await
    }

    async fn put_project(&self, files: &Files, force: bool) -> Reply {
        let (name, value) = common::auth::admin_cookie_header(ADMIN.1, &self.state.cookie_key);
        let uri = if force {
            "/admin/project?force=true"
        } else {
            "/admin/project"
        };
        let response = self
            .router
            .clone()
            .oneshot(
                Request::builder()
                    .method(Method::PUT)
                    .uri(uri)
                    .header("host", "127.0.0.1")
                    .header(name, value)
                    .header("content-type", "application/gzip")
                    .body(Body::from(happyview::project::deploy::bundle::pack(files)))
                    .unwrap(),
            )
            .await
            .unwrap();
        let status = response.status().as_u16();
        let bytes = response.into_body().collect().await.unwrap().to_bytes();
        let body = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
        Reply { status, body }
    }

    async fn install(&self, url: &str, extra: Value) -> Reply {
        let preview = self.preview(url).await;
        assert_eq!(preview.status, 200, "{}", preview.body);
        let mut body = json!({"url": url, "preview_digest": preview.body["preview_digest"]});
        for (k, v) in extra.as_object().unwrap() {
            body[k] = v.clone();
        }
        self.send(Method::POST, "/admin/templates", Some(body))
            .await
    }

    async fn files(&self) -> happyview::project::deploy::drift::Files {
        happyview::project::deploy::template::current_files(&self.state)
            .await
            .unwrap()
    }

    async fn exec(&self, sql: &str, binds: &[&str]) {
        let sql = adapt_sql(sql, self.state.db_backend);
        let mut query = happyview::db::query(&sql);
        for bind in binds {
            query = query.bind(*bind);
        }
        query.execute(&self.state.db).await.unwrap();
    }
}

fn lexicon(id: &str, description: &str) -> String {
    json!({
        "lexicon": 1,
        "id": id,
        "defs": {"main": {
            "type": "record",
            "key": "tid",
            "description": description,
            "record": {"type": "object", "properties": {}},
        }}
    })
    .to_string()
}

fn archive(files: &[(&str, &[u8])]) -> Vec<u8> {
    let mut builder = tar::Builder::new(GzEncoder::new(Vec::new(), Compression::fast()));
    for (path, contents) in files {
        let mut header = tar::Header::new_gnu();
        header.set_size(contents.len() as u64);
        header.set_mode(0o644);
        header.set_cksum();
        builder.append_data(&mut header, path, *contents).unwrap();
    }
    builder.into_inner().unwrap().finish().unwrap()
}

fn package(version: &str, extra_manifest: &str, files: &[(&str, &str)]) -> Vec<u8> {
    package_with(
        version,
        extra_manifest,
        "[lexicons.\"com.example.bookmarks.saved\"]\nbackfill = false\n",
        files,
    )
}

fn package_with(
    version: &str,
    extra_manifest: &str,
    fragment: &str,
    files: &[(&str, &str)],
) -> Vec<u8> {
    let manifest = format!(
        "[template]\nid = \"bookmarks\"\nname = \"Bookmarks\"\nversion = \"{version}\"\nlicense = \"MIT\"\nhappyview = \">=3.0.0-beta.1\"\n{extra_manifest}"
    );
    let mut all: Vec<(&str, &[u8])> = vec![
        ("template.toml", manifest.as_bytes()),
        ("happyview.toml", fragment.as_bytes()),
    ];
    all.extend(files.iter().map(|(p, c)| (*p, c.as_bytes())));
    archive(&all)
}

fn sha256(bytes: &[u8]) -> String {
    hex::encode(Sha256::digest(bytes))
}

async fn app(
    pool: sqlx::AnyPool,
    backend: DatabaseBackend,
    project_root: Option<std::path::PathBuf>,
) -> App {
    let served: Served = Arc::default();
    let router = {
        let served = served.clone();
        axum::Router::new().route(
            "/{name}",
            axum::routing::get(
                move |axum::extract::Path(name): axum::extract::Path<String>| {
                    let served = served.clone();
                    async move {
                        match served.lock().unwrap().get(&name) {
                            Some(bytes) => (axum::http::StatusCode::OK, bytes.clone()),
                            None => (axum::http::StatusCode::NOT_FOUND, Vec::new()),
                        }
                    }
                },
            ),
        )
    };
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, router).await });

    let mut config = happyview::test_support::test_config(backend);
    config.public_url = "http://127.0.0.1:0".into();
    config.plc_url = "http://127.0.0.1:1".into();
    config.relay_url = "http://127.0.0.1:1".into();
    config.session_secret = "test-session-secret-0123456789abcdef".into();
    config.project_root = project_root;
    let mut state = happyview::state::state_with_pool_on(config, pool, backend);
    state.official_registry_config.registry = Some(RegistrySource {
        base_url: "http://127.0.0.1:1".into(),
        ..RegistrySource::production()
    });
    let router = happyview::server::router(state.clone());
    App {
        state,
        router,
        served,
        base,
    }
}

async fn seed(app: &App) {
    for table in [
        "happyview_project_deployments",
        "happyview_template_packages",
        "happyview_lexicons",
    ] {
        app.exec(&format!("DELETE FROM {table}"), &[]).await;
    }
    app.exec(
        "DELETE FROM happyview_script_variables WHERE key LIKE 'BOOKMARKS_%'",
        &[],
    )
    .await;
    app.exec(
        "DELETE FROM happyview_user_permissions WHERE user_id = ?",
        &[ADMIN.0],
    )
    .await;
    app.exec("DELETE FROM happyview_users WHERE id = ?", &[ADMIN.0])
        .await;
    app.exec(
        "INSERT INTO happyview_users (id, did, is_super, created_at) VALUES (?, ?, 1, ?)",
        &[ADMIN.0, ADMIN.1, "2026-01-01T00:00:00+00:00"],
    )
    .await;
    app.state
        .lexicons
        .load_from_db(&app.state.db)
        .await
        .unwrap();
}

fn message(body: &Value) -> &str {
    body["message"]
        .as_str()
        .or(body["error"].as_str())
        .unwrap_or_default()
}

fn paths(changes: &Value) -> Vec<(String, String)> {
    changes
        .as_array()
        .unwrap()
        .iter()
        .map(|c| {
            (
                c["path"].as_str().unwrap().to_string(),
                c["action"].as_str().unwrap().to_string(),
            )
        })
        .collect()
}

#[tokio::test]
async fn a_template_installs_upgrades_and_is_removed() {
    let _lock = common::db::acquire_test_lock().await;
    for (pool, backend) in happyview::test_support::test_pools().await {
        let label = format!("{backend:?}");
        happyview::db::migrate(&pool, backend).await;
        let app = app(pool.clone(), backend, None).await;
        seed(&app).await;

        let variable = "[variables.BOOKMARKS_SCOPE]\ndescription = \"Who to index.\"\ndefault = \"all\"\nrequired = true\n";
        let saved = lexicon(SAVED, "one");
        let tag = lexicon(TAG, "one");
        let v1 = package(
            "1.0.0",
            variable,
            &[(SAVED_PATH, saved.as_str()), (TAG_PATH, tag.as_str())],
        );
        let v1_url = app.serve("v1.tar.gz", v1.clone());

        // An instance with no project previews and installs into a new one.
        let preview = app.preview(&v1_url).await;
        assert_eq!(preview.status, 200, "{label}: {}", preview.body);
        assert_eq!(preview.body["step"], "install", "{label}");
        assert_eq!(preview.body["sha256"], sha256(&v1), "{label}");
        assert_eq!(
            paths(&preview.body["files"]),
            [
                (SAVED_PATH.to_string(), "added".to_string()),
                (TAG_PATH.to_string(), "added".to_string()),
            ],
            "{label}"
        );
        assert_eq!(preview.body["build"]["deferred"], false, "{label}");
        assert_eq!(
            preview.body["build"]["changes"]["lexicons"]["added"],
            json!([SAVED, TAG]),
            "{label}: {}",
            preview.body
        );
        assert_eq!(preview.body["variables"][0]["set"], false, "{label}");
        let digest = preview.body["preview_digest"].clone();

        let reply = app
            .send(
                Method::POST,
                "/admin/templates",
                Some(json!({"url": v1_url, "preview_digest": "stale"})),
            )
            .await;
        assert_eq!(reply.status, 409, "{label}: {}", reply.body);

        let reply = app
            .send(
                Method::POST,
                "/admin/templates",
                Some(json!({"url": v1_url, "preview_digest": digest, "variables": {"BOOKMARKS_OTHER": "x"}})),
            )
            .await;
        assert_eq!(reply.status, 400, "{label}: {}", reply.body);

        let reply = app
            .send(
                Method::POST,
                "/admin/templates",
                Some(json!({"url": v1_url, "preview_digest": digest})),
            )
            .await;
        assert_eq!(reply.status, 200, "{label}: {}", reply.body);
        assert_eq!(reply.body["step"], "install", "{label}");
        let served: Vec<String> = app.state.project.load().lexicons.keys().cloned().collect();
        assert_eq!(served, [SAVED, TAG], "{label}");

        let status = app.send(Method::GET, "/admin/project", None).await;
        assert_eq!(
            status.body["origin"], "template",
            "{label}: {}",
            status.body
        );
        let kinds: Vec<&str> = status.body["drift"]
            .as_array()
            .map(|e| e.iter().filter_map(|x| x["kind"].as_str()).collect())
            .unwrap_or_default();
        assert!(kinds.contains(&"template"), "{label}: {}", status.body);

        let list = app.send(Method::GET, "/admin/templates", None).await;
        assert_eq!(list.status, 200, "{label}");
        assert_eq!(list.body[0]["id"], "bookmarks", "{label}");
        assert_eq!(list.body[0]["version"], "1.0.0", "{label}");
        assert_eq!(list.body[0]["url"], v1_url, "{label}");

        let toml = String::from_utf8(app.files().await["happyview.toml"].clone()).unwrap();
        assert!(toml.contains("[templates.bookmarks]"), "{label}: {toml}");

        let sql = adapt_sql(
            "SELECT value FROM happyview_script_variables WHERE key = ?",
            backend,
        );
        let row: Option<(String,)> = happyview::db::query_as(&sql)
            .bind("BOOKMARKS_SCOPE")
            .fetch_optional(&app.state.db)
            .await
            .unwrap();
        assert!(row.is_some(), "{label}: the default was stored");

        // A deploy that doesn't carry the install is drift.
        let bundle = archive(&[(SAVED_PATH, saved.as_bytes())]);
        let (name, value) = common::auth::admin_cookie_header(ADMIN.1, &app.state.cookie_key);
        let response = app
            .router
            .clone()
            .oneshot(
                Request::builder()
                    .method(Method::PUT)
                    .uri("/admin/project")
                    .header("host", "127.0.0.1")
                    .header(name, value)
                    .header("content-type", "application/gzip")
                    .body(Body::from(bundle))
                    .unwrap(),
            )
            .await
            .unwrap();
        let status = response.status().as_u16();
        let bytes = response.into_body().collect().await.unwrap().to_bytes();
        let body: Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(status, 409, "{label}: {body}");
        assert_eq!(body["error"], "ProjectDrift", "{label}");

        // An upgrade takes the new copy of an untouched file and drops one
        // the new version no longer has.
        let saved2 = lexicon(SAVED, "two");
        let v2 = package("1.1.0", variable, &[(SAVED_PATH, saved2.as_str())]);
        let v2_url = app.serve("v2.tar.gz", v2.clone());
        let preview = app.preview(&v2_url).await;
        assert_eq!(preview.status, 200, "{label}: {}", preview.body);
        assert_eq!(preview.body["step"], "upgrade", "{label}");
        assert_eq!(preview.body["installed_version"], "1.0.0", "{label}");
        assert_eq!(
            paths(&preview.body["files"]),
            [
                (SAVED_PATH.to_string(), "updated".to_string()),
                (TAG_PATH.to_string(), "removed".to_string()),
            ],
            "{label}"
        );
        let reply = app
            .send(
                Method::POST,
                "/admin/templates",
                Some(json!({"url": v2_url, "preview_digest": preview.body["preview_digest"]})),
            )
            .await;
        assert_eq!(reply.status, 200, "{label}: {}", reply.body);
        let files = app.files().await;
        assert_eq!(files[SAVED_PATH], saved2.as_bytes(), "{label}");
        assert!(!files.contains_key(TAG_PATH), "{label}");

        // A package no longer installed stays until it ages out.
        let stored = happyview::template::store::get(&app.state.db, backend, &sha256(&v1))
            .await
            .unwrap();
        assert!(stored.is_some(), "{label}: a fresh package stays");
        app.exec(
            "UPDATE happyview_template_packages SET stored_at = ? WHERE sha256 = ?",
            &["2026-01-01T00:00:00+00:00", &sha256(&v1)],
        )
        .await;

        // A removal previews, then takes the files and the entry.
        let reply = app
            .send(
                Method::DELETE,
                "/admin/templates/bookmarks?dry_run=true",
                None,
            )
            .await;
        assert_eq!(reply.status, 200, "{label}: {}", reply.body);
        assert_eq!(
            reply.body["conflicts"][0]["reason"], "lexicon_on_remove",
            "{label}"
        );
        let reply = app
            .send(Method::DELETE, "/admin/templates/bookmarks", None)
            .await;
        assert_eq!(reply.status, 409, "{label}: {}", reply.body);
        let reply = app
            .send(
                Method::DELETE,
                "/admin/templates/bookmarks",
                Some(json!({"resolutions": {SAVED_PATH: "remove"}, "variables": ["BOOKMARKS_SCOPE"]})),
            )
            .await;
        assert_eq!(reply.status, 200, "{label}: {}", reply.body);
        let files = app.files().await;
        assert!(!files.contains_key(SAVED_PATH), "{label}");
        let toml =
            String::from_utf8(files.get("happyview.toml").cloned().unwrap_or_default()).unwrap();
        assert!(!toml.contains("[templates"), "{label}: {toml}");
        let list = app.send(Method::GET, "/admin/templates", None).await;
        assert_eq!(list.body, json!([]), "{label}");
        let stored = happyview::template::store::get(&app.state.db, backend, &sha256(&v1))
            .await
            .unwrap();
        assert!(stored.is_none(), "{label}: the aged package was pruned");
        let reply = app
            .send(Method::DELETE, "/admin/templates/bookmarks", None)
            .await;
        assert_eq!(reply.status, 404, "{label}");
    }
}

#[tokio::test]
async fn conflicts_and_refusals() {
    let _lock = common::db::acquire_test_lock().await;
    for (pool, backend) in happyview::test_support::test_pools().await {
        let label = format!("{backend:?}");
        happyview::db::migrate(&pool, backend).await;
        let app = app(pool.clone(), backend, None).await;
        seed(&app).await;

        // A dashboard lexicon with the template's NSID needs a choice.
        let reply = app
            .send(
                Method::POST,
                "/admin/lexicons",
                Some(json!({"lexicon_json": serde_json::from_str::<Value>(&lexicon(SAVED, "mine")).unwrap()})),
            )
            .await;
        assert_eq!(reply.status, 201, "{label}: {}", reply.body);
        let theirs = lexicon(SAVED, "theirs");
        let url = app.serve(
            "t.tar.gz",
            package("1.0.0", "", &[(SAVED_PATH, theirs.as_str())]),
        );
        let preview = app.preview(&url).await;
        assert_eq!(preview.status, 200, "{label}: {}", preview.body);
        assert_eq!(preview.body["conflicts"][0]["path"], SAVED_PATH, "{label}");
        assert_eq!(
            preview.body["conflicts"][0]["reason"], "manual_lexicon",
            "{label}"
        );
        let digest = preview.body["preview_digest"].clone();
        let reply = app
            .send(
                Method::POST,
                "/admin/templates",
                Some(json!({"url": url, "preview_digest": digest})),
            )
            .await;
        assert_eq!(reply.status, 409, "{label}: {}", reply.body);
        let reply = app
            .send(
                Method::POST,
                "/admin/templates",
                Some(json!({"url": url, "preview_digest": digest, "resolutions": {SAVED_PATH: "keep"}})),
            )
            .await;
        assert_eq!(reply.status, 200, "{label}: {}", reply.body);
        let toml = String::from_utf8(app.files().await["happyview.toml"].clone()).unwrap();
        assert!(toml.contains("detached"), "{label}: {toml}");
        assert!(!app.files().await.contains_key(SAVED_PATH), "{label}");

        // A required variable with no default must be given.
        seed(&app).await;
        let url = app.serve(
            "v.tar.gz",
            package(
                "1.0.0",
                "[variables.BOOKMARKS_KEY]\ndescription = \"A key.\"\nrequired = true\n",
                &[(SAVED_PATH, theirs.as_str())],
            ),
        );
        let preview = app.preview(&url).await;
        assert_eq!(preview.status, 200, "{label}: {}", preview.body);
        let reply = app
            .send(
                Method::POST,
                "/admin/templates",
                Some(json!({"url": url, "preview_digest": preview.body["preview_digest"]})),
            )
            .await;
        assert_eq!(reply.status, 400, "{label}: {}", reply.body);
        assert!(
            message(&reply.body).contains("BOOKMARKS_KEY"),
            "{label}: {}",
            reply.body
        );

        // A backfill for a lexicon the template doesn't have is refused.
        let reply = app
            .send(
                Method::POST,
                "/admin/templates",
                Some(json!({
                    "url": url,
                    "preview_digest": preview.body["preview_digest"],
                    "variables": {"BOOKMARKS_KEY": "k"},
                    "backfill": {"com.example.unknown": true},
                })),
            )
            .await;
        assert_eq!(reply.status, 400, "{label}: {}", reply.body);

        // A sha256 that doesn't match is refused before anything else.
        let reply = app
            .send(
                Method::POST,
                "/admin/templates/preview",
                Some(json!({"url": url, "sha256": "0".repeat(64)})),
            )
            .await;
        assert_eq!(reply.status, 400, "{label}: {}", reply.body);

        // A plugin the registry can't be reached for fails the preview.
        let url = app.serve(
            "p.tar.gz",
            package(
                "1.0.0",
                "[requires.interpreters]\nhappyview-lua = { did = \"did:plc:mo7vq4jbioxwafy5zkcc3eux\", version = \">=0.1.0\" }\n",
                &[(SAVED_PATH, theirs.as_str())],
            ),
        );
        let preview = app.preview(&url).await;
        assert_ne!(preview.status, 200, "{label}: {}", preview.body);
        assert!(
            message(&preview.body).contains("happyview-lua"),
            "{label}: {}",
            preview.body
        );
    }
}

#[tokio::test]
async fn an_instance_serving_a_project_from_disk_refuses() {
    let _lock = common::db::acquire_test_lock().await;
    let dir = tempfile::tempdir().unwrap();
    for (pool, backend) in happyview::test_support::test_pools().await {
        happyview::db::migrate(&pool, backend).await;
        let app = app(pool.clone(), backend, Some(dir.path().to_path_buf())).await;
        seed(&app).await;
        let url = app.serve("t.tar.gz", package("1.0.0", "", &[]));
        let reply = app.preview(&url).await;
        assert_eq!(reply.status, 409, "{backend:?}: {}", reply.body);
        assert!(
            message(&reply.body).contains("HAPPYVIEW_PROJECT"),
            "{backend:?}: {}",
            reply.body
        );
    }
}

const LIMITED: (&str, &str) = ("user-template-limited", "did:plc:templatelimited");
const LONG_AGO: &str = "2026-01-01T00:00:00+00:00";
const VARIABLE: &str =
    "[variables.BOOKMARKS_SCOPE]\ndescription = \"Who to index.\"\ndefault = \"all\"\n";
const JOB_PATH: &str = "src/jobs/bookmarks.sweep.lua";

/// A user holding only `permissions`.
async fn limited(app: &App, permissions: &[&str]) {
    app.exec(
        "DELETE FROM happyview_user_permissions WHERE user_id = ?",
        &[LIMITED.0],
    )
    .await;
    app.exec("DELETE FROM happyview_users WHERE id = ?", &[LIMITED.0])
        .await;
    app.exec(
        "INSERT INTO happyview_users (id, did, is_super, created_at) VALUES (?, ?, 0, ?)",
        &[LIMITED.0, LIMITED.1, LONG_AGO],
    )
    .await;
    for permission in permissions {
        app.exec(
            "INSERT INTO happyview_user_permissions (user_id, permission, granted_at) VALUES (?, ?, ?)",
            &[LIMITED.0, permission, LONG_AGO],
        )
        .await;
    }
}

impl App {
    async fn install_as(&self, did: &str, url: &str, extra: Value) -> Reply {
        let preview = self
            .send_as(
                did,
                Method::POST,
                "/admin/templates/preview",
                Some(json!({ "url": url })),
            )
            .await;
        assert_eq!(preview.status, 200, "{}", preview.body);
        let mut body = json!({"url": url, "preview_digest": preview.body["preview_digest"]});
        for (k, v) in extra.as_object().unwrap() {
            body[k] = v.clone();
        }
        self.send_as(did, Method::POST, "/admin/templates", Some(body))
            .await
    }
}

fn forbidden(reply: &Reply, permission: &str, label: &str) {
    assert_eq!(reply.status, 403, "{label}: {}", reply.body);
    assert!(
        message(&reply.body).contains(permission),
        "{label}: {permission}: {}",
        reply.body
    );
}

#[tokio::test]
async fn each_part_of_an_install_needs_its_permission() {
    let _lock = common::db::acquire_test_lock().await;
    for (pool, backend) in happyview::test_support::test_pools().await {
        let label = format!("{backend:?}");
        happyview::db::migrate(&pool, backend).await;
        let app = app(pool.clone(), backend, None).await;
        seed(&app).await;
        let saved = lexicon(SAVED, "one");
        let plain = app.serve(
            "plain.tar.gz",
            package("1.0.0", "", &[(SAVED_PATH, saved.as_str())]),
        );

        limited(&app, &["project:deploy"]).await;
        let reply = app.install_as(LIMITED.1, &plain, json!({})).await;
        forbidden(&reply, "lexicons:create", &label);

        limited(&app, &["project:deploy", "lexicons:create"]).await;
        let reply = app
            .install_as(LIMITED.1, &plain, json!({"backfill": {SAVED: true}}))
            .await;
        forbidden(&reply, "backfill:create", &label);

        let remote = "com.example.remote.thing";
        let network = app.serve(
            "network.tar.gz",
            package_with(
                "1.0.0",
                "",
                &format!("[network_lexicons]\ninclude = [\"{remote}\"]\n\n[lexicons.\"{remote}\"]\nbackfill = true\n"),
                &[],
            ),
        );
        let preview = app.preview(&network).await;
        assert_eq!(preview.status, 200, "{label}: {}", preview.body);
        assert_eq!(
            preview.body["build"]["backfills"],
            json!([remote]),
            "{label}: {}",
            preview.body
        );
        let reply = app.install_as(LIMITED.1, &network, json!({})).await;
        forbidden(&reply, "backfill:create", &label);

        let variable = app.serve(
            "variable.tar.gz",
            package("1.0.0", VARIABLE, &[(SAVED_PATH, saved.as_str())]),
        );
        let reply = app.install_as(LIMITED.1, &variable, json!({})).await;
        forbidden(&reply, "script-variables:create", &label);

        let reply = app.install(&variable, json!({})).await;
        assert_eq!(reply.status, 200, "{label}: {}", reply.body);
        let reply = app
            .send_as(
                LIMITED.1,
                Method::DELETE,
                "/admin/templates/bookmarks",
                Some(json!({"resolutions": {SAVED_PATH: "remove"}, "variables": ["BOOKMARKS_SCOPE"]})),
            )
            .await;
        forbidden(&reply, "script-variables:delete", &label);

        limited(&app, &["project:deploy"]).await;
        let reply = app
            .send_as(
                LIMITED.1,
                Method::DELETE,
                "/admin/templates/bookmarks",
                Some(json!({"resolutions": {SAVED_PATH: "remove"}})),
            )
            .await;
        forbidden(&reply, "lexicons:create", &label);
    }
}

#[tokio::test]
async fn an_upgrade_settles_a_conflict_and_a_removal_is_drift_to_an_older_deploy() {
    let _lock = common::db::acquire_test_lock().await;
    for (pool, backend) in happyview::test_support::test_pools().await {
        let label = format!("{backend:?}");
        happyview::db::migrate(&pool, backend).await;
        let app = app(pool.clone(), backend, None).await;
        seed(&app).await;
        let (saved, tag) = (lexicon(SAVED, "one"), lexicon(TAG, "one"));
        let v1 = app.serve(
            "v1.tar.gz",
            package(
                "1.0.0",
                "",
                &[(SAVED_PATH, saved.as_str()), (TAG_PATH, tag.as_str())],
            ),
        );
        let reply = app.install(&v1, json!({})).await;
        assert_eq!(reply.status, 200, "{label}: {}", reply.body);

        let mut files = app.files().await;
        files.insert(SAVED_PATH.into(), lexicon(SAVED, "mine").into_bytes());
        let reply = app.put_project(&files, true).await;
        assert_eq!(reply.status, 200, "{label}: {}", reply.body);

        let saved2 = lexicon(SAVED, "two");
        let v2_bytes = package(
            "1.1.0",
            "",
            &[(SAVED_PATH, saved2.as_str()), (TAG_PATH, tag.as_str())],
        );
        let v2 = app.serve("v2.tar.gz", v2_bytes);
        let preview = app.preview(&v2).await;
        assert_eq!(preview.status, 200, "{label}: {}", preview.body);
        assert_eq!(preview.body["step"], "upgrade", "{label}");
        assert_eq!(
            preview.body["conflicts"][0]["reason"], "changed_on_both",
            "{label}: {}",
            preview.body
        );
        assert_eq!(
            preview.body["conflicts"][0]["choices"],
            json!(["keep", "replace"]),
            "{label}"
        );
        assert_eq!(preview.body["source_changed_from"], v1, "{label}");
        let reply = app.install(&v2, json!({})).await;
        assert_eq!(reply.status, 409, "{label}: {}", reply.body);
        let reply = app
            .install(&v2, json!({"resolutions": {SAVED_PATH: "replace"}}))
            .await;
        assert_eq!(reply.status, 200, "{label}: {}", reply.body);
        assert_eq!(app.files().await[SAVED_PATH], saved2.as_bytes(), "{label}");

        let before = app.files().await;
        let reply = app
            .send(
                Method::DELETE,
                "/admin/templates/bookmarks",
                Some(json!({"resolutions": {SAVED_PATH: "remove", TAG_PATH: "remove"}})),
            )
            .await;
        assert_eq!(reply.status, 200, "{label}: {}", reply.body);
        assert_eq!(reply.body["unreadable_templates"], json!([]), "{label}");
        let status = app.send(Method::GET, "/admin/project", None).await;
        let kinds: Vec<&str> = status.body["drift"]
            .as_array()
            .map(|e| e.iter().filter_map(|x| x["kind"].as_str()).collect())
            .unwrap_or_default();
        assert!(kinds.contains(&"template"), "{label}: {}", status.body);
        let reply = app.put_project(&before, false).await;
        assert_eq!(reply.status, 409, "{label}: {}", reply.body);
        assert_eq!(reply.body["error"], "ProjectDrift", "{label}");
    }
}

#[tokio::test]
async fn a_dashboard_script_or_a_network_lexicon_needs_a_choice() {
    if !common::echo_interpreter::is_built() {
        happyview::test_support::unavailable(common::echo_interpreter::BUILD);
        return;
    }
    let _lock = common::db::acquire_test_lock().await;
    for (pool, backend) in happyview::test_support::test_pools().await {
        let label = format!("{backend:?}");
        happyview::db::migrate(&pool, backend).await;
        let app = app(pool.clone(), backend, None).await;
        seed(&app).await;
        app.state
            .plugin_registry
            .register(common::echo_interpreter::plugin_with_extensions(
                "lua",
                &["lua"],
            ))
            .await;
        let now = happyview::db::now_rfc3339();
        app.exec(
            "DELETE FROM happyview_scripts WHERE id = ?",
            &["job.run:bookmarks.sweep"],
        )
        .await;
        app.exec(
            "INSERT INTO happyview_scripts (id, script_type, body, created_at, updated_at) VALUES (?, 'lua', 'return 1', ?, ?)",
            &["job.run:bookmarks.sweep", &now, &now],
        )
        .await;
        app.exec(
            "INSERT INTO happyview_lexicons (id, lexicon_json, backfill, source, authority_did, last_fetched_at, created_at) VALUES (?, ?, 0, 'network', ?, ?, ?)",
            &[SAVED, &lexicon(SAVED, "published"), "did:plc:authority", &now, &now],
        )
        .await;
        app.state
            .lexicons
            .load_from_db(&app.state.db)
            .await
            .unwrap();

        let saved = lexicon(SAVED, "bundled");
        let url = app.serve(
            "t.tar.gz",
            package(
                "1.0.0",
                "",
                &[(SAVED_PATH, saved.as_str()), (JOB_PATH, "return 2")],
            ),
        );
        let preview = app.preview(&url).await;
        assert_eq!(preview.status, 200, "{label}: {}", preview.body);
        let conflicts: Vec<(String, String, Value)> = preview.body["conflicts"]
            .as_array()
            .unwrap()
            .iter()
            .map(|c| {
                (
                    c["path"].as_str().unwrap().to_string(),
                    c["reason"].as_str().unwrap().to_string(),
                    c["choices"].clone(),
                )
            })
            .collect();
        assert_eq!(
            conflicts,
            [
                (
                    JOB_PATH.to_string(),
                    "manual_script".to_string(),
                    json!(["keep", "replace"])
                ),
                (
                    SAVED_PATH.to_string(),
                    "network_lexicon".to_string(),
                    json!(["keep"])
                ),
            ],
            "{label}: {}",
            preview.body
        );
        let reply = app
            .install(
                &url,
                json!({"resolutions": {SAVED_PATH: "replace", JOB_PATH: "replace"}}),
            )
            .await;
        assert_eq!(reply.status, 400, "{label}: {}", reply.body);
        let reply = app
            .install(
                &url,
                json!({"resolutions": {SAVED_PATH: "keep", JOB_PATH: "replace"}}),
            )
            .await;
        assert_eq!(reply.status, 200, "{label}: {}", reply.body);
        let files = app.files().await;
        assert!(files.contains_key(JOB_PATH), "{label}");
        assert!(!files.contains_key(SAVED_PATH), "{label}");
        let config = String::from_utf8(files["happyview.toml"].clone()).unwrap();
        assert!(!config.contains("[lexicons."), "{label}: {config}");
    }
}

#[tokio::test]
async fn a_lexicon_an_installed_plugin_relies_on_is_not_replaced_incompatibly() {
    let _lock = common::db::acquire_test_lock().await;
    for (pool, backend) in happyview::test_support::test_pools().await {
        let label = format!("{backend:?}");
        happyview::db::migrate(&pool, backend).await;
        let app = app(pool.clone(), backend, None).await;
        seed(&app).await;
        let mine: Value = serde_json::from_str(&lexicon(SAVED, "mine")).unwrap();
        let manifest: happyview::plugin::PluginManifest = serde_json::from_value(json!({
            "id": "claimer", "name": "claimer", "version": "1.0.0", "api_version": "2",
            "plugin_type": "library", "capabilities": [], "lexicons": [mine.clone()],
        }))
        .unwrap();
        app.state
            .plugin_registry
            .register(happyview::plugin::LoadedPlugin {
                info: manifest.clone().into(),
                source: happyview::plugin::PluginSource::File {
                    path: "claimer".into(),
                },
                wasm_bytes: Vec::new(),
                manifest: Some(manifest),
            })
            .await;
        let reply = app
            .send(
                Method::POST,
                "/admin/lexicons",
                Some(json!({ "lexicon_json": mine })),
            )
            .await;
        assert_eq!(reply.status, 201, "{label}: {}", reply.body);

        let query =
            json!({"lexicon": 1, "id": SAVED, "defs": {"main": {"type": "query"}}}).to_string();
        let url = app.serve(
            "q.tar.gz",
            package("1.0.0", "", &[(SAVED_PATH, query.as_str())]),
        );
        let reply = app
            .install(&url, json!({"resolutions": {SAVED_PATH: "replace"}}))
            .await;
        assert_eq!(reply.status, 409, "{label}: {}", reply.body);
        assert_eq!(
            reply.body["error"], "LexiconClaimed",
            "{label}: {}",
            reply.body
        );
        assert!(!app.files().await.contains_key(SAVED_PATH), "{label}");
    }
}

#[tokio::test]
async fn a_variable_that_fails_to_save_is_reported() {
    let _lock = common::db::acquire_test_lock().await;
    for (pool, backend) in happyview::test_support::test_pools().await {
        let label = format!("{backend:?}");
        happyview::db::migrate(&pool, backend).await;
        let app = app(pool.clone(), backend, None).await;
        seed(&app).await;
        let saved = lexicon(SAVED, "one");
        let url = app.serve(
            "v.tar.gz",
            package("1.0.0", VARIABLE, &[(SAVED_PATH, saved.as_str())]),
        );
        let preview = app.preview(&url).await;
        assert_eq!(preview.status, 200, "{label}: {}", preview.body);
        let (create, drop) = match backend {
            DatabaseBackend::Postgres => (
                vec![
                    "CREATE OR REPLACE FUNCTION refuse_template_variable() RETURNS trigger AS 'BEGIN RAISE EXCEPTION ''refused''; END' LANGUAGE plpgsql",
                    "CREATE TRIGGER refuse_template_variable BEFORE INSERT ON happyview_script_variables FOR EACH ROW EXECUTE FUNCTION refuse_template_variable()",
                ],
                vec![
                    "DROP TRIGGER IF EXISTS refuse_template_variable ON happyview_script_variables",
                    "DROP FUNCTION IF EXISTS refuse_template_variable()",
                ],
            ),
            DatabaseBackend::Sqlite => (
                vec![
                    "CREATE TRIGGER refuse_template_variable BEFORE INSERT ON happyview_script_variables BEGIN SELECT RAISE(ABORT, 'refused'); END",
                ],
                vec!["DROP TRIGGER IF EXISTS refuse_template_variable"],
            ),
        };
        for sql in &create {
            app.exec(sql, &[]).await;
        }
        let reply = app
            .send(
                Method::POST,
                "/admin/templates",
                Some(json!({"url": url, "preview_digest": preview.body["preview_digest"]})),
            )
            .await;
        for sql in &drop {
            app.exec(sql, &[]).await;
        }
        assert_eq!(reply.status, 200, "{label}: {}", reply.body);
        assert_eq!(
            reply.body["unset_variables"],
            json!(["BOOKMARKS_SCOPE"]),
            "{label}"
        );
        let list = app.send(Method::GET, "/admin/templates", None).await;
        assert_eq!(list.body[0]["id"], "bookmarks", "{label}");
    }
}

#[tokio::test]
async fn an_oversized_package_is_refused() {
    let _lock = common::db::acquire_test_lock().await;
    for (pool, backend) in happyview::test_support::test_pools().await {
        let label = format!("{backend:?}");
        happyview::db::migrate(&pool, backend).await;
        let app = app(pool.clone(), backend, None).await;
        seed(&app).await;
        let big = app.serve(
            "big.tar.gz",
            vec![0; happyview::template::package::MAX_PACKAGE_BYTES + 1],
        );
        let reply = app.preview(&big).await;
        assert_eq!(reply.status, 400, "{label}: {}", reply.body);
        assert!(
            message(&reply.body).contains("larger than"),
            "{label}: {}",
            reply.body
        );

        let mut builder = tar::Builder::new(GzEncoder::new(Vec::new(), Compression::fast()));
        let mut header = tar::Header::new_gnu();
        header.set_size(1);
        header.set_mode(0o644);
        builder
            .append_data(&mut header, "a/".repeat(28 * 1024 * 1024), &b"x"[..])
            .unwrap();
        let wide = app.serve(
            "wide.tar.gz",
            builder.into_inner().unwrap().finish().unwrap(),
        );
        let reply = app.preview(&wide).await;
        assert_eq!(reply.status, 400, "{label}: {}", reply.body);
        assert!(
            message(&reply.body).contains("expands past"),
            "{label}: {}",
            reply.body
        );
    }
}

#[tokio::test]
async fn a_template_script_for_a_declared_network_query_is_served_once_installed() {
    if !common::echo_interpreter::is_built() {
        happyview::test_support::unavailable(common::echo_interpreter::BUILD);
        return;
    }
    let _lock = common::db::acquire_test_lock().await;
    for (pool, backend) in happyview::test_support::test_pools().await {
        let label = format!("{backend:?}");
        happyview::db::migrate(&pool, backend).await;
        let app = app(pool.clone(), backend, None).await;
        seed(&app).await;
        app.state
            .plugin_registry
            .register(common::echo_interpreter::plugin_with_extensions(
                "lua",
                &["lua"],
            ))
            .await;
        let remote = "org.other.getStuff";
        let doc = json!({"lexicon": 1, "id": remote, "defs": {"main": {
            "type": "query", "output": {"encoding": "application/json"}
        }}});
        let now = happyview::db::now_rfc3339();
        app.exec(
            "INSERT INTO happyview_lexicons (id, lexicon_json, backfill, source, authority_did, last_fetched_at, created_at) VALUES (?, ?, 0, 'network', ?, ?, ?)",
            &[remote, &doc.to_string(), "did:plc:authority", &now, &now],
        )
        .await;
        app.state
            .lexicons
            .load_from_db(&app.state.db)
            .await
            .unwrap();

        let script = "src/lexicons/org/other/getStuff.query.lua";
        let url = app.serve(
            "network.tar.gz",
            package_with(
                "1.0.0",
                "",
                &format!("[network_lexicons]\ninclude = [\"{remote}\"]\n"),
                &[(script, "stuff")],
            ),
        );
        let reply = app.install(&url, json!({})).await;
        assert_eq!(reply.status, 200, "{label}: {}", reply.body);
        assert!(app.files().await.contains_key(script), "{label}");
        let served = app.state.project.load();
        let handler = served
            .scripts
            .get(&format!("xrpc.query:{remote}"))
            .unwrap_or_else(|| panic!("{label}: {:?}", served.scripts.keys()));
        assert_eq!(handler.path, std::path::PathBuf::from(script), "{label}");
    }
}

/// A project that opted out of the default alias gets a template's `@/`
/// imports as relative paths, and the upgrade after merges cleanly.
#[tokio::test]
async fn an_opted_out_project_installs_relative_imports_and_upgrades_cleanly() {
    let _lock = common::db::acquire_test_lock().await;
    const FEED: &str = "src/lib/templates/bookmarks/feed.ts";
    const HELPER: &str = "src/lib/templates/bookmarks/x.ts";
    for (pool, backend) in happyview::test_support::test_pools().await {
        let label = format!("{backend:?}");
        happyview::db::migrate(&pool, backend).await;
        let app = app(pool.clone(), backend, None).await;
        seed(&app).await;
        let opted_out = Files::from([
            ("happyview.toml".to_string(), Vec::new()),
            (
                "tsconfig.json".to_string(),
                b"{ \"compilerOptions\": { \"paths\": {} } }\n".to_vec(),
            ),
        ]);
        let reply = app.put_project(&opted_out, true).await;
        assert_eq!(reply.status, 200, "{label}: {}", reply.body);

        let saved = lexicon(SAVED, "one");
        let feed = |n: u8| {
            format!(
                "import {{ x }} from \"@/lib/templates/bookmarks/x\";\nexport const feed = () => x + {n};\n"
            )
        };
        let v1 = app.serve(
            "v1.tar.gz",
            package(
                "1.0.0",
                "",
                &[
                    (SAVED_PATH, saved.as_str()),
                    (FEED, feed(1).as_str()),
                    (HELPER, "export const x = 1;\n"),
                ],
            ),
        );
        let preview = app.preview(&v1).await;
        assert_eq!(preview.status, 200, "{label}: {}", preview.body);
        assert_eq!(
            preview.body["imports_rewritten"],
            json!([{ "path": FEED, "imports": 1 }]),
            "{label}: {}",
            preview.body
        );
        let reply = app.install(&v1, json!({})).await;
        assert_eq!(reply.status, 200, "{label}: {}", reply.body);
        let files = app.files().await;
        assert_eq!(
            String::from_utf8(files[FEED].clone()).unwrap(),
            "import { x } from \"./x\";\nexport const feed = () => x + 1;\n",
            "{label}"
        );
        assert_eq!(
            files["tsconfig.json"], opted_out["tsconfig.json"],
            "{label}"
        );

        let v2 = app.serve(
            "v2.tar.gz",
            package(
                "1.1.0",
                "",
                &[
                    (SAVED_PATH, saved.as_str()),
                    (FEED, feed(2).as_str()),
                    (HELPER, "export const x = 1;\n"),
                ],
            ),
        );
        let preview = app.preview(&v2).await;
        assert_eq!(preview.status, 200, "{label}: {}", preview.body);
        assert_eq!(preview.body["step"], "upgrade", "{label}");
        assert_eq!(
            preview.body["conflicts"],
            json!([]),
            "{label}: {}",
            preview.body
        );
        let reply = app.install(&v2, json!({})).await;
        assert_eq!(reply.status, 200, "{label}: {}", reply.body);
        assert_eq!(
            String::from_utf8(app.files().await[FEED].clone()).unwrap(),
            "import { x } from \"./x\";\nexport const feed = () => x + 2;\n",
            "{label}"
        );
    }
}
