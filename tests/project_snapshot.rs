//! A project built from files and served through the real router.
//!
//! The `interpreter_echo` fixture claims `.echo` files and echoes its whole
//! `execute` input back, so a response shows which file answered and what
//! the host handed it. The real Lua plugin, when `HAPPYVIEW_LUA_PLUGIN`
//! names it, shows that a real interpreter's verdicts reach the build.

mod common;

use std::path::Path;

use axum::body::Body;
use axum::http::{Request, StatusCode};
use http_body_util::BodyExt;
use serde_json::Value;
use tower::ServiceExt;

use common::app::TestApp;
use common::echo_interpreter;
use happyview::project::{BuildOptions, build_snapshot, install};

const BASIC: &str = "tests/fixtures/projects/basic";

macro_rules! require_fixture {
    () => {
        if !echo_interpreter::is_built() {
            happyview::test_support::unavailable(echo_interpreter::BUILD);
            return;
        }
    };
}

async fn json_body(resp: axum::response::Response) -> Value {
    let body = resp.into_body().collect().await.unwrap().to_bytes();
    serde_json::from_slice(&body).unwrap()
}

#[tokio::test]
async fn a_project_query_is_served_by_its_file_with_its_overrides() {
    common::require_db!();
    require_fixture!();
    let app = TestApp::new().await;
    app.state
        .plugin_registry
        .register(echo_interpreter::plugin_with_extensions("echo", &["echo"]))
        .await;

    let report = build_snapshot(&app.state, Path::new(BASIC), BuildOptions::default())
        .await
        .unwrap_or_else(|d| {
            panic!(
                "{}",
                d.iter()
                    .map(ToString::to_string)
                    .collect::<Vec<_>>()
                    .join("\n")
            )
        });
    install(&app.state, report.snapshot).await;

    let resp = app
        .router
        .clone()
        .oneshot(
            Request::builder()
                .uri("/xrpc/com.example.project.getThing")
                .header("x-client-key", "hvc_test")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let sent = json_body(resp).await;
    assert_eq!(
        echo_interpreter::script_text(&sent),
        std::fs::read_to_string(format!(
            "{BASIC}/src/lexicons/com/example/project/getThing.echo"
        ))
        .unwrap()
    );
    assert_eq!(
        sent["context"]["trigger"],
        "xrpc.query:com.example.project.getThing"
    );
    // A query's script names its collection; nothing supplies one.
    assert!(sent["context"]["collection"].is_null(), "{sent}");

    assert!(
        app.state
            .lexicons
            .get_space_declaration("com.example.project.space")
            .await
            .is_some()
    );
}

/// The real interpreter's verdicts: a handler builds, a syntax error comes
/// back with its file and line, and a module with no `handle` is stored.
#[tokio::test]
async fn a_lua_project_builds_through_the_real_interpreter() {
    let Some(dir) = common::lua_plugin::plugin_dir() else {
        return;
    };
    let state =
        happyview::test_support::test_state_with_pool(happyview::test_support::memory_pool().await);
    state
        .plugin_registry
        .install(
            happyview::plugin::loader::load_from_file(&dir)
                .await
                .unwrap(),
        )
        .await
        .unwrap();

    let root = tempfile::tempdir().unwrap();
    let write = |rel: &str, contents: &str| {
        let path = root.path().join(rel);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, contents).unwrap();
    };
    write(
        "src/lexicons/com/example/getThing.json",
        r#"{"lexicon":1,"id":"com.example.getThing","defs":{"main":{"type":"query"}}}"#,
    );
    write(
        "src/lexicons/com/example/getThing.lua",
        "-- Answers a thing.\nfunction handle(input, ctx)\n  return { ok = true }\nend\n",
    );
    write("src/lib/format.lua", "local M = {}\nreturn M\n");

    let report = build_snapshot(&state, root.path(), BuildOptions::default())
        .await
        .unwrap();
    assert_eq!(
        report.snapshot.scripts["xrpc.query:com.example.getThing"]
            .description
            .as_deref(),
        Some("Answers a thing.")
    );
    assert!(report.snapshot.modules.contains_key("src/lib/format.lua"));

    write(
        "src/lexicons/com/example/getThing.lua",
        "function handle(input, ctx)\n  return {\nend\n",
    );
    let errors = build_snapshot(&state, root.path(), BuildOptions::default())
        .await
        .err()
        .unwrap();
    assert_eq!(errors.len(), 1, "{errors:?}");
    assert_eq!(
        errors[0].path,
        Path::new("src/lexicons/com/example/getThing.lua")
    );
    assert!(
        errors[0].line.is_some(),
        "the interpreter names a line: {}",
        errors[0]
    );

    write(
        "src/lexicons/com/example/getThing.lua",
        "function handle()\n  return db.get(params.uri)\nend\n",
    );
    let errors = build_snapshot(&state, root.path(), BuildOptions::default())
        .await
        .err()
        .unwrap();
    assert!(
        errors[0].message.contains("removed globals: db, params"),
        "{}",
        errors[0]
    );
}

