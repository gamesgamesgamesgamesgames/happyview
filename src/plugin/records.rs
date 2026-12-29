//! Record scripts a library plugin runs before the operator's own script
//! for a collection.
//!
//! Which collections a plugin's script covers is typed: the record lexicons
//! it ships, a named set it does not ship, or every collection, each behind
//! its own capability. Skip ends the chain, and a replaced body is what the
//! next script sees. A script that keeps failing is dead-lettered and the
//! chain goes on without it, as an operator script's failure does. The
//! operator cannot edit a plugin's script: it is the plugin's
//! `handle_record` export.

use std::collections::{HashMap, HashSet};

use happyview_plugin_sdk::wire::{RecordAction, RecordDecision, RecordScriptEvent};
use serde_json::Value;

use crate::AppState;
use crate::catalog::{LexiconHolder, PluginOrigin};
use crate::lexicon::compat::{self, Change, Compatibility, LexiconMatch};
use crate::lua::scripts::{
    DeadLetterEntry, DeadLetterSource, RecordEventPayload, RecordHookOutcome,
};
use crate::plugin::capabilities::PluginCapability;
use crate::plugin::{PluginManifest, PluginType};

pub const EXPORT: &str = "handle_record";

/// The `record_scripts` entry that covers every collection.
pub const ANY: &str = "*";

/// Which collections one `record_scripts` entry covers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RecordScope {
    /// A record lexicon the plugin ships.
    Shipped(String),
    /// A collection the plugin does not ship. Its script runs once the
    /// operator has the lexicon installed, and not before.
    Named(String),
    /// Every collection.
    Any,
}

/// The lexicons a plugin ships that another source on this instance already
/// holds. Those stay where they are, so the plugin's script for one is a
/// named one, not a shipped one. One the plugin's own uninstall kept is taken
/// back. A declared lexicon tracked as a network row is another source's
/// unless this plugin's declaration first tracked it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct HeldElsewhere(HashMap<String, Held>);

/// How a held lexicon's copy here relates to the plugin's.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Held {
    /// The plugin uses the copy here.
    Shared(Compatibility),
    /// The plugin's copy can't be used here, for these changes.
    Elsewhere(Vec<Change>),
}

impl HeldElsewhere {
    pub fn of(state: &AppState, plugin: &PluginOrigin, manifest: Option<&PluginManifest>) -> Self {
        let shipped = manifest
            .into_iter()
            .flat_map(|m| m.lexicons.iter())
            .filter_map(|lexicon| Some((lexicon.get("id")?.as_str()?, lexicon)));
        let declares =
            |id: &str| manifest.is_some_and(|m| m.network_lexicons.iter().any(|n| n.nsid == id));
        let tracked_for_it =
            |id: &str| state.lexicons.declared_by(id).as_deref() == Some(plugin.plugin_id.as_str());
        let mut held = HashMap::new();
        for (id, lexicon) in shipped {
            if !state.lexicons.held_by_other_than(id, plugin, lexicon)
                || (declares(id) && tracked_for_it(id))
            {
                continue;
            }
            let Some(here) = state.lexicons.held_document(id) else {
                continue;
            };
            let network = state.lexicons.holder(id) == Some(LexiconHolder::Network);
            let entry = match compat::compare(&here, lexicon) {
                LexiconMatch::Compatible(Compatibility::Extends) if network => {
                    Held::Elsewhere(compat::changes(&here, lexicon))
                }
                LexiconMatch::Compatible(c) => Held::Shared(c),
                LexiconMatch::Incompatible(changes) => Held::Elsewhere(changes),
            };
            held.insert(id.to_string(), entry);
        }
        let declared_only = manifest.into_iter().flat_map(|m| {
            m.network_lexicons.iter().filter(|n| {
                !m.lexicons
                    .iter()
                    .any(|l| l.get("id").and_then(Value::as_str) == Some(&n.nsid))
            })
        });
        for declared in declared_only {
            let other = match state.lexicons.holder(&declared.nsid) {
                None => false,
                Some(LexiconHolder::Plugin { id }) => id != plugin.plugin_id,
                Some(LexiconHolder::Network) => !tracked_for_it(&declared.nsid),
                Some(_) => true,
            };
            if other {
                held.insert(declared.nsid.clone(), Held::Elsewhere(Vec::new()));
            }
        }
        Self(held)
    }

