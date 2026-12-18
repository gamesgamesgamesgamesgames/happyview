//! Lexicons a plugin ships. Installing the plugin stores them, indexed, as
//! rows the plugin owns; uninstalling it keeps or removes each one, as the
//! operator chooses.

use std::collections::{BTreeMap, HashSet};

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::AppState;
use crate::catalog::CatalogError;
use crate::lexicon::validate::Severity;
use crate::plugin::{LoadedPlugin, PluginManifest};

/// The most lexicons one plugin may ship.
pub const MAX_LEXICONS: usize = 64;

/// Check a manifest's lexicons: each a valid document with an id, none twice.
pub fn validate(manifest: &PluginManifest) -> Result<(), String> {
    if manifest.lexicons.len() > MAX_LEXICONS {
        return Err(format!("a plugin may ship at most {MAX_LEXICONS} lexicons"));
    }
    let mut seen = HashSet::new();
    for lexicon in &manifest.lexicons {
        let id = id_of(lexicon).ok_or("every lexicon needs a string 'id'")?;
        if !seen.insert(id) {
            return Err(format!("lexicon '{id}' is shipped twice"));
        }
        if let Some(issue) = crate::lexicon::validate::validate(lexicon)
            .into_iter()
            .find(|i| i.severity == Severity::Error)
        {
            let at = if issue.path.is_empty() {
                String::new()
            } else {
                format!(" at {}", issue.path)
            };
            return Err(format!("lexicon '{id}'{at}: {}", issue.message));
        }
    }
    Ok(())
}

fn id_of(lexicon: &Value) -> Option<&str> {
    lexicon.get("id").and_then(Value::as_str)
}

/// What storing a plugin's lexicons changed.
#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize)]
pub struct Synced {
    pub added: Vec<String>,
    pub updated: Vec<String>,
    /// Ids the plugin ships that another source already holds. Those stay
    /// as they are.
    pub held_elsewhere: Vec<String>,
    /// Ids the plugin owned and no longer ships, now the operator's.
    pub released: Vec<String>,
}

impl Synced {
    pub fn changed(&self) -> bool {
        !(self.added.is_empty() && self.updated.is_empty() && self.released.is_empty())
    }
}

/// Store `plugin`'s lexicons as it ships them now. One it owned and no
/// longer ships stays, as the operator's.
pub async fn sync(state: &AppState, plugin: &LoadedPlugin) -> Result<Synced, CatalogError> {
    let plugin_id = plugin.info.id.as_str();
    let (db, backend) = (&state.db, state.db_backend);
    let owned: HashSet<String> = state
        .lexicons
        .owned_by_plugin(db, backend, plugin_id)
        .await?
        .into_iter()
        .collect();
    let mut synced = Synced::default();
    let mut shipped = HashSet::new();
    for lexicon in plugin.lexicons() {
        let Some(id) = id_of(lexicon) else { continue };
        shipped.insert(id);
        if owned.contains(id) && state.lexicons.stored_json(id).as_ref() == Some(lexicon) {
            continue;
        }
        match state
            .lexicons
            .put_plugin(db, backend, plugin_id, lexicon.clone())
            .await?
        {
            Some(_) if owned.contains(id) => synced.updated.push(id.to_string()),
            Some(_) => synced.added.push(id.to_string()),
            None => synced.held_elsewhere.push(id.to_string()),
        }
    }
    let mut dropped: Vec<&String> = owned
        .iter()
        .filter(|id| !shipped.contains(id.as_str()))
        .collect();
    dropped.sort();
    for id in dropped {
        if state
            .lexicons
            .adopt_plugin(db, backend, id, plugin_id)
            .await?
        {
            synced.released.push(id.clone());
        }
    }
    if synced.changed() {
        notify_collections(state).await;
    }
    Ok(synced)
}

/// Store every installed plugin's lexicons, as boot does once plugins load.
pub async fn sync_all(state: &AppState) {
    for plugin in state.plugin_registry.list().await {
        if plugin.lexicons().is_empty() {
            continue;
        }
        if let Err(e) = sync(state, &plugin).await {
            tracing::warn!(plugin = %plugin.info.id, "could not store the plugin's lexicons: {e}");
        }
    }
}

/// What happens to one of a plugin's lexicons when it is uninstalled.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Disposal {
    /// It stays, as the operator's own lexicon, and so do its records.
    Keep,
    /// It goes, and so do the records indexed under it.
    Remove,
}