async fn post_admin(app: &TestApp, uri: &str, body: &Value) -> axum::response::Response {
    let cookie = app.admin_cookie();
    app.router
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri(uri)
                .header(cookie.0, cookie.1)
                .header("content-type", "application/json")
                .body(Body::from(serde_json::to_vec(body).unwrap()))
                .unwrap(),
        )
        .await
        .unwrap()
}

/// A dashboard lexicon and a dashboard script the project overrides are
/// reported, and kept.
#[tokio::test]
async fn boot_reports_what_the_project_shadows() {
    common::require_db!();
    require_fixture!();
    let app = TestApp::new().await;
    app.state
        .plugin_registry
        .register(echo_interpreter::plugin_with_extensions("lua", &["lua"]))
        .await;

    let lexicon = serde_json::json!({
        "lexicon": 1,
        "id": "com.example.project.thing",
        "defs": {"main": {"type": "record", "key": "tid", "record": {"type": "object", "properties": {}}}}
    });
    let resp = post_admin(
        &app,
        "/admin/lexicons",
        &serde_json::json!({"lexicon_json": lexicon}),
    )
    .await;
    assert!(resp.status().is_success(), "{}", resp.status());

    let body = "function handle(input, ctx)\n  return input\nend\n";
    let resp = post_admin(
        &app,
        "/admin/scripts",
        &serde_json::json!({
            "id": "record.index:com.example.project.thing",
            "script_type": "lua",
            "body": body,
        }),
    )
    .await;
    let status = resp.status();
    assert!(status.is_success(), "{status}: {}", json_body(resp).await);

    let root = tempfile::tempdir().unwrap();
    let write = |rel: &str, contents: &str| {
        let path = root.path().join(rel);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, contents).unwrap();
    };
    write(
        "src/lexicons/com/example/project/thing.json",
        &lexicon.to_string(),
    );
    write("src/lexicons/com/example/project/thing.index.lua", body);

    let installed = happyview::project::boot::build_and_install(&app.state, root.path())
        .await
        .unwrap_or_else(|d| {
            panic!(
                "{}",
                d.iter()
                    .map(ToString::to_string)
                    .collect::<Vec<_>>()
                    .join("\n")
            )
        });
    let shown: Vec<String> = installed.warnings.iter().map(ToString::to_string).collect();
    assert_eq!(
        shown,
        [
            "src/lexicons/com/example/project/thing.index.lua: warning: overrides the dashboard \
             script record.index:com.example.project.thing, which answers again if this file is \
             removed",
            "src/lexicons/com/example/project/thing.json: warning: overrides the dashboard lexicon \
             com.example.project.thing, which answers again if this file is removed",
        ]
    );
}

#[tokio::test]
async fn a_declared_backfill_starts_once() {
    common::require_db!();
    let app = TestApp::new().await;
    let root = tempfile::tempdir().unwrap();
    let write = |rel: &str, contents: &str| {
        let path = root.path().join(rel);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, contents).unwrap();
    };
    write(
        "happyview.toml",
        "[lexicons.\"com.example.project.thing\"]\nbackfill = true\n",
    );
    write(
        "src/lexicons/com/example/project/thing.json",
        r#"{"lexicon":1,"id":"com.example.project.thing","defs":{"main":{"type":"record","key":"tid","record":{"type":"object","properties":{}}}}}"#,
    );
    write(
        "src/lexicons/com/example/project/other.json",
        r#"{"lexicon":1,"id":"com.example.project.other","defs":{"main":{"type":"record","key":"tid","record":{"type":"object","properties":{}}}}}"#,
    );
    happyview::project::boot::build_and_install(&app.state, root.path())
        .await
        .unwrap();

    let started = happyview::project::boot::start_declared_backfills(&app.state).await;
    assert_eq!(started, ["com.example.project.thing"]);
    let (jobs,): (i64,) = happyview::db::query_as(&happyview::db::adapt_sql(
        "SELECT COUNT(*) FROM happyview_backfill_jobs WHERE collection = ?",
        app.state.db_backend,
    ))
    .bind("com.example.project.thing")
    .fetch_one(&app.state.db)
    .await
    .unwrap();
    assert_eq!(jobs, 1);

    // The next boot finds the job and starts nothing.
    assert!(
        happyview::project::boot::start_declared_backfills(&app.state)
            .await
            .is_empty()
    );
}

