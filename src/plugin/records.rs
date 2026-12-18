//! Record scripts a library plugin runs for the record lexicons it ships.
//!
//! A plugin's script runs before the operator's own script for the
//! collection. Skip ends the chain, and a replaced body is what the next
//! script sees. The operator cannot edit a plugin's script: it is the
//! plugin's `handle_record` export.

use std::collections::HashSet;

use happyview_plugin_sdk::wire::{RecordAction, RecordDecision, RecordScriptEvent};
use serde_json::Value;

use crate::AppState;
use crate::event_log::{EventLog, Severity, log_event};
use crate::lua::scripts::{RecordEventPayload, RecordHookOutcome};
use crate::plugin::{PluginManifest, PluginType};

pub const EXPORT: &str = "handle_record";

/// Check a manifest's `record_scripts`: a library's, each a record lexicon
/// the manifest ships, none twice.
pub fn validate(manifest: &PluginManifest) -> Result<(), String> {
    if manifest.record_scripts.is_empty() {
        return Ok(());
    }
    if manifest.plugin_type != PluginType::Library {
        return Err(format!(
            "only a library plugin can run record scripts, and '{}' is {}",
            manifest.id,
            manifest.plugin_type.as_str()
        ));
    }
    let mut seen = HashSet::new();
    for collection in &manifest.record_scripts {
        if !seen.insert(collection.as_str()) {
            return Err(format!("'{collection}' is listed twice"));
        }
        let ships = manifest.lexicons.iter().any(|lexicon| {
            lexicon.get("id").and_then(Value::as_str) == Some(collection)
                && lexicon.pointer("/defs/main/type").and_then(Value::as_str) == Some("record")
        });
        if !ships {
            return Err(format!(
                "'{collection}' is not a record lexicon this plugin ships"
            ));
        }
    }
    Ok(())
}

/// Whether `wasm` exports [`EXPORT`] as a function.
pub fn exports_handler(wasm: &[u8]) -> Result<bool, String> {
    use wasmparser::{ExternalKind, Parser, Payload};
    for payload in Parser::new(0).parse_all(wasm) {
        let Payload::ExportSection(reader) = payload.map_err(|e| format!("invalid WASM: {e}"))?
        else {
            continue;
        };
        for export in reader {
            let export = export.map_err(|e| format!("invalid export section: {e}"))?;
            if export.name == EXPORT && export.kind == ExternalKind::Func {
                return Ok(true);
            }
        }
    }
    Ok(false)
}