    /// Whether another source holds `id`, whatever its copy.
    pub fn contains(&self, id: &str) -> bool {
        self.0.contains_key(id)
    }

    pub fn get(&self, id: &str) -> Option<&Held> {
        self.0.get(id)
    }

    /// Whether the plugin's copy of `id` can't be used here.
    pub fn differs(&self, id: &str) -> bool {
        matches!(self.0.get(id), Some(Held::Elsewhere(_)))
    }

    /// What the plugin's copy of `id` changes from the one here, when it
    /// can't be used.
    pub fn changes(&self, id: &str) -> &[Change] {
        match self.0.get(id) {
            Some(Held::Elsewhere(changes)) => changes,
            _ => &[],
        }
    }
}

impl FromIterator<String> for HeldElsewhere {
    fn from_iter<I: IntoIterator<Item = String>>(iter: I) -> Self {
        Self(
            iter.into_iter()
                .map(|id| (id, Held::Elsewhere(Vec::new())))
                .collect(),
        )
    }
}

impl RecordScope {
    /// The entry `entry` of `manifest`'s `record_scripts`, typed, on an
    /// instance where `held` are another source's.
    pub fn of(manifest: &PluginManifest, entry: &str, held: &HeldElsewhere) -> Self {
        if entry == ANY {
            return Self::Any;
        }
        let ships = manifest
            .lexicons
            .iter()
            .any(|lexicon| lexicon.get("id").and_then(Value::as_str) == Some(entry))
            || manifest.network_lexicons.iter().any(|n| n.nsid == entry);
        if ships && !held.contains(entry) {
            Self::Shipped(entry.to_string())
        } else {
            Self::Named(entry.to_string())
        }
    }

    pub fn capability(&self) -> PluginCapability {
        match self {
            Self::Shipped(_) => PluginCapability::RecordScriptsShipped,
            Self::Named(_) => PluginCapability::RecordScriptsNamed,
            Self::Any => PluginCapability::RecordScriptsAny,
        }
    }

    /// The capability among `declared` this entry runs under. `named` reaches
    /// any collection by name, so it covers a shipped one too.
    pub fn capability_in(&self, declared: &[PluginCapability]) -> PluginCapability {
        let own = self.capability();
        match self {
            Self::Shipped(_)
                if !declared.contains(&own)
                    && declared.contains(&PluginCapability::RecordScriptsNamed) =>
            {
                PluginCapability::RecordScriptsNamed
            }
            _ => own,
        }
    }
}

/// Whether a `record_scripts` list covers `collection`.
pub fn covers(record_scripts: &[String], collection: &str) -> bool {
    record_scripts
        .iter()
        .any(|entry| entry == ANY || entry == collection)
}

/// Why a manifest's `record_scripts` can't be installed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RecordScriptsError {
    /// Wrong whatever this instance holds.
    Invalid(String),
    /// Entries for lexicons another source here holds, which need
    /// `record_scripts:named` the plugin doesn't declare.
    HeldElsewhere(Vec<String>),
}

impl std::fmt::Display for RecordScriptsError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Invalid(message) => f.write_str(message),
            Self::HeldElsewhere(entries) => {
                let quoted = entries
                    .iter()
                    .map(|e| format!("'{e}'"))
                    .collect::<Vec<_>>()
                    .join(", ");
                let (noun, needs, has) = if entries.len() == 1 {
                    ("entry", "needs", "has it")
                } else {
                    ("entries", "need", "has each")
                };
                write!(
                    f,
                    "record_scripts {noun} {quoted} {needs} the capability '{}', because this \
                     instance already {has} from another source",
                    PluginCapability::RecordScriptsNamed.as_str()
                )
            }
        }
    }
}