#[tokio::test]
async fn an_unindexed_lexicon_declaring_a_backfill_starts_none() {
    common::require_db!();
    let app = TestApp::new().await;
    let root = tempfile::tempdir().unwrap();
    let write = |rel: &str, contents: &str| {
        let path = root.path().join(rel);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, contents).unwrap();
    };
    write(
        "happyview.toml",
        "[lexicons.\"com.example.project.quiet\"]\nbackfill = true\nindexed = false\n",
    );
    write(
        "src/lexicons/com/example/project/quiet.json",
        r#"{"lexicon":1,"id":"com.example.project.quiet","defs":{"main":{"type":"record","key":"tid","record":{"type":"object","properties":{}}}}}"#,
    );
    happyview::project::boot::build_and_install(&app.state, root.path())
        .await
        .unwrap();

    assert!(!app.state.lexicons.is_indexed("com.example.project.quiet"));
    assert!(
        happyview::project::boot::start_declared_backfills(&app.state)
            .await
            .is_empty()
    );
    let (jobs,): (i64,) = happyview::db::query_as(&happyview::db::adapt_sql(
        "SELECT COUNT(*) FROM happyview_backfill_jobs WHERE collection = ?",
        app.state.db_backend,
    ))
    .bind("com.example.project.quiet")
    .fetch_one(&app.state.db)
    .await
    .unwrap();
    assert_eq!(jobs, 0);
}

#[tokio::test]
async fn a_backfill_of_named_accounts_does_not_stand_in_for_the_declared_one() {
    common::require_db!();
    let app = TestApp::new().await;
    let root = tempfile::tempdir().unwrap();
    let write = |rel: &str, contents: &str| {
        let path = root.path().join(rel);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, contents).unwrap();
    };
    write(
        "happyview.toml",
        "[lexicons.\"com.example.project.named\"]\nbackfill = true\n",
    );
    write(
        "src/lexicons/com/example/project/named.json",
        r#"{"lexicon":1,"id":"com.example.project.named","defs":{"main":{"type":"record","key":"tid","record":{"type":"object","properties":{}}}}}"#,
    );
    happyview::project::boot::build_and_install(&app.state, root.path())
        .await
        .unwrap();
    happyview::db::query(&happyview::db::adapt_sql(
        "INSERT INTO happyview_backfill_jobs (id, collection, did, scope, status, created_at) \
         VALUES (?, ?, ?, 'dids', 'completed', ?)",
        app.state.db_backend,
    ))
    .bind("named-accounts-job")
    .bind("com.example.project.named")
    .bind("did:plc:someone")
    .bind(happyview::db::now_rfc3339())
    .execute(&app.state.db)
    .await
    .unwrap();

    let started = happyview::project::boot::start_declared_backfills(&app.state).await;
    assert_eq!(started, ["com.example.project.named"]);
}

async fn seed_network(app: &TestApp, nsid: &str, kind: &str) {
    let main = if kind == "query" {
        serde_json::json!({"type": "query", "output": {"encoding": "application/json"}})
    } else {
        serde_json::json!({"type": "procedure", "input": {"encoding": "application/json"}})
    };
    let doc = serde_json::json!({"lexicon": 1, "id": nsid, "defs": {"main": main}});
    let now = chrono::Utc::now().to_rfc3339();
    happyview::db::query(&happyview::db::adapt_sql(
        "INSERT INTO happyview_lexicons (id, lexicon_json, backfill, source, authority_did, last_fetched_at, created_at) \
         VALUES (?, ?, 0, 'network', 'did:plc:authority', ?, ?)",
        app.state.db_backend,
    ))
    .bind(nsid)
    .bind(doc.to_string())
    .bind(&now)
    .bind(&now)
    .execute(&app.state.db)
    .await
    .unwrap();
}