/// A choice for every lexicon a plugin owns, by id.
pub type Disposals = BTreeMap<String, Disposal>;

/// The lexicons `plugin_id` owns that `disposals` says nothing about.
pub async fn undecided(
    state: &AppState,
    plugin_id: &str,
    disposals: &Disposals,
) -> Result<Vec<String>, CatalogError> {
    Ok(state
        .lexicons
        .owned_by_plugin(&state.db, state.db_backend, plugin_id)
        .await?
        .into_iter()
        .filter(|id| !disposals.contains_key(id))
        .collect())
}

/// What an uninstall did with the plugin's lexicons.
#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize)]
pub struct Released {
    pub kept: Vec<String>,
    pub removed: Vec<String>,
    /// Removed record lexicons no other layer defines, whose records are
    /// still to be deleted.
    pub collections: Vec<String>,
}

/// Keep or remove each lexicon `plugin_id` owns, as `disposals` says. One
/// it does not mention is kept.
pub async fn release(
    state: &AppState,
    plugin_id: &str,
    disposals: &Disposals,
) -> Result<Released, CatalogError> {
    let (db, backend) = (&state.db, state.db_backend);
    let mut released = Released::default();
    for id in state
        .lexicons
        .owned_by_plugin(db, backend, plugin_id)
        .await?
    {
        match disposals.get(&id).copied().unwrap_or(Disposal::Keep) {
            Disposal::Keep => {
                if state
                    .lexicons
                    .adopt_plugin(db, backend, &id, plugin_id)
                    .await?
                {
                    released.kept.push(id);
                }
            }
            Disposal::Remove => {
                let is_record = state
                    .lexicons
                    .stored_json(&id)
                    .is_some_and(|l| l.pointer("/defs/main/type") == Some(&"record".into()));
                if !state
                    .lexicons
                    .remove_plugin(db, backend, &id, plugin_id)
                    .await?
                {
                    continue;
                }
                if is_record && state.lexicons.get(&id).await.is_none() {
                    released.collections.push(id.clone());
                }
                released.removed.push(id);
            }
        }
    }
    if !released.removed.is_empty() {
        notify_collections(state).await;
    }
    Ok(released)
}

