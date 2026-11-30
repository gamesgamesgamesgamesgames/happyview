//! Dashboard edits to a deployed project: the admin write lands in the
//! project's own files, the instance serves the result, `GET /admin/project`
//! reports the drift, and a deploy that would undo it is refused unless
//! forced.
//!
//! Runs on in-memory SQLite, and on Postgres too when `TEST_DATABASE_URL`
//! names one.

mod common;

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

const ADMIN: (&str, &str) = ("user-edit-admin", "did:plc:editadmin");

const THING: &str = "com.example.thing";
const THING_PATH: &str = "src/lexicons/com/example/thing.json";
const OTHER: &str = "com.example.other";
const OTHER_PATH: &str = "src/lexicons/com/example/other.json";

const TOML: &str = "# Kept by hand\n[lexicons.\"com.example.thing\"]\nindexed = true # watched\n";

struct App {
    state: AppState,
    router: axum::Router,
}

struct Reply {
    status: u16,
    body: Value,
    bytes: Vec<u8>,
}

impl App {
    async fn send(&self, method: Method, uri: &str, body: Option<(&str, Vec<u8>)>) -> Reply {
        self.send_as(ADMIN.1, method, uri, body).await
    }

    async fn send_as(
        &self,
        did: &str,
        method: Method,
        uri: &str,
        body: Option<(&str, Vec<u8>)>,
    ) -> Reply {
        let (name, value) = common::auth::admin_cookie_header(did, &self.state.cookie_key);
        let request = Request::builder()
            .method(method)
            .uri(uri)
            .header("host", "127.0.0.1")
            .header(name, value);
        let request = match body {
            Some((kind, body)) => request
                .header("content-type", kind)
                .body(Body::from(body))
                .unwrap(),
            None => request.body(Body::empty()).unwrap(),
        };
        let response = self.router.clone().oneshot(request).await.unwrap();
        let status = response.status().as_u16();
        let bytes = response
            .into_body()
            .collect()
            .await
            .unwrap()
            .to_bytes()
            .to_vec();
        let body = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
        Reply {
            status,
            body,
            bytes,
        }
    }

    async fn deploy(&self, query: &str, bundle: Vec<u8>) -> Reply {
        self.send(
            Method::PUT,
            &format!("/admin/project{query}"),
            Some(("application/gzip", bundle)),
        )
        .await
    }

    async fn upload(&self, body: Value) -> Reply {
        self.send(
            Method::POST,
            "/admin/lexicons",
            Some(("application/json", body.to_string().into_bytes())),
        )
        .await
    }

    async fn project(&self) -> Value {
        let reply = self.send(Method::GET, "/admin/project", None).await;
        assert_eq!(reply.status, 200, "{}", reply.body);
        reply.body
    }