#[tokio::test]
async fn a_declared_network_query_is_served_by_the_script_its_path_names() {
    common::require_db!();
    require_fixture!();
    let app = TestApp::new().await;
    app.state
        .plugin_registry
        .register(echo_interpreter::plugin_with_extensions("echo", &["echo"]))
        .await;
    seed_network(&app, "org.other.getStuff", "query").await;
    seed_network(&app, "org.other.putStuff", "procedure").await;
    app.state
        .lexicons
        .load_from_db(&app.state.db)
        .await
        .unwrap();

    let root = tempfile::tempdir().unwrap();
    let write = |rel: &str, contents: &str| {
        let path = root.path().join(rel);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, contents).unwrap();
    };
    write(
        "happyview.toml",
        "[network_lexicons]\ninclude = [\"org.other.getStuff\", \"org.other.putStuff\"]\n",
    );
    write("src/lexicons/org/other/getStuff.query.echo", "stuff");
    let report = build_snapshot(&app.state, root.path(), BuildOptions::default())
        .await
        .unwrap_or_else(|d| panic!("{d:?}"));
    install(&app.state, report.snapshot).await;

    let resp = app
        .router
        .clone()
        .oneshot(
            Request::builder()
                .uri("/xrpc/org.other.getStuff")
                .header("x-client-key", "hvc_test")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let sent = json_body(resp).await;
    assert_eq!(echo_interpreter::script_text(&sent), "stuff");
    assert_eq!(sent["context"]["trigger"], "xrpc.query:org.other.getStuff");

    // The fetched lexicon is a procedure, so a query script for it is refused.
    write("src/lexicons/org/other/putStuff.query.echo", "wrong");
    let errors = build_snapshot(&app.state, root.path(), BuildOptions::default())
        .await
        .err()
        .expect("a kind the network lexicon contradicts");
    assert!(
        errors.iter().any(|d| d
            .to_string()
            .contains("org.other.putStuff is a procedure lexicon on this instance")),
        "{errors:?}"
    );
}

fn writer(root: &Path) -> impl Fn(&str, &str) + '_ {
    move |rel: &str, contents: &str| {
        let path = root.join(rel);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, contents).unwrap();
    }
}

async fn echo_app() -> TestApp {
    let app = TestApp::new().await;
    app.state
        .plugin_registry
        .register(echo_interpreter::plugin_with_extensions("echo", &["echo"]))
        .await;
    app
}

