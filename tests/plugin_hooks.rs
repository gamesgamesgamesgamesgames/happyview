//! Plugin-defined hooks, end to end: the SDK `http` fixture declares a hook
//! and calls it through `host::hook_call`, and the echo interpreter runs the
//! operator's script for it.

mod common;

use happyview::plugin::library::LibraryCallContext;
use happyview::plugin::{LoadedPlugin, PluginManifest, PluginSource};
use happyview::test_support::{migrated_memory_pool, test_state_with_pool};
use serde_json::{Value, json};

const FIXTURE: &str = "tests/fixtures/sdk_http/target/wasm32-unknown-unknown/release/sdk_http.wasm";

/// The `http` fixture declaring the hook `filter`, beside the echo
/// interpreter for `lua`.
async fn state() -> Option<happyview::AppState> {
    if !common::echo_interpreter::is_built() {
        eprintln!("skipping: {}", common::echo_interpreter::BUILD);
        return None;
    }
    let wasm_bytes = tokio::fs::read(FIXTURE)
        .await
        .expect("sdk_http fixture not built. Run: cargo build --manifest-path tests/fixtures/sdk_http/Cargo.toml --target wasm32-unknown-unknown --release");
    let manifest: PluginManifest = serde_json::from_value(json!({
        "id": "sdk_http", "name": "SDK HTTP fixture", "version": "1.0.0", "api_version": "2",
        "plugin_type": "library", "namespace": "http",
        "capabilities": ["network:request:unrestricted"],
        "hooks": [{ "name": "filter", "description": "(record) -> bool" }],
    }))
    .unwrap();
    let plugin = LoadedPlugin {
        info: manifest.clone().into(),
        source: PluginSource::File {
            path: "tests/fixtures/sdk_http".into(),
        },
        wasm_bytes,
        manifest: Some(manifest),
    };
    let state = test_state_with_pool(migrated_memory_pool().await);
    state.plugin_registry.install(plugin).await.unwrap();
    state
        .plugin_registry
        .register(common::echo_interpreter::plugin("lua"))
        .await;
    Some(state)
}

async fn call_hook(state: &happyview::AppState, name: &str, input: Value) -> Result<Value, String> {
    state
        .plugin_executor()
        .call_library(
            "sdk_http",
            "hook",
            &[json!(name), input],
            &LibraryCallContext {
                caller_did: Some("did:plc:caller".into()),
                ..Default::default()
            },
            0,
        )
        .await
        .map_err(|e| e.to_string())
}

#[tokio::test]
async fn an_unimplemented_hook_answers_so_and_an_implemented_one_runs_the_script() {
    let Some(state) = state().await else { return };

    let out = call_hook(&state, "filter", json!({"uri": "at://x"}))
        .await
        .unwrap();
    assert_eq!(out, json!({"implemented": false, "value": null}));

    state
        .scripts
        .put_manual(
            &state.db,
            state.db_backend,
            happyview::catalog::ScriptWrite {
                id: "hook:sdk_http/filter".to_string(),
                script_type: "lua".to_string(),
                body: "echo".to_string(),
                description: None,
            },
        )
        .await
        .unwrap();

    // The echo interpreter returns its whole execute input: the hook's input,
    // run under the hook contract, as the plugin's caller and with no session.
    let out = call_hook(&state, "filter", json!({"uri": "at://x"}))
        .await
        .unwrap();
    assert_eq!(out["implemented"], json!(true));
    let run = &out["value"];
    assert_eq!(run["kind"], json!("hook"));
    assert_eq!(run["input"], json!({"uri": "at://x"}));
    assert_eq!(run["context"]["trigger"], json!("hook:sdk_http/filter"));
    assert_eq!(run["context"]["caller_did"], json!("did:plc:caller"));
    assert_eq!(run["context"]["has_pds_auth"], json!(false));
}

#[tokio::test]
async fn a_hook_the_manifest_does_not_declare_is_refused() {
    let Some(state) = state().await else { return };
    let err = call_hook(&state, "undeclared", Value::Null)
        .await
        .unwrap_err();
    assert!(err.contains("not declared"), "{err}");
}

/// A library declaring `hooks`, with no module behind it: the endpoint reads
/// only what the manifest declares.
fn declaring(id: &str, hooks: &[&str]) -> LoadedPlugin {
    let hooks: Vec<Value> = hooks.iter().map(|h| json!({ "name": h })).collect();
    let manifest: PluginManifest = serde_json::from_value(json!({
        "id": id, "name": id, "version": "1.0.0", "api_version": "2",
        "plugin_type": "library", "hooks": hooks,
    }))
    .unwrap();
    LoadedPlugin {
        info: manifest.clone().into(),
        source: PluginSource::File {
            path: format!("/tmp/{id}").into(),
        },
        wasm_bytes: Vec::new(),
        manifest: Some(manifest),
    }
}

#[tokio::test]
#[serial_test::serial]
async fn hook_scripts_nothing_installed_calls_are_listed_as_derelict() {
    common::require_db!();
    let app = common::app::TestApp::new().await;
    app.state
        .plugin_registry
        .register(declaring("groups", &["declaration_filter"]))
        .await;
    for id in [
        "hook:groups/declaration_filter",
        "hook:groups/renamed",
        "hook:gone/filter",
    ] {
        app.state
            .scripts
            .put_manual(
                &app.state.db,
                app.state.db_backend,
                happyview::catalog::ScriptWrite {
                    id: id.to_string(),
                    script_type: "lua".to_string(),
                    body: "return true".to_string(),
                    description: None,
                },
            )
            .await
            .unwrap();
    }

    let (status, body) = app.get_json_status("/admin/scripts/derelict-hooks").await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(
        body,
        json!([
            { "trigger_id": "hook:gone/filter", "plugin_id": "gone", "hook": "filter",
              "reason": "plugin_not_installed" },
            { "trigger_id": "hook:groups/renamed", "plugin_id": "groups", "hook": "renamed",
              "reason": "hook_not_declared" },
        ])
    );
}