/// Check a manifest's `record_scripts`: a library's; each entry `*` alone,
/// or an NSID listed once; a shipped one a record lexicon; and each scope's
/// capability declared, on an instance where `held` are another source's.
pub fn validate(manifest: &PluginManifest, held: &HeldElsewhere) -> Result<(), RecordScriptsError> {
    validate_entries(manifest, held).map_err(RecordScriptsError::Invalid)?;
    let conflicts: Vec<String> = manifest
        .record_scripts
        .iter()
        .filter(|entry| held.contains(entry))
        .filter(|entry| {
            let needs =
                RecordScope::of(manifest, entry, held).capability_in(&manifest.capabilities);
            !manifest.capabilities.contains(&needs)
        })
        .cloned()
        .collect();
    if conflicts.is_empty() {
        Ok(())
    } else {
        Err(RecordScriptsError::HeldElsewhere(conflicts))
    }
}

fn validate_entries(manifest: &PluginManifest, held: &HeldElsewhere) -> Result<(), String> {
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
    let any = manifest.record_scripts.iter().any(|e| e == ANY);
    if any && manifest.record_scripts.len() > 1 {
        return Err(format!(
            "'{ANY}' covers every collection, so it must be the only record_scripts entry"
        ));
    }
    let mut seen = HashSet::new();
    for entry in &manifest.record_scripts {
        if !seen.insert(entry.as_str()) {
            return Err(format!("'{entry}' is listed twice"));
        }
        let scope = RecordScope::of(manifest, entry, held);
        match &scope {
            RecordScope::Any => {}
            RecordScope::Named(nsid) => {
                happyview_nsid::validate_nsid(nsid)
                    .map_err(|e| format!("'{nsid}' is not an NSID: {e}"))?;
            }
            RecordScope::Shipped(nsid) => {
                let shipped = manifest
                    .lexicons
                    .iter()
                    .find(|lexicon| lexicon.get("id").and_then(Value::as_str) == Some(nsid));
                let is_record = match shipped {
                    Some(lexicon) => {
                        lexicon.pointer("/defs/main/type").and_then(Value::as_str) == Some("record")
                    }
                    None => manifest.network_lexicons.iter().any(|n| n.nsid == *nsid),
                };
                if !is_record {
                    return Err(format!("'{nsid}' is shipped but not a record lexicon"));
                }
            }
        }
        let needs = scope.capability_in(&manifest.capabilities);
        if !manifest.capabilities.contains(&needs) && !held.contains(entry) {
            return Err(format!(
                "record_scripts entry '{entry}' needs the capability '{}'",
                needs.as_str()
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

impl std::fmt::Display for Failed {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "plugin '{}' record script failed: {}",
            self.plugin_id, self.error
        )
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum OnFailure {
    DeadLetter,
    Stop,
}

/// Every plugin script for `payload`'s collection, in plugin id order.
/// `Proceed` when none ran or none changed anything. A script that fails
/// every attempt is dead-lettered and the next one hears the body as it was.
pub async fn run(state: &AppState, payload: RecordEventPayload<'_>) -> RecordHookOutcome {
    let attempts = crate::lua::scripts::attempts(state);
    run_each(state, payload, None, attempts, OnFailure::DeadLetter)
        .await
        .unwrap_or(RecordHookOutcome::Proceed)
}

/// As [`run`], stopping at the first script that fails every attempt.
pub async fn run_strict(
    state: &AppState,
    payload: RecordEventPayload<'_>,
) -> Result<RecordHookOutcome, Failed> {
    let attempts = crate::lua::scripts::attempts(state);
    run_each(state, payload, None, attempts, OnFailure::Stop).await
}

/// A dead letter's retry: the scripts from `plugin_id`'s on, once each,
/// stopping at a failure. Refused when `plugin_id` no longer runs a script
/// for the collection.
pub async fn resume_from(
    state: &AppState,
    plugin_id: &str,
    payload: RecordEventPayload<'_>,
) -> Result<RecordHookOutcome, Failed> {
    let runs = state
        .plugin_registry
        .record_scripts_for(payload.nsid)
        .await
        .iter()
        .any(|p| p.info.id == plugin_id);
    if !runs {
        return Err(Failed {
            plugin_id: plugin_id.to_string(),
            error: format!(
                "the plugin no longer runs a record script for {}",
                payload.nsid
            ),
        });
    }
    run_each(state, payload, Some(plugin_id), 1, OnFailure::Stop).await
}

async fn run_each(
    state: &AppState,
    payload: RecordEventPayload<'_>,
    from: Option<&str>,
    attempts: u32,
    on_failure: OnFailure,
) -> Result<RecordHookOutcome, Failed> {
    let Some(action) = action_of(payload.action) else {
        return Ok(RecordHookOutcome::Proceed);
    };
    let plugins = state.plugin_registry.record_scripts_for(payload.nsid).await;
    let executor = state.plugin_executor();
    let mut replaced: Option<Value> = None;
    for plugin in plugins
        .iter()
        .filter(|p| from.is_none_or(|from| p.info.id.as_str() >= from))
    {
        let event = RecordScriptEvent {
            action,
            uri: payload.uri.to_string(),
            did: payload.did.to_string(),
            collection: payload.nsid.to_string(),
            rkey: payload.rkey.to_string(),
            record: replaced.clone().or_else(|| payload.record.cloned()),
        };
        let mut last_error = String::new();
        let mut decision = None;
        for attempt in 0..attempts {
            if attempt > 0 {
                tokio::time::sleep(std::time::Duration::from_secs(1 << (attempt - 1))).await;
            }
            match executor.run_record_script(&plugin.info.id, &event).await {
                Ok(d) => {
                    decision = Some(d);
                    break;
                }
                Err(e) => {
                    last_error = e.to_string();
                    tracing::warn!(
                        plugin = %plugin.info.id,
                        uri = %payload.uri,
                        attempt = attempt + 1,
                        "plugin record script attempt failed: {last_error}"
                    );
                }
            }
        }
        match decision {
            Some(RecordDecision::Skip) => return Ok(RecordHookOutcome::Skip),
            Some(RecordDecision::Replace { record }) if action != RecordAction::Delete => {
                replaced = Some(record);
            }
            Some(_) => {}
            None => {
                let failed = Failed {
                    plugin_id: plugin.info.id.clone(),
                    error: last_error,
                };
                if on_failure == OnFailure::Stop {
                    return Err(failed);
                }
                dead_letter(state, payload, &event, &failed, attempts).await;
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

/// Dead-letter a plugin's failed run with the body it was given, so a retry
/// resumes the chain where it broke.
async fn dead_letter(
    state: &AppState,
    payload: RecordEventPayload<'_>,
    event: &RecordScriptEvent,
    failed: &Failed,
    attempts: u32,
) {
    let host_id = format!("{}:{}", payload.nsid, payload.action);
    let event_payload = serde_json::json!({
        "plugin": failed.plugin_id,
        "action": payload.action,
        "uri": payload.uri,
        "did": payload.did,
        "collection": payload.nsid,
        "rkey": payload.rkey,
        "record": event.record,
    });
    crate::lua::scripts::dead_letter(
        state,
        &DeadLetterEntry {
            source: DeadLetterSource::Plugin(&failed.plugin_id),
            host_kind: "record",
            host_id: &host_id,
            payload: &event_payload,
            error: &failed.to_string(),
            attempts,
            collection: Some(payload.nsid),
        },
        payload.uri,
    )
    .await;
    crate::metrics::ingest::note_dead_lettered();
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
            "capabilities": ["record_scripts:shipped", "record_scripts:named", "record_scripts:any"],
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

    fn validate(manifest: &PluginManifest) -> Result<(), String> {
        super::validate(manifest, &HeldElsewhere::default()).map_err(|e| e.to_string())
    }

    #[test]
    fn a_shipped_lexicon_another_source_holds_is_named() {
        let m = manifest(serde_json::json!({
            "record_scripts": [NSID],
            "capabilities": ["record_scripts:shipped"],
        }));
        let held: HeldElsewhere = [NSID.to_string()].into_iter().collect();
        assert_eq!(
            RecordScope::of(&m, NSID, &held),
            RecordScope::Named(NSID.into())
        );
        let err = super::validate(&m, &held).unwrap_err();
        assert_eq!(err, RecordScriptsError::HeldElsewhere(vec![NSID.into()]));
        assert!(err.to_string().contains("record_scripts:named"), "{err}");

        let m = manifest(serde_json::json!({
            "record_scripts": [NSID],
            "capabilities": ["record_scripts:named"],
        }));
        assert!(super::validate(&m, &held).is_ok());
        assert!(super::validate(&m, &HeldElsewhere::default()).is_ok());
        assert_eq!(
            RecordScope::Shipped(NSID.into()).capability_in(&m.capabilities),
            PluginCapability::RecordScriptsNamed
        );
    }

    #[test]
    fn each_entry_is_typed_by_what_the_plugin_ships() {
        let m = manifest(serde_json::json!({}));
        assert_eq!(
            RecordScope::of(&m, NSID, &HeldElsewhere::default()),
            RecordScope::Shipped(NSID.into())
        );
        assert_eq!(
            RecordScope::of(&m, "com.example.other", &HeldElsewhere::default()),
            RecordScope::Named("com.example.other".into())
        );
        assert_eq!(
            RecordScope::of(&m, ANY, &HeldElsewhere::default()),
            RecordScope::Any
        );
        assert!(covers(&[ANY.to_string()], "com.example.anything"));
        assert!(covers(&[NSID.to_string()], NSID));
        assert!(!covers(&[NSID.to_string()], "com.example.other"));
    }

    #[test]
    fn record_scripts_entries_are_checked() {
        for ok in [
            serde_json::json!([NSID]),
            serde_json::json!(["com.example.other"]),
            serde_json::json!([NSID, "com.example.other"]),
            serde_json::json!([ANY]),
        ] {
            assert!(
                validate(&manifest(serde_json::json!({"record_scripts": ok}))).is_ok(),
                "{ok}"
            );
        }
        for (entries, says) in [
            (
                serde_json::json!(["com.example.plugin.list"]),
                "not a record lexicon",
            ),
            (serde_json::json!([NSID, NSID]), "listed twice"),
            (serde_json::json!([ANY, NSID]), "only record_scripts entry"),
            (serde_json::json!(["not an nsid"]), "not an NSID"),
        ] {
            let err =
                validate(&manifest(serde_json::json!({"record_scripts": entries}))).unwrap_err();
            assert!(err.contains(says), "{entries}: {err}");
        }
    }

    #[test]
    fn each_scope_needs_its_own_capability() {
        for (entry, capability) in [
            (NSID, "record_scripts:shipped"),
            ("com.example.other", "record_scripts:named"),
            (ANY, "record_scripts:any"),
        ] {
            let err = validate(&manifest(serde_json::json!({
                "record_scripts": [entry], "capabilities": [],
            })))
            .unwrap_err();
            assert!(err.contains(capability), "{entry}: {err}");
            assert!(
                validate(&manifest(serde_json::json!({
                    "record_scripts": [entry], "capabilities": [capability],
                })))
                .is_ok(),
                "{entry}"
            );
        }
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

    async fn dead_letters(
        state: &AppState,
    ) -> Vec<(String, String, String, Option<String>, String)> {
        crate::db::query_as(
            "SELECT script_ref, host_id, payload, plugin_id, error FROM happyview_dead_letter_scripts ORDER BY id",
        )
        .fetch_all(&state.db)
        .await
        .unwrap()
    }

    #[tokio::test]
    async fn a_failed_plugin_script_is_dead_lettered_and_the_chain_goes_on() {
        let Some(state) = state().await else { return };
        operator_script(&state, "create", "echo").await;
        let RecordHookOutcome::Replace(echoed) = hook(
            &state,
            "create",
            "1",
            Some(serde_json::json!({"plugin": "fail"})),
        )
        .await
        else {
            panic!("the operator's script still runs");
        };
        assert_eq!(
            echoed["input"]["record"],
            serde_json::json!({"plugin": "fail"})
        );
        let rows = dead_letters(&state).await;
        assert_eq!(rows.len(), 1);
        let (script_ref, host_id, payload, plugin_id, error) = &rows[0];
        assert_eq!(script_ref, "plugin:sdk_records");
        assert_eq!(host_id, &format!("{NSID}:create"));
        assert_eq!(plugin_id.as_deref(), Some("sdk_records"));
        assert!(error.contains("asked to fail"), "{error}");
        let payload: Value = serde_json::from_str(payload).unwrap();
        assert_eq!(payload["plugin"], "sdk_records");
        assert_eq!(payload["record"], serde_json::json!({"plugin": "fail"}));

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
    async fn a_failed_delete_is_dead_lettered_and_the_delete_goes_on() {
        let Some(state) = state().await else { return };
        assert_eq!(
            hook(&state, "delete", "fail", None).await,
            RecordHookOutcome::Proceed
        );
        let rows = dead_letters(&state).await;
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].1, format!("{NSID}:delete"));
    }

    #[tokio::test]
    async fn a_retry_runs_the_chain_again_from_the_plugin_that_failed() {
        let Some(state) = state().await else { return };
        operator_script(&state, "create", "echo").await;
        let retry = |record: Value| {
            let state = state.clone();
            async move {
                crate::lua::scripts::retry_record_chain_from(
                    &state,
                    "sdk_records",
                    RecordEventPayload {
                        nsid: NSID,
                        action: "create",
                        uri: "at://did:plc:a/com.example.plugin.thing/1",
                        did: "did:plc:a",
                        rkey: "1",
                        record: Some(&record),
                    },
                )
                .await
            }
        };
        let err = retry(serde_json::json!({"plugin": "fail"}))
            .await
            .unwrap_err();
        assert!(err.contains("asked to fail"), "{err}");
        let Ok(RecordHookOutcome::Replace(echoed)) =
            retry(serde_json::json!({"plugin": "tag"})).await
        else {
            panic!("the plugin's body reaches the operator's script");
        };
        assert_eq!(echoed["input"]["record"]["tagged"], true);
        assert!(
            dead_letters(&state).await.is_empty(),
            "a retry dead-letters nothing"
        );

        let gone = crate::lua::scripts::retry_record_chain_from(
            &state,
            "uninstalled",
            RecordEventPayload {
                nsid: NSID,
                action: "create",
                uri: "at://did:plc:a/com.example.plugin.thing/1",
                did: "did:plc:a",
                rkey: "1",
                record: None,
            },
        )
        .await
        .unwrap_err();
        assert!(gone.contains("no longer runs a record script"), "{gone}");
    }

    #[tokio::test]
    async fn the_plugins_script_runs_on_an_operators_lexicon_of_the_same_id() {
        let Some(state) = state().await else { return };
        state
            .lexicons
            .put_manual(
                &state.db,
                state.db_backend,
                crate::catalog::LexiconWrite {
                    lexicon_json: serde_json::json!({
                        "lexicon": 1, "id": NSID, "description": "mine",
                        "defs": {"main": {"type": "record", "key": "tid", "record": {"type": "object", "properties": {}}}},
                    }),
                    backfill: false,
                    token_cost: None,
                    authority_did: None,
                    indexed: true,
                    rate_limited: true,
                },
            )
            .await
            .unwrap();
        let plugin = state.plugin_registry.get("sdk_records").await.unwrap();
        let synced = crate::plugin::lexicons::sync(&state, &plugin)
            .await
            .unwrap();
        assert_eq!(synced.held_elsewhere, vec![NSID.to_string()]);
        assert_eq!(state.lexicons.plugin_owner(NSID), None);
        assert_eq!(
            hook(
                &state,
                "create",
                "1",
                Some(serde_json::json!({"plugin": "tag"}))
            )
            .await,
            RecordHookOutcome::Replace(serde_json::json!({"plugin": "tag", "tagged": true}))
        );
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