async fn get(app: &TestApp, nsid: &str) -> StatusCode {
    app.router
        .clone()
        .oneshot(
            Request::builder()
                .uri(format!("/xrpc/{nsid}"))
                .header("x-client-key", "hvc_test")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap()
        .status()
}

fn shown(diagnostics: &[happyview::project::Diagnostic]) -> String {
    diagnostics
        .iter()
        .map(ToString::to_string)
        .collect::<Vec<_>>()
        .join("\n")
}

#[tokio::test]
async fn a_script_deployed_before_its_network_lexicon_serves_once_it_arrives() {
    common::require_db!();
    require_fixture!();
    let app = echo_app().await;
    let root = tempfile::tempdir().unwrap();
    let write = writer(root.path());
    write(
        "happyview.toml",
        "[network_lexicons]\ninclude = [\"org.other.getStuff\"]\n",
    );
    write("src/lexicons/org/other/getStuff.query.echo", "stuff");
    let report = build_snapshot(&app.state, root.path(), BuildOptions::default())
        .await
        .unwrap_or_else(|d| panic!("{}", shown(&d)));
    install(&app.state, report.snapshot).await;
    assert_ne!(get(&app, "org.other.getStuff").await, StatusCode::OK);

    seed_network(&app, "org.other.getStuff", "query").await;
    app.state
        .lexicons
        .load_from_db(&app.state.db)
        .await
        .unwrap();
    assert_eq!(get(&app, "org.other.getStuff").await, StatusCode::OK);
}

#[tokio::test]
async fn the_boot_build_keeps_a_mismatched_or_broken_network_script_as_a_module() {
    common::require_db!();
    require_fixture!();
    let app = echo_app().await;
    seed_network(&app, "org.other.putStuff", "procedure").await;
    app.state
        .lexicons
        .load_from_db(&app.state.db)
        .await
        .unwrap();
    let root = tempfile::tempdir().unwrap();
    let write = writer(root.path());
    write(
        "happyview.toml",
        "[network_lexicons]\ninclude = [\"org.other.getStuff\", \"org.other.putStuff\"]\n",
    );
    // A procedure on the instance, named for a query.
    write("src/lexicons/org/other/putStuff.query.echo", "wrong kind");
    let installed = happyview::project::boot::build_and_install(&app.state, root.path())
        .await
        .unwrap_or_else(|d| panic!("{}", shown(&d)));
    let warnings = shown(&installed.warnings);
    assert!(
        warnings.contains("org.other.putStuff is a procedure lexicon on this instance")
            && warnings.contains("it runs as a module until it's renamed"),
        "{warnings}"
    );
    let served = app.state.project.load();
    assert!(!served.scripts.contains_key("xrpc.query:org.other.putStuff"));
    assert!(
        served
            .modules
            .contains_key("src/lexicons/org/other/putStuff.query.echo")
    );

    // A module from before the NSID named a script has no `handle`.
    std::fs::remove_file(
        root.path()
            .join("src/lexicons/org/other/putStuff.query.echo"),
    )
    .unwrap();
    write(
        "src/lexicons/org/other/getStuff.query.echo",
        "no-handle, a module",
    );
    let errors = build_snapshot(&app.state, root.path(), BuildOptions::default())
        .await
        .err()
        .expect("a deploy refuses a script without a handle");
    assert!(!errors.is_empty());
    let installed = happyview::project::boot::build_and_install(&app.state, root.path())
        .await
        .unwrap_or_else(|d| panic!("{}", shown(&d)));
    let warnings = shown(&installed.warnings);
    assert!(
        warnings.contains("src/lexicons/org/other/getStuff.query.echo did not build as scripts"),
        "{warnings}"
    );
    let served = app.state.project.load();
    assert!(!served.scripts.contains_key("xrpc.query:org.other.getStuff"));
    assert!(
        served
            .modules
            .contains_key("src/lexicons/org/other/getStuff.query.echo")
    );
}

#[tokio::test]
async fn declaring_a_network_lexicon_turns_its_module_into_a_script_and_says_so() {
    common::require_db!();
    require_fixture!();
    let app = echo_app().await;
    let root = tempfile::tempdir().unwrap();
    let write = writer(root.path());
    write("happyview.toml", "");
    write("src/lexicons/org/other/getStuff.query.echo", "stuff");
    let report = build_snapshot(&app.state, root.path(), BuildOptions::default())
        .await
        .unwrap_or_else(|d| panic!("{}", shown(&d)));
    assert!(
        shown(&report.warnings).contains(
            "is a module; declare org.other.getStuff in [network_lexicons] include to make it a script"
        ),
        "{}",
        shown(&report.warnings)
    );
    install(&app.state, report.snapshot).await;

    write(
        "happyview.toml",
        "[network_lexicons]\ninclude = [\"org.other.getStuff\"]\n",
    );
    let report = build_snapshot(&app.state, root.path(), BuildOptions::default())
        .await
        .unwrap_or_else(|d| panic!("{}", shown(&d)));
    assert!(
        shown(&report.warnings)
            .contains("was a module and now runs as the xrpc.query:org.other.getStuff script"),
        "{}",
        shown(&report.warnings)
    );
}

#[tokio::test]
async fn the_boot_build_demotes_every_network_script_when_the_named_ones_are_not_enough() {
    common::require_db!();
    require_fixture!();
    let app = echo_app().await;
    let root = tempfile::tempdir().unwrap();
    let write = writer(root.path());
    write(
        "happyview.toml",
        "[network_lexicons]\ninclude = [\"org.other.getStuff\", \"org.other.putStuff\"]\n",
    );
    // A module other files import, which the declaration turned into a
    // script: the error is on the importer, not on it.
    write("src/lexicons/org/other/putStuff.procedure.echo", "shared");
    write(
        "src/lib/use.echo",
        "import ../lexicons/org/other/putStuff.procedure",
    );
    let strict = happyview::project::boot::build_and_install_with(
        &app.state,
        root.path(),
        happyview::project::lexicons::Leniency::Strict,
    )
    .await;
    assert!(strict.is_err(), "a dev save refuses it");
    let installed = happyview::project::boot::build_and_install(&app.state, root.path())
        .await
        .unwrap_or_else(|d| panic!("{}", shown(&d)));
    assert!(
        shown(&installed.warnings)
            .contains("src/lexicons/org/other/putStuff.procedure.echo did not build as scripts"),
        "{}",
        shown(&installed.warnings)
    );

    // Mixed: one network script fails on its own, and once it's a module,
    // the other's importer fails, so only demoting both builds.
    write(
        "src/lexicons/org/other/getStuff.query.echo",
        "no-handle, a module",
    );
    let installed = happyview::project::boot::build_and_install(&app.state, root.path())
        .await
        .unwrap_or_else(|d| panic!("{}", shown(&d)));
    let warnings = shown(&installed.warnings);
    assert!(
        warnings.contains(
            "src/lexicons/org/other/getStuff.query.echo, src/lexicons/org/other/putStuff.procedure.echo did not build as scripts"
        ),
        "{warnings}"
    );
    let served = app.state.project.load();
    assert!(served.scripts.keys().all(|k| !k.starts_with("xrpc.")));
    for path in [
        "src/lexicons/org/other/getStuff.query.echo",
        "src/lexicons/org/other/putStuff.procedure.echo",
    ] {
        assert!(served.modules.contains_key(path), "{path}");
    }
}