    /// The files of the bundle the instance serves now.
    async fn current_files(&self) -> (Vec<u8>, happyview::project::deploy::drift::Files) {
        let sha = self.project().await["sha256"].as_str().unwrap().to_string();
        let reply = self
            .send(Method::GET, &format!("/admin/project/bundles/{sha}"), None)
            .await;
        assert_eq!(reply.status, 200);
        let files = happyview::project::deploy::bundle::files(&reply.bytes).unwrap();
        (reply.bytes, files)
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

fn lexicon(id: &str, description: &str) -> Value {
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
}

fn bundle(files: &[(&str, &[u8])]) -> Vec<u8> {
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

fn sha256(bytes: &[u8]) -> String {
    hex::encode(Sha256::digest(bytes))
}

async fn app(
    pool: sqlx::AnyPool,
    backend: DatabaseBackend,
    project_root: Option<std::path::PathBuf>,
) -> App {
    let mut config = happyview::test_support::test_config(backend);
    config.public_url = "http://127.0.0.1:0".into();
    config.plc_url = "http://127.0.0.1:1".into();
    config.relay_url = "http://127.0.0.1:1".into();
    config.session_secret = "test-session-secret-0123456789abcdef".into();
    config.project_root = project_root;
    let state = happyview::state::state_with_pool_on(config, pool, backend);
    let router = happyview::server::router(state.clone());
    App { state, router }
}

const LIMITED: (&str, &str) = ("user-edit-limited", "did:plc:editlimited");

async fn seed(app: &App) {
    app.exec("DELETE FROM happyview_project_deployments", &[])
        .await;
    app.exec(
        "DELETE FROM happyview_user_permissions WHERE user_id = ?",
        &[LIMITED.0],
    )
    .await;
    app.exec("DELETE FROM happyview_users WHERE id = ?", &[LIMITED.0])
        .await;
    app.exec(
        "INSERT INTO happyview_users (id, did, is_super, created_at) VALUES (?, ?, 0, ?)",
        &[LIMITED.0, LIMITED.1, "2026-01-01T00:00:00+00:00"],
    )
    .await;
    for permission in ["lexicons:create", "lexicons:read"] {
        app.exec(
            "INSERT INTO happyview_user_permissions (user_id, permission, granted_at) VALUES (?, ?, ?)",
            &[LIMITED.0, permission, "2026-01-01T00:00:00+00:00"],
        )
        .await;
    }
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
}

fn served_indexed(app: &App, id: &str) -> bool {
    app.state.project.load().lexicons[id].indexed
}

#[tokio::test]
async fn a_dashboard_edit_lands_in_the_project_and_a_deploy_sees_it() {
    let _lock = common::db::acquire_test_lock().await;
    for (pool, backend) in happyview::test_support::test_pools().await {
        let label = format!("{backend:?}");
        happyview::db::migrate(&pool, backend).await;
        let app = app(pool, backend, None).await;
        seed(&app).await;

        let thing = lexicon(THING, "one").to_string();
        let other = lexicon(OTHER, "one").to_string();
        let v1 = bundle(&[
            ("happyview.toml", TOML.as_bytes()),
            (THING_PATH, thing.as_bytes()),
            (OTHER_PATH, other.as_bytes()),
        ]);
        let reply = app.deploy("", v1.clone()).await;
        assert_eq!(reply.status, 200, "{label}: {}", reply.body);
        let project = app.project().await;
        assert_eq!(project["origin"], "hpy", "{label}");
        assert_eq!(project["drift"], json!([]), "{label}");

        // The edit: a new document and a setting, through the ordinary route.
        let reply = app
            .upload(json!({"lexicon_json": lexicon(THING, "two"), "indexed": false}))
            .await;
        assert_eq!(reply.status, 200, "{label}: {}", reply.body);
        assert!(!served_indexed(&app, THING), "{label}: not served");
        let served = app.state.lexicons.get(THING).await.unwrap();
        assert_eq!(
            served.raw["defs"]["main"]["description"], "two",
            "{label}: the new document is not served"
        );

        // Marked as edited where the dashboard lists it.
        let reply = app
            .send(Method::GET, &format!("/admin/lexicons/{THING}"), None)
            .await;
        assert_eq!(reply.body["layer"], "project", "{label}");
        assert_eq!(
            reply.body["edited_since_deploy"]["by"], ADMIN.1,
            "{label}: {}",
            reply.body
        );
        let reply = app
            .send(Method::GET, &format!("/admin/lexicons/{OTHER}"), None)
            .await;
        assert_eq!(reply.body["edited_since_deploy"], Value::Null, "{label}");

        // Reported as drift, against the last deploy.
        let project = app.project().await;
        assert_eq!(project["origin"], "dashboard", "{label}");
        assert_eq!(project["base"]["sha256"], sha256(&v1), "{label}");
        let places: Vec<&str> = project["drift"]
            .as_array()
            .unwrap()
            .iter()
            .map(|d| d["path"].as_str().unwrap())
            .collect();
        assert_eq!(places, ["happyview.toml", THING_PATH], "{label}: {project}");

        // The edited bundle keeps the file's comments, and the base is kept.
        let (edited, files) = app.current_files().await;
        let toml = String::from_utf8(files["happyview.toml"].clone()).unwrap();
        assert!(toml.starts_with("# Kept by hand\n"), "{label}: {toml}");
        assert!(
            toml.contains("indexed = false # watched"),
            "{label}: {toml}"
        );
        let base = app
            .send(
                Method::GET,
                &format!("/admin/project/bundles/{}", sha256(&v1)),
                None,
            )
            .await;
        assert_eq!(base.bytes, v1, "{label}");

        // Deploying the old files would undo the edit: a dry run says so, a
        // real deploy is refused, and nothing changes.
        let reply = app.deploy("?dry_run=true", v1.clone()).await;
        assert_eq!(reply.status, 200, "{label}: {}", reply.body);
        let states: Vec<&str> = reply.body["drift"]
            .as_array()
            .unwrap()
            .iter()
            .map(|d| d["state"].as_str().unwrap())
            .collect();
        assert_eq!(states, ["remote", "remote"], "{label}: {}", reply.body);
        let reply = app.deploy("", v1.clone()).await;
        assert_eq!(reply.status, 409, "{label}: {}", reply.body);
        assert_eq!(reply.body["error"], "ProjectDrift", "{label}");
        assert!(
            reply.body["message"]
                .as_str()
                .unwrap()
                .contains(&format!("lexicon {THING}")),
            "{label}: {}",
            reply.body
        );
        assert!(!served_indexed(&app, THING), "{label}: the refusal applied");

        // A local change to the same document is a conflict.
        let mine = lexicon(THING, "mine").to_string();
        let conflicting = bundle(&[
            ("happyview.toml", TOML.as_bytes()),
            (THING_PATH, mine.as_bytes()),
            (OTHER_PATH, other.as_bytes()),
        ]);
        let reply = app.deploy("?dry_run=true", conflicting).await;
        let doc = reply.body["drift"]
            .as_array()
            .unwrap()
            .iter()
            .find(|d| d["path"] == THING_PATH)
            .unwrap();
        assert_eq!(doc["state"], "conflict", "{label}: {}", reply.body);

        // A bundle that carries the edit deploys cleanly and becomes the base.
        let reply = app.deploy("", edited.clone()).await;
        assert_eq!(reply.status, 200, "{label}: {}", reply.body);
        assert_eq!(reply.body["drift"], json!([]), "{label}");
        let project = app.project().await;
        assert_eq!(project["origin"], "hpy", "{label}");
        assert_eq!(project["drift"], json!([]), "{label}");

        // An edit that changes nothing stores nothing.
        let reply = app
            .upload(json!({"lexicon_json": lexicon(THING, "two"), "indexed": false}))
            .await;
        assert_eq!(reply.status, 200, "{label}: {}", reply.body);
        assert_eq!(app.project().await["origin"], "hpy", "{label}");

        // Forcing overwrites an edit.
        let reply = app
            .upload(json!({"lexicon_json": lexicon(THING, "two"), "indexed": true}))
            .await;
        assert_eq!(reply.status, 200, "{label}: {}", reply.body);
        let reply = app.deploy("", edited.clone()).await;
        assert_eq!(reply.status, 409, "{label}: {}", reply.body);
        let reply = app.deploy("?force=true", edited.clone()).await;
        assert_eq!(reply.status, 200, "{label}: {}", reply.body);
        assert!(!served_indexed(&app, THING), "{label}");

        // Deleting a project lexicon takes its file out.
        let reply = app
            .send(Method::DELETE, &format!("/admin/lexicons/{OTHER}"), None)
            .await;
        assert_eq!(reply.status, 204, "{label}: {}", reply.body);
        assert!(
            !app.state.project.load().lexicons.contains_key(OTHER),
            "{label}"
        );
        let (_, files) = app.current_files().await;
        assert!(!files.contains_key(OTHER_PATH), "{label}");
    }
}

/// Edits that race each other, or race a deploy, never lose one another.
#[tokio::test]
async fn racing_writers_do_not_lose_each_other() {
    let _lock = common::db::acquire_test_lock().await;
    for (pool, backend) in happyview::test_support::test_pools().await {
        let label = format!("{backend:?}");
        happyview::db::migrate(&pool, backend).await;
        let app = app(pool, backend, None).await;
        seed(&app).await;

        let thing = lexicon(THING, "one").to_string();
        let other = lexicon(OTHER, "one").to_string();
        let v1 = bundle(&[
            ("happyview.toml", TOML.as_bytes()),
            (THING_PATH, thing.as_bytes()),
            (OTHER_PATH, other.as_bytes()),
        ]);
        assert_eq!(app.deploy("", v1.clone()).await.status, 200, "{label}");

        let (a, b) = tokio::join!(
            app.upload(json!({"lexicon_json": lexicon(THING, "a"), "indexed": false})),
            app.upload(json!({"lexicon_json": lexicon(OTHER, "b"), "indexed": false})),
        );
        assert_eq!(a.status, 200, "{label}: {}", a.body);
        assert_eq!(b.status, 200, "{label}: {}", b.body);
        assert!(
            !served_indexed(&app, THING),
            "{label}: the first edit was lost"
        );
        assert!(
            !served_indexed(&app, OTHER),
            "{label}: the second edit was lost"
        );
        let (_, files) = app.current_files().await;
        let toml = String::from_utf8(files["happyview.toml"].clone()).unwrap();
        assert!(
            toml.contains("[lexicons.\"com.example.other\"]"),
            "{label}: {toml}"
        );
        let drift = app.project().await["drift"].as_array().unwrap().len();
        assert_eq!(drift, 4, "{label}: both edits' places are drift");

        // An edit racing a deploy of the old files: the deploy either lands
        // first and the edit goes on top, or is refused for the edit.
        let (edit, deploy) = tokio::join!(
            app.upload(json!({"lexicon_json": lexicon(THING, "c"), "indexed": true})),
            app.deploy("", v1.clone()),
        );
        assert_eq!(edit.status, 200, "{label}: {}", edit.body);
        assert!(
            deploy.status == 200 || deploy.status == 409,
            "{label}: {}",
            deploy.body
        );
        let served = app.state.lexicons.get(THING).await.unwrap();
        assert_eq!(
            served.raw["defs"]["main"]["description"], "c",
            "{label}: the edit was lost to the deploy"
        );
    }
}

/// An instance serving `HAPPYVIEW_PROJECT` keeps its files as the only way
/// to change what they define.
#[tokio::test]
async fn a_project_on_disk_stays_locked() {
    let _lock = common::db::acquire_test_lock().await;
    let (pool, backend) = happyview::test_support::test_pools()
        .await
        .into_iter()
        .next()
        .unwrap();
    happyview::db::migrate(&pool, backend).await;
    let root = tempfile::tempdir().unwrap();
    let app = app(pool, backend, Some(root.path().to_path_buf())).await;
    seed(&app).await;
    let mut snap = common::project::snapshot();
    common::project::add_lexicon(&mut snap, lexicon(THING, "one"), THING_PATH);
    app.state.project.store(std::sync::Arc::new(snap));

    let reply = app
        .upload(json!({"lexicon_json": lexicon(THING, "two")}))
        .await;
    assert_eq!(reply.status, 409, "{}", reply.body);
    let message = reply.body["error"].as_str().unwrap_or_default();
    assert!(message.contains("HAPPYVIEW_PROJECT"), "{message}");
    assert!(message.contains(THING_PATH), "{message}");
}

async fn deploy_base(app: &App, toml: &str) -> Vec<u8> {
    let thing = lexicon(THING, "one").to_string();
    let other = lexicon(OTHER, "one").to_string();
    let v1 = bundle(&[
        ("happyview.toml", toml.as_bytes()),
        (THING_PATH, thing.as_bytes()),
        (OTHER_PATH, other.as_bytes()),
    ]);
    let reply = app.deploy("", v1.clone()).await;
    assert_eq!(reply.status, 200, "{}", reply.body);
    v1
}

/// `token_cost`: left out keeps the project's, `null` removes it, and a
/// negative one is refused.
#[tokio::test]
async fn a_token_cost_is_kept_removed_or_refused() {
    let _lock = common::db::acquire_test_lock().await;
    for (pool, backend) in happyview::test_support::test_pools().await {
        let label = format!("{backend:?}");
        happyview::db::migrate(&pool, backend).await;
        let app = app(pool, backend, None).await;
        seed(&app).await;
        deploy_base(&app, "[lexicons.\"com.example.thing\"]\ntoken_cost = 3\n").await;
        let cost = |app: &App| app.state.project.load().lexicons[THING].parsed.token_cost;
        assert_eq!(cost(&app), Some(3), "{label}");

        let reply = app
            .upload(json!({"lexicon_json": lexicon(THING, "two")}))
            .await;
        assert_eq!(reply.status, 200, "{label}: {}", reply.body);
        assert_eq!(
            cost(&app),
            Some(3),
            "{label}: a missing token_cost changed it"
        );

        let reply = app
            .upload(json!({"lexicon_json": lexicon(THING, "two"), "token_cost": -1}))
            .await;
        assert_eq!(reply.status, 400, "{label}: {}", reply.body);

        let reply = app
            .upload(json!({"lexicon_json": lexicon(THING, "two"), "token_cost": null}))
            .await;
        assert_eq!(reply.status, 200, "{label}: {}", reply.body);
        assert_eq!(cost(&app), None, "{label}: null did not remove it");
        let (_, files) = app.current_files().await;
        let toml = String::from_utf8(files["happyview.toml"].clone()).unwrap();
        assert!(!toml.contains("token_cost"), "{label}: {toml}");
    }
}

/// An edit that would start a backfill the project declares needs
/// `backfills:create`, whether it turns `backfill` on or indexes a lexicon
/// that already asks for one.
#[tokio::test]
async fn an_edit_that_starts_a_backfill_needs_the_permission() {
    let _lock = common::db::acquire_test_lock().await;
    for (pool, backend) in happyview::test_support::test_pools().await {
        let label = format!("{backend:?}");
        happyview::db::migrate(&pool, backend).await;
        let app = app(pool, backend, None).await;
        seed(&app).await;
        // Collections never backfilled before on this database, so a rerun
        // against the same Postgres still has backfills to start.
        let run = format!("x{}", uuid::Uuid::new_v4().simple());
        let fresh = format!("com.example.{run}");
        let waiting = format!("com.example.{run}w");
        let path = |id: &str| format!("src/lexicons/{}.json", id.replace('.', "/"));
        let toml = format!("[lexicons.\"{waiting}\"]\nbackfill = true\nindexed = false\n");
        let fresh_doc = lexicon(&fresh, "one").to_string();
        let waiting_doc = lexicon(&waiting, "one").to_string();
        let reply = app
            .deploy(
                "",
                bundle(&[
                    ("happyview.toml", toml.as_bytes()),
                    (&path(&fresh), fresh_doc.as_bytes()),
                    (&path(&waiting), waiting_doc.as_bytes()),
                ]),
            )
            .await;
        assert_eq!(reply.status, 200, "{label}: {}", reply.body);

        let upload_as = |did: &'static str, body: Value| {
            let app = &app;
            async move {
                app.send_as(
                    did,
                    Method::POST,
                    "/admin/lexicons",
                    Some(("application/json", body.to_string().into_bytes())),
                )
                .await
            }
        };

        let reply = upload_as(
            LIMITED.1,
            json!({"lexicon_json": lexicon(&fresh, "one"), "backfill": true}),
        )
        .await;
        assert_eq!(reply.status, 403, "{label}: {}", reply.body);
        let reply = upload_as(
            LIMITED.1,
            json!({"lexicon_json": lexicon(&waiting, "one"), "indexed": true}),
        )
        .await;
        assert_eq!(reply.status, 403, "{label}: {}", reply.body);
        assert_eq!(
            app.project().await["origin"],
            "hpy",
            "{label}: a refused edit landed"
        );

        // A change that starts nothing is the limited operator's to make.
        let reply = upload_as(LIMITED.1, json!({"lexicon_json": lexicon(&fresh, "two")})).await;
        assert_eq!(reply.status, 200, "{label}: {}", reply.body);

        let reply = upload_as(
            ADMIN.1,
            json!({"lexicon_json": lexicon(&waiting, "one"), "indexed": true}),
        )
        .await;
        assert_eq!(reply.status, 200, "{label}: {}", reply.body);
        assert_eq!(
            reply.body["project"]["backfills"],
            json!([waiting]),
            "{label}: {}",
            reply.body
        );
    }
}

/// Another process stored a newer revision than the one this one serves: an
/// edit here starts from that revision and keeps it.
#[tokio::test]
async fn an_edit_builds_on_a_revision_another_process_stored() {
    use happyview::project::deploy::store;
    let _lock = common::db::acquire_test_lock().await;
    for (pool, backend) in happyview::test_support::test_pools().await {
        let label = format!("{backend:?}");
        happyview::db::migrate(&pool, backend).await;
        let app = app(pool, backend, None).await;
        seed(&app).await;
        deploy_base(&app, TOML).await;

        // The other process's edit, straight to the table.
        let (_, mut files) = app.current_files().await;
        files.insert(
            OTHER_PATH.to_string(),
            lexicon(OTHER, "theirs").to_string().into_bytes(),
        );
        // And turned indexing off, which this process's snapshot still shows
        // as on: an edit judged against it would think turning it on again
        // changes nothing.
        files.insert(
            "happyview.toml".to_string(),
            TOML.replace("indexed = true", "indexed = false")
                .into_bytes(),
        );
        let packed = happyview::project::deploy::bundle::pack(&files);
        let current = store::current(&app.state.db, backend)
            .await
            .unwrap()
            .unwrap();
        store::save(
            &app.state.db,
            backend,
            store::NewDeployment {
                sha256: &sha256(&packed),
                bundle: &packed,
                deployed_by: "did:plc:elsewhere",
                origin: store::Origin::Dashboard,
                edited: &[],
                plugins: None,
                parent: Some(current.id),
            },
        )
        .await
        .unwrap();

        let reply = app
            .upload(json!({"lexicon_json": lexicon(THING, "mine"), "indexed": true}))
            .await;
        assert_eq!(reply.status, 200, "{label}: {}", reply.body);
        let (_, files) = app.current_files().await;
        let read = |p: &str| serde_json::from_slice::<Value>(&files[p]).unwrap();
        assert_eq!(
            read(OTHER_PATH)["defs"]["main"]["description"],
            "theirs",
            "{label}"
        );
        assert_eq!(
            read(THING_PATH)["defs"]["main"]["description"],
            "mine",
            "{label}"
        );
        let served = app.state.lexicons.get(OTHER).await.unwrap();
        assert_eq!(
            served.raw["defs"]["main"]["description"], "theirs",
            "{label}"
        );
    }
}
