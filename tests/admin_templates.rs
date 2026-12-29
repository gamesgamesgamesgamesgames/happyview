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
use http_body_util::BodyExt;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use tower::ServiceExt;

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
        let (name, value) = common::auth::admin_cookie_header(ADMIN.1, &self.state.cookie_key);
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
    let manifest = format!(
        "[template]\nid = \"bookmarks\"\nname = \"Bookmarks\"\nversion = \"{version}\"\nlicense = \"MIT\"\nhappyview = \">=3.0.0-beta.1\"\n{extra_manifest}"
    );
    let mut all: Vec<(&str, &[u8])> = vec![
        ("template.toml", manifest.as_bytes()),
        (
            "happyview.toml",
            b"[lexicons.\"com.example.bookmarks.saved\"]\nbackfill = false\n",
        ),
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
    let state = happyview::state::state_with_pool_on(config, pool, backend);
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

        // Only the installed package is kept.
        let stored = happyview::template::store::get(&app.state.db, backend, &sha256(&v1))
            .await
            .unwrap();
        assert!(stored.is_none(), "{label}: the old package was pruned");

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