/// A failed plugin script, by plugin id.
#[derive(Debug)]
pub struct Failed {
    pub plugin_id: String,
    pub error: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum OnFailure {
    PassOver,
    Stop,
}

/// Every plugin script for `payload`'s collection, in plugin id order.
/// `Proceed` when none ran or none changed anything. A failed script is
/// logged and passed over.
pub async fn run(state: &AppState, payload: RecordEventPayload<'_>) -> RecordHookOutcome {
    run_each(state, payload, OnFailure::PassOver)
        .await
        .unwrap_or(RecordHookOutcome::Proceed)
}

/// As [`run`], stopping at the first failed script.
pub async fn run_strict(
    state: &AppState,
    payload: RecordEventPayload<'_>,
) -> Result<RecordHookOutcome, Failed> {
    run_each(state, payload, OnFailure::Stop).await
}

async fn run_each(
    state: &AppState,
    payload: RecordEventPayload<'_>,
    on_failure: OnFailure,
) -> Result<RecordHookOutcome, Failed> {
    let Some(action) = action_of(payload.action) else {
        return Ok(RecordHookOutcome::Proceed);
    };
    let plugins = state.plugin_registry.record_scripts_for(payload.nsid).await;
    if plugins.is_empty() {
        return Ok(RecordHookOutcome::Proceed);
    }
    let executor = state.plugin_executor();
    let mut replaced: Option<Value> = None;
    for plugin in plugins {
        let event = RecordScriptEvent {
            action,
            uri: payload.uri.to_string(),
            did: payload.did.to_string(),
            collection: payload.nsid.to_string(),
            rkey: payload.rkey.to_string(),
            record: replaced.clone().or_else(|| payload.record.cloned()),
        };
        match executor.run_record_script(&plugin.info.id, &event).await {
            Ok(RecordDecision::Skip) => return Ok(RecordHookOutcome::Skip),
            Ok(RecordDecision::Replace { record }) if action != RecordAction::Delete => {
                replaced = Some(record);
            }
            Ok(_) => {}
            Err(e) => {
                let failed = Failed {
                    plugin_id: plugin.info.id.clone(),
                    error: e.to_string(),
                };
                if on_failure == OnFailure::Stop {
                    return Err(failed);
                }
                report(state, payload, &failed).await;
            }
        }
    }
    Ok(replaced.map_or(RecordHookOutcome::Proceed, RecordHookOutcome::Replace))
}

fn action_of(action: &str) -> Option<RecordAction> {
    match action {
        "create" => Some(RecordAction::Create),
        "update" => Some(RecordAction::Update),
        "delete" => Some(RecordAction::Delete),
        _ => None,
    }
}

async fn report(state: &AppState, payload: RecordEventPayload<'_>, failed: &Failed) {
    tracing::warn!(
        plugin = %failed.plugin_id,
        uri = %payload.uri,
        "plugin record script failed: {}",
        failed.error
    );
    log_event(
        &state.db,
        EventLog {
            event_type: "plugin.record_script_failed".to_string(),
            severity: Severity::Warn,
            actor_did: None,
            subject: Some(payload.uri.to_string()),
            detail: serde_json::json!({
                "plugin": failed.plugin_id,
                "collection": payload.nsid,
                "action": payload.action,
                "error": failed.error,
            }),
        },
        state.db_backend,
    )
    .await;
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::plugin::{LoadedPlugin, PluginSource, loader};
    use crate::test_support::{migrated_memory_pool, test_state_with_pool};

    const NSID: &str = "com.example.plugin.thing";
    const TARGET: &str = "wasm32-unknown-unknown";

    fn manifest(extra: serde_json::Value) -> PluginManifest {
        let mut m = serde_json::json!({
            "id": "p", "name": "p", "version": "1.0.0", "api_version": "2",
            "plugin_type": "library",
            "lexicons": [{
                "lexicon": 1, "id": NSID,
                "defs": {"main": {"type": "record", "key": "tid", "record": {"type": "object", "properties": {}}}},
            }, {
                "lexicon": 1, "id": "com.example.plugin.list",
                "defs": {"main": {"type": "query"}},
            }],
        });
        for (k, v) in extra.as_object().unwrap() {
            m[k] = v.clone();
        }
        serde_json::from_value(m).unwrap()
    }

    #[test]
    fn a_record_script_must_be_a_shipped_record_lexicon() {
        assert!(validate(&manifest(serde_json::json!({"record_scripts": [NSID]}))).is_ok());
        let err = validate(&manifest(
            serde_json::json!({"record_scripts": ["com.example.other"]}),
        ))
        .unwrap_err();
        assert!(
            err.contains("not a record lexicon this plugin ships"),
            "{err}"
        );
        let err = validate(&manifest(
            serde_json::json!({"record_scripts": ["com.example.plugin.list"]}),
        ))
        .unwrap_err();
        assert!(err.contains("not a record lexicon"), "{err}");
        let err = validate(&manifest(
            serde_json::json!({"record_scripts": [NSID, NSID]}),
        ))
        .unwrap_err();
        assert!(err.contains("listed twice"), "{err}");
    }

    #[test]
    fn only_a_library_runs_record_scripts() {
        let err = validate(&manifest(serde_json::json!({
            "plugin_type": "auth", "record_scripts": [NSID],
        })))
        .unwrap_err();
        assert!(err.contains("only a library plugin"), "{err}");
    }

    #[test]
    fn the_handler_export_is_found() {
        let with = wat::parse_str(
            r#"(module (func (export "handle_record") (param i32 i32) (result i64) i64.const 0))"#,
        )
        .unwrap();
        let without = wat::parse_str(r#"(module (memory (export "handle_record") 1))"#).unwrap();
        assert_eq!(exports_handler(&with), Ok(true));
        assert_eq!(exports_handler(&without), Ok(false));
    }

    /// A state with the records fixture installed and an echo interpreter
    /// for the operator's `lua` scripts, or `None` when a module is unbuilt.
    async fn state() -> Option<AppState> {
        let records = loader::built_fixture("sdk_records", TARGET)?;
        let echo = loader::built_fixture("interpreter_echo", TARGET)?;
        let state = test_state_with_pool(migrated_memory_pool().await);
        let plugin = loader::load_from_file(&records)
            .await
            .expect("the records fixture should load");
        state.plugin_registry.install(plugin).await.unwrap();
        let echo_manifest: PluginManifest = serde_json::from_value(serde_json::json!({
            "id": "echo", "name": "echo", "version": "1.0.0", "api_version": "2",
            "plugin_type": "interpreter", "language_id": "lua",
            "capabilities": ["library:call", "script:host"],
        }))
        .unwrap();
        let module = echo.join(format!("target/{TARGET}/release/interpreter_echo.wasm"));
        state
            .plugin_registry
            .register(LoadedPlugin {
                info: echo_manifest.clone().into(),
                source: PluginSource::File { path: echo },
                wasm_bytes: std::fs::read(module).unwrap(),
                manifest: Some(echo_manifest),
            })
            .await;
        Some(state)
    }

    async fn operator_script(state: &AppState, action: &str, body: &str) {
        state
            .scripts
            .put_manual(
                &state.db,
                state.db_backend,
                crate::catalog::ScriptWrite {
                    id: format!("record.{action}:{NSID}"),
                    script_type: "lua".to_string(),
                    body: body.to_string(),
                    description: None,
                },
            )
            .await
            .unwrap();
    }

    async fn hook(
        state: &AppState,
        action: &str,
        rkey: &str,
        record: Option<Value>,
    ) -> RecordHookOutcome {
        let uri = format!("at://did:plc:a/{NSID}/{rkey}");
        crate::lua::scripts::run_record_event_script(
            state,
            RecordEventPayload {
                nsid: NSID,
                action,
                uri: &uri,
                did: "did:plc:a",
                rkey,
                record: record.as_ref(),
            },
        )
        .await
    }

    #[tokio::test]
    async fn a_plugin_skip_ends_the_chain() {
        let Some(state) = state().await else { return };
        operator_script(&state, "create", "echo").await;
        let outcome = hook(
            &state,
            "create",
            "1",
            Some(serde_json::json!({"plugin": "skip"})),
        )
        .await;
        assert_eq!(outcome, RecordHookOutcome::Skip);
    }

    #[tokio::test]
    async fn the_operator_script_hears_the_plugins_body() {
        let Some(state) = state().await else { return };
        operator_script(&state, "create", "echo").await;
        let RecordHookOutcome::Replace(echoed) = hook(
            &state,
            "create",
            "1",
            Some(serde_json::json!({"plugin": "tag"})),
        )
        .await
        else {
            panic!("the echo script replaces the body with its input");
        };
        assert_eq!(echoed["input"]["record"]["tagged"], true);
    }

    #[tokio::test]
    async fn a_replaced_body_stands_when_the_operator_proceeds() {
        let Some(state) = state().await else { return };
        operator_script(&state, "create", "value:other").await;
        let outcome = hook(
            &state,
            "create",
            "1",
            Some(serde_json::json!({"plugin": "tag"})),
        )
        .await;
        assert_eq!(
            outcome,
            RecordHookOutcome::Replace(serde_json::json!({"plugin": "tag", "tagged": true}))
        );
    }

    #[tokio::test]
    async fn with_no_operator_script_the_plugins_body_is_stored() {
        let Some(state) = state().await else { return };
        let outcome = hook(
            &state,
            "update",
            "1",
            Some(serde_json::json!({"plugin": "tag"})),
        )
        .await;
        assert_eq!(
            outcome,
            RecordHookOutcome::Replace(serde_json::json!({"plugin": "tag", "tagged": true}))
        );
        let outcome = hook(&state, "create", "1", Some(serde_json::json!({}))).await;
        assert_eq!(outcome, RecordHookOutcome::Proceed);
    }

    #[tokio::test]
    async fn a_plugin_skip_on_a_delete_keeps_the_record() {
        let Some(state) = state().await else { return };
        assert_eq!(
            hook(&state, "delete", "keep", None).await,
            RecordHookOutcome::Skip
        );
        assert_eq!(
            hook(&state, "delete", "go", None).await,
            RecordHookOutcome::Proceed
        );
    }

    #[tokio::test]
    async fn a_failed_plugin_script_is_passed_over_and_logged() {
        let Some(state) = state().await else { return };
        let outcome = hook(
            &state,
            "create",
            "1",
            Some(serde_json::json!({"plugin": "fail"})),
        )
        .await;
        assert_eq!(outcome, RecordHookOutcome::Proceed);
        let (logged,): (i64,) = crate::db::query_as(
            "SELECT COUNT(*) FROM happyview_event_logs WHERE event_type = 'plugin.record_script_failed'",
        )
        .fetch_one(&state.db)
        .await
        .unwrap();
        assert_eq!(logged, 1);

        let record = serde_json::json!({"plugin": "fail"});
        let strict = crate::lua::scripts::run_record_event_script_strict(
            &state,
            RecordEventPayload {
                nsid: NSID,
                action: "create",
                uri: "at://did:plc:a/com.example.plugin.thing/1",
                did: "did:plc:a",
                rkey: "1",
                record: Some(&record),
            },
        )
        .await;
        assert!(strict.unwrap_err().contains("sdk_records"));
    }

    #[tokio::test]
    async fn another_collection_is_not_heard() {
        let Some(state) = state().await else { return };
        let record = serde_json::json!({"plugin": "skip"});
        let outcome = crate::lua::scripts::run_record_event_script(
            &state,
            RecordEventPayload {
                nsid: "com.example.other",
                action: "create",
                uri: "at://did:plc:a/com.example.other/1",
                did: "did:plc:a",
                rkey: "1",
                record: Some(&record),
            },
        )
        .await;
        assert_eq!(outcome, RecordHookOutcome::Proceed);
    }
}