async fn notify_collections(state: &AppState) {
    let collections = state.lexicons.get_record_collections().await;
    let _ = state.collections_tx.send_replace(collections);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::catalog::{Layer, LexiconWrite};
    use crate::plugin::{PluginInfo, PluginSource};
    use crate::test_support::{migrated_memory_pool, test_state_with_pool};

    const RECORD: &str = "com.example.plugin.thing";
    const QUERY: &str = "com.example.plugin.list";

    fn record(description: &str) -> Value {
        serde_json::json!({
            "lexicon": 1, "id": RECORD, "description": description,
            "defs": {"main": {"type": "record", "key": "tid", "record": {"type": "object", "properties": {}}}},
        })
    }

    fn query() -> Value {
        serde_json::json!({"lexicon": 1, "id": QUERY, "defs": {"main": {"type": "query"}}})
    }

    fn plugin(lexicons: Vec<Value>) -> LoadedPlugin {
        let manifest: PluginManifest = serde_json::from_value(serde_json::json!({
            "id": "p", "name": "p", "version": "1.0.0", "api_version": "2",
            "plugin_type": "library", "lexicons": lexicons,
        }))
        .unwrap();
        LoadedPlugin {
            info: PluginInfo::from(manifest.clone()),
            source: PluginSource::File {
                path: "/tmp/p".into(),
            },
            wasm_bytes: Vec::new(),
            manifest: Some(manifest),
        }
    }

    async fn state() -> AppState {
        test_state_with_pool(migrated_memory_pool().await)
    }

    #[test]
    fn a_manifests_lexicons_are_checked() {
        let ok = plugin(vec![record("a"), query()]);
        assert!(validate(ok.manifest.as_ref().unwrap()).is_ok());
        let twice = plugin(vec![record("a"), record("b")]);
        let err = validate(twice.manifest.as_ref().unwrap()).unwrap_err();
        assert!(err.contains("shipped twice"), "{err}");
        let no_id = plugin(vec![serde_json::json!({"lexicon": 1, "defs": {}})]);
        assert!(validate(no_id.manifest.as_ref().unwrap()).is_err());
        let bad = plugin(vec![
            serde_json::json!({"lexicon": 1, "id": "not an nsid", "defs": {}}),
        ]);
        assert!(validate(bad.manifest.as_ref().unwrap()).is_err());
    }

    #[tokio::test]
    async fn installing_stores_the_lexicons_indexed_and_owned() {
        let state = state().await;
        let synced = sync(&state, &plugin(vec![record("a"), query()]))
            .await
            .unwrap();
        assert_eq!(synced.added, vec![RECORD.to_string(), QUERY.to_string()]);
        let entry = state.lexicons.get_entry(RECORD).await.unwrap();
        assert_eq!(entry.layer, Layer::Plugin);
        assert!(state.lexicons.is_indexed(RECORD));
        assert_eq!(state.lexicons.plugin_owner(RECORD).as_deref(), Some("p"));
        assert!(matches!(
            state.lexicons.check_writable(RECORD),
            Err(CatalogError::PluginOwned { plugin }) if plugin == "p"
        ));
        assert!(
            state
                .lexicons
                .get_record_collections()
                .await
                .contains(&RECORD.to_string())
        );
    }

    #[tokio::test]
    async fn an_unchanged_lexicon_is_left_alone_and_a_changed_one_updated() {
        let state = state().await;
        sync(&state, &plugin(vec![record("a")])).await.unwrap();
        let again = sync(&state, &plugin(vec![record("a")])).await.unwrap();
        assert!(!again.changed());
        assert_eq!(state.lexicons.get(RECORD).await.unwrap().revision, 1);
        let changed = sync(&state, &plugin(vec![record("b")])).await.unwrap();
        assert_eq!(changed.updated, vec![RECORD.to_string()]);
        assert_eq!(state.lexicons.get(RECORD).await.unwrap().revision, 2);
    }

    #[tokio::test]
    async fn an_operators_lexicon_is_not_taken() {
        let state = state().await;
        state
            .lexicons
            .put_manual(
                &state.db,
                state.db_backend,
                LexiconWrite {
                    lexicon_json: record("mine"),
                    backfill: false,
                    token_cost: None,
                    authority_did: None,
                    indexed: false,
                    rate_limited: true,
                },
            )
            .await
            .unwrap();
        let synced = sync(&state, &plugin(vec![record("a")])).await.unwrap();
        assert_eq!(synced.held_elsewhere, vec![RECORD.to_string()]);
        let entry = state.lexicons.get_entry(RECORD).await.unwrap();
        assert_eq!(entry.layer, Layer::Manual);
        assert_eq!(entry.value.raw["description"], "mine");
        assert!(!state.lexicons.is_indexed(RECORD));
    }

    #[tokio::test]
    async fn a_lexicon_a_new_version_drops_becomes_the_operators() {
        let state = state().await;
        sync(&state, &plugin(vec![record("a"), query()]))
            .await
            .unwrap();
        let synced = sync(&state, &plugin(vec![query()])).await.unwrap();
        assert_eq!(synced.released, vec![RECORD.to_string()]);
        assert_eq!(
            state.lexicons.get_entry(RECORD).await.unwrap().layer,
            Layer::Manual
        );
        assert_eq!(state.lexicons.plugin_owner(RECORD), None);
    }

    #[tokio::test]
    async fn uninstalling_keeps_or_removes_each_lexicon() {
        let state = state().await;
        sync(&state, &plugin(vec![record("a"), query()]))
            .await
            .unwrap();
        let disposals = Disposals::from([(QUERY.to_string(), Disposal::Keep)]);
        assert_eq!(
            undecided(&state, "p", &disposals).await.unwrap(),
            vec![RECORD.to_string()]
        );
        let disposals = Disposals::from([
            (QUERY.to_string(), Disposal::Keep),
            (RECORD.to_string(), Disposal::Remove),
        ]);
        let released = release(&state, "p", &disposals).await.unwrap();
        assert_eq!(released.kept, vec![QUERY.to_string()]);
        assert_eq!(released.removed, vec![RECORD.to_string()]);
        assert_eq!(released.collections, vec![RECORD.to_string()]);
        assert!(state.lexicons.get(RECORD).await.is_none());
        assert_eq!(
            state.lexicons.get_entry(QUERY).await.unwrap().layer,
            Layer::Manual
        );
        assert!(
            state
                .lexicons
                .owned_by_plugin(&state.db, state.db_backend, "p")
                .await
                .unwrap()
                .is_empty()
        );
    }
}
