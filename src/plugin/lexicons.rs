//! Lexicons a plugin ships. Installing the plugin stores them, indexed, as
//! rows the plugin owns; uninstalling it keeps or removes each one, as the
//! operator chooses. One an update stops shipping stays in use, still the
//! plugin's, until the operator keeps or removes it the same way. Installing
//! the same plugin again takes back what it kept, unless the operator has
//! changed it since.

use std::collections::{BTreeMap, HashSet};

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::AppState;
use crate::catalog::{CatalogError, PluginOrigin};
use crate::event_log::{EventLog, Severity as EventSeverity, log_event};
use crate::lexicon::compat::{self, Compatibility, LexiconMatch};
use crate::lexicon::validate::Severity;
use crate::plugin::{LoadedPlugin, PluginManifest};

/// The most lexicons one plugin may ship.
pub const MAX_LEXICONS: usize = 64;

/// Namespaces HappyView serves itself, which no plugin may declare.
const SERVED_HERE: &[&str] = &["com.atproto.", "dev.happyview."];

const DAG_CBOR: u64 = 0x71;
const SHA2_256: u64 = 0x12;

/// Check a manifest's lexicons: each a valid document with an id, none twice,
/// and each network lexicon an exact NSID, with a CIDv1 when it pins one.
pub fn validate(manifest: &PluginManifest) -> Result<(), String> {
    let mut all: HashSet<&str> = manifest.lexicons.iter().filter_map(id_of).collect();
    all.extend(manifest.network_lexicons.iter().map(|n| n.nsid.as_str()));
    if manifest.lexicons.len() > MAX_LEXICONS || all.len() > MAX_LEXICONS {
        return Err(format!(
            "a plugin may ship and declare at most {MAX_LEXICONS} lexicons"
        ));
    }
    let mut declared = HashSet::new();
    for network in &manifest.network_lexicons {
        let nsid = network.nsid.as_str();
        if nsid.contains('*') {
            return Err(format!(
                "network lexicon '{nsid}': name each lexicon, wildcards aren't allowed"
            ));
        }
        happyview_nsid::validate_nsid(nsid)
            .map_err(|e| format!("network lexicon '{nsid}': {e}"))?;
        if SERVED_HERE
            .iter()
            .any(|ns| nsid.to_ascii_lowercase().starts_with(ns))
        {
            return Err(format!(
                "network lexicon '{nsid}' is one HappyView serves itself"
            ));
        }
        if !declared.insert(nsid) {
            return Err(format!("network lexicon '{nsid}' is declared twice"));
        }
        if let Some(cid) = &network.cid {
            match cid::Cid::try_from(cid.as_str()) {
                Ok(parsed) if parsed.version() == cid::Version::V1 => {
                    if parsed.codec() != DAG_CBOR || parsed.hash().code() != SHA2_256 {
                        return Err(format!(
                            "network lexicon '{nsid}': '{cid}' isn't a dag-cbor, sha2-256 CID, as a record's is"
                        ));
                    }
                }
                _ => {
                    return Err(format!("network lexicon '{nsid}': '{cid}' isn't a CIDv1"));
                }
            }
        }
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
    /// Ids an earlier install of the plugin kept, now the plugin's again.
    pub reclaimed: Vec<String>,
    /// Ids the plugin ships that another source already holds. Those stay
    /// as they are.
    pub held_elsewhere: Vec<String>,
    /// Ids the plugin owned and stopped shipping in this version. Each
    /// waits for the operator to keep or remove it.
    pub dropped: Vec<String>,
}

impl Synced {
    pub fn changed(&self) -> bool {
        !(self.added.is_empty() && self.updated.is_empty() && self.reclaimed.is_empty())
    }
}

/// Store `plugin`'s lexicons as it ships them now. One it owned and no
/// longer ships is marked dropped and otherwise left as it is.
pub async fn sync(state: &AppState, plugin: &LoadedPlugin) -> Result<Synced, CatalogError> {
    let origin = plugin.origin();
    let plugin_id = origin.plugin_id.as_str();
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
        if crate::plugin::network_lexicons::declares(plugin, id)
            && state.lexicons.holder(id) == Some(crate::catalog::LexiconHolder::Network)
        {
            continue;
        }
        if owned.contains(id)
            && !state.lexicons.plugin_dropped(id)
            && state.lexicons.stored_json(id).as_ref() == Some(lexicon)
        {
            continue;
        }
        let kept = state.lexicons.reclaims(id, &origin, lexicon);
        match state
            .lexicons
            .put_plugin(db, backend, &origin, lexicon.clone())
            .await?
        {
            Some(_) if owned.contains(id) => synced.updated.push(id.to_string()),
            Some(_) if kept => synced.reclaimed.push(id.to_string()),
            Some(_) => synced.added.push(id.to_string()),
            None if take_over(state, id, &origin, lexicon).await? => {
                synced.updated.push(id.to_string())
            }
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
            .mark_plugin_dropped(db, backend, id, plugin_id)
            .await?
        {
            synced.dropped.push(id.clone());
        }
    }
    if synced.changed() {
        notify_collections(state).await;
    }
    if !synced.dropped.is_empty() {
        log_event(
            &state.db,
            EventLog {
                event_type: "plugin.lexicons_dropped".to_string(),
                severity: EventSeverity::Warn,
                actor_did: None,
                subject: Some(plugin_id.to_string()),
                detail: serde_json::json!({ "lexicons": synced.dropped }),
            },
            state.db_backend,
        )
        .await;
    }
    Ok(synced)
}

/// Takes over another plugin's row for `id` when `plugin`'s copy extends it
/// and every plugin relying on it can use that copy, so the row holds the
/// widest one.
async fn take_over(
    state: &AppState,
    id: &str,
    plugin: &PluginOrigin,
    lexicon: &Value,
) -> Result<bool, CatalogError> {
    if state.project.load().lexicons.contains_key(id) {
        return Ok(false);
    }
    let Some(owner) = state.lexicons.plugin_owner(id) else {
        return Ok(false);
    };
    let Some(here) = state.lexicons.held_document(id) else {
        return Ok(false);
    };
    if owner == plugin.plugin_id
        || compat::compare(&here, lexicon) != LexiconMatch::Compatible(Compatibility::Extends)
    {
        return Ok(false);
    }
    let claims = crate::plugin::claims::claims(state, id).await?;
    if !claims
        .iter()
        .filter(|c| crate::plugin::claims::uses(&here, &c.copy, false))
        .all(|c| crate::plugin::claims::uses(lexicon, &c.copy, false))
    {
        return Ok(false);
    }
    state
        .lexicons
        .hand_plugin(
            &state.db,
            state.db_backend,
            id,
            &owner,
            &plugin.plugin_id,
            lexicon.clone(),
        )
        .await
}

/// Store every installed plugin's lexicons, as boot does once plugins load.
pub async fn sync_all(state: &AppState) {
    adopt_orphans(state).await;
    for plugin in state.plugin_registry.list().await {
        if let Err(e) = sync(state, &plugin).await {
            tracing::warn!(plugin = %plugin.info.id, "could not store the plugin's lexicons: {e}");
        }
    }
}

/// Hand the operator each lexicon whose plugin has no install row at all.
/// Nothing could release one otherwise: a plugin that is installed but failed
/// to load keeps its row, and is removed like any other.
async fn adopt_orphans(state: &AppState) {
    let sql = crate::db::adapt_sql("SELECT id FROM happyview_plugins", state.db_backend);
    let installed: HashSet<String> = match crate::db::query_as::<(String,)>(&sql)
        .fetch_all(&state.db)
        .await
    {
        Ok(rows) => rows.into_iter().map(|(id,)| id).collect(),
        Err(e) => {
            tracing::warn!("could not read the installed plugins: {e}");
            return;
        }
    };
    for (id, plugin) in state.lexicons.plugin_owned() {
        if installed.contains(&plugin) {
            continue;
        }
        let origin = PluginOrigin {
            plugin_id: plugin.clone(),
            publisher_did: None,
        };
        match state
            .lexicons
            .adopt_plugin(&state.db, state.db_backend, &id, &origin)
            .await
        {
            Ok(true) => tracing::warn!(
                lexicon = %id,
                plugin = %plugin,
                "the lexicon's plugin isn't installed, so it is now the operator's"
            ),
            Ok(false) => {}
            Err(e) => {
                tracing::warn!(lexicon = %id, "could not hand the lexicon to the operator: {e}")
            }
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

/// The lexicons `plugin_id` owns and no longer ships, sorted.
pub fn dropped(state: &AppState, plugin_id: &str) -> Vec<String> {
    state.lexicons.plugin_dropped_ids(plugin_id)
}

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
    /// Removed lexicons another installed plugin ships a compatible copy of,
    /// which that plugin now owns.
    pub handed: Vec<Handed>,
}

/// A lexicon handed to another installed plugin that ships a compatible copy.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Handed {
    pub id: String,
    pub plugin: String,
    /// Sharers whose copies differ from the one handed over, when no
    /// sharer's copy covers the others.
    pub differing: Vec<String>,
}

impl Handed {
    /// What an operator is told about this hand-off.
    pub fn warnings(&self) -> Vec<String> {
        let mut warnings = vec![format!(
            "'{}' stays, because the plugin '{}' ships a compatible copy, and is now that plugin's",
            self.id, self.plugin
        )];
        if !self.differing.is_empty() {
            warnings.push(differing(&self.id, &self.differing));
        }
        warnings
    }
}

/// No sharer's copy covers the others', so the one held is kept.
pub fn differing(id: &str, plugins: &[String]) -> String {
    let names = plugins
        .iter()
        .map(|p| format!("'{p}'"))
        .collect::<Vec<_>>()
        .join(", ");
    format!(
        "no plugin's copy of '{id}' covers the others', so this instance keeps the copy it had; the plugins {names} ship copies that differ from it"
    )
}

/// Installed plugins, other than those in `except`, that ship a copy of `id`
/// compatible with the one this instance holds, each with its copy: the one
/// whose copy every other's is compatible with first, then in id order.
pub async fn sharers(
    state: &AppState,
    id: &str,
    except: &[String],
) -> Result<Vec<(PluginOrigin, Value)>, CatalogError> {
    Ok(ranked(state, id, except).await?.0)
}

/// [`sharers`], and whether the first one's copy covers every other's.
async fn ranked(
    state: &AppState,
    id: &str,
    except: &[String],
) -> Result<(Vec<(PluginOrigin, Value)>, bool), CatalogError> {
    let unloaded = state
        .plugin_registry
        .unloaded()
        .await
        .map_err(CatalogError::Invalid)?;
    let loaded = state.plugin_registry.list().await;
    let here = state.lexicons.held_document(id);
    let mut found: Vec<(PluginOrigin, Value)> = loaded
        .iter()
        .map(|p| p.as_ref())
        .chain(unloaded.iter().map(|(_, p)| p))
        .filter(|p| !except.contains(&p.info.id))
        .filter_map(|p| {
            let lexicon = p.lexicons().iter().find(|l| id_of(l) == Some(id))?;
            matches!(
                compat::compare(here.as_ref()?, lexicon),
                LexiconMatch::Compatible(_)
            )
            .then(|| (p.origin(), lexicon.clone()))
        })
        .collect();
    found.sort_by(|a, b| a.0.plugin_id.cmp(&b.0.plugin_id));
    let covers = |copy: &Value| {
        found.iter().all(|(_, other)| {
            !matches!(
                compat::compare(other, copy),
                LexiconMatch::Incompatible(_) | LexiconMatch::Compatible(Compatibility::ExtendedBy)
            )
        })
    };
    let covered = match found.iter().position(|(_, copy)| covers(copy)) {
        Some(i) => {
            let superset = found.remove(i);
            found.insert(0, superset);
            true
        }
        None => false,
    };
    Ok((found, covered))
}

/// Who takes `id` over, and with which copy: the covering sharer's, else
/// the one held here, which every sharer's is compatible with.
struct Successor {
    origin: PluginOrigin,
    lexicon: Value,
    differing: Vec<String>,
}

async fn successor(
    state: &AppState,
    id: &str,
    except: &[String],
) -> Result<Option<Successor>, CatalogError> {
    let (sharers, covered) = ranked(state, id, except).await?;
    let Some((origin, copy)) = sharers.first().cloned() else {
        return Ok(None);
    };
    if covered {
        return Ok(Some(Successor {
            origin,
            lexicon: copy,
            differing: Vec::new(),
        }));
    }
    let Some(here) = state.lexicons.held_document(id) else {
        return Ok(None);
    };
    let differing = sharers
        .iter()
        .filter(|(_, copy)| {
            !matches!(
                compat::compare(&here, copy),
                LexiconMatch::Compatible(Compatibility::Identical | Compatibility::Equivalent)
            )
        })
        .map(|(o, _)| o.plugin_id.clone())
        .collect();
    Ok(Some(Successor {
        origin,
        lexicon: here,
        differing,
    }))
}

/// Who takes `id` over once its holder lets it go, and the settings it
/// carries across, read while it is still here.
pub struct Handoff {
    pub sharers: Vec<(PluginOrigin, Value)>,
    successor: Option<Successor>,
    settings: Option<Settings>,
}

struct Settings {
    backfill: bool,
    token_cost: Option<i32>,
    indexed: bool,
    rate_limited: bool,
}

impl Handoff {
    pub fn is_empty(&self) -> bool {
        self.successor.is_none()
    }
}

pub async fn handoff(
    state: &AppState,
    id: &str,
    except: &[String],
) -> Result<Handoff, CatalogError> {
    let sharers = sharers(state, id, except).await?;
    let successor = successor(state, id, except).await?;
    let settings = match successor {
        None => None,
        Some(_) => state
            .lexicons
            .get_listing(&state.db, state.db_backend, id)
            .await?
            .map(|l| Settings {
                backfill: l.backfill,
                token_cost: l.token_cost,
                indexed: l.indexed,
                rate_limited: l.rate_limited,
            }),
    };
    Ok(Handoff {
        sharers,
        successor,
        settings,
    })
}

/// Gives the stored row for `id` to `handoff`'s successor in place, keeping
/// its settings, instead of removing it. Only a row of `from` when given.
/// `None` when there is no successor or no such row.
pub async fn hand_row(
    state: &AppState,
    id: &str,
    from: Option<crate::catalog::Layer>,
    handoff: Handoff,
) -> Result<Option<Handed>, CatalogError> {
    let Some(successor) = handoff.successor else {
        return Ok(None);
    };
    if !state
        .lexicons
        .hand_row(
            &state.db,
            state.db_backend,
            id,
            from,
            &successor.origin,
            successor.lexicon,
        )
        .await?
    {
        return Ok(None);
    }
    notify_collections(state).await;
    Ok(Some(Handed {
        id: id.to_string(),
        plugin: successor.origin.plugin_id,
        differing: successor.differing,
    }))
}

/// Gives `id` to `handoff`'s successor once its holder, which kept no row,
/// has let it go, with the settings it had, in one write.
pub async fn hand_to_sharer(
    state: &AppState,
    id: &str,
    handoff: Handoff,
) -> Result<Option<Handed>, CatalogError> {
    let Some(successor) = handoff.successor else {
        return Ok(None);
    };
    let settings = handoff.settings.unwrap_or(Settings {
        backfill: true,
        token_cost: None,
        indexed: true,
        rate_limited: true,
    });
    let write = crate::catalog::LexiconWrite {
        lexicon_json: successor.lexicon,
        backfill: settings.backfill,
        token_cost: settings.token_cost,
        authority_did: None,
        indexed: settings.indexed,
        rate_limited: settings.rate_limited,
    };
    if state
        .lexicons
        .insert_plugin(&state.db, state.db_backend, &successor.origin, write)
        .await?
        .is_none()
    {
        return Ok(None);
    }
    notify_collections(state).await;
    Ok(Some(Handed {
        id: id.to_string(),
        plugin: successor.origin.plugin_id,
        differing: successor.differing,
    }))
}

/// Replaces the operator's own copy of `id` with `lexicon`, keeping its
/// settings, while it is still at `revision`. `false` when it changed.
pub async fn update_operator_copy(
    state: &AppState,
    id: &str,
    revision: i32,
    lexicon: Value,
) -> Result<bool, CatalogError> {
    state
        .lexicons
        .update_manual_document(&state.db, state.db_backend, id, revision, lexicon)
        .await
}

/// Keep or remove each lexicon `plugin` owns, as `disposals` says. One it
/// does not mention is kept.
/// `leaving` are the plugins going with it, which take nothing over.
pub async fn release(
    state: &AppState,
    plugin: &PluginOrigin,
    disposals: &Disposals,
    leaving: &[String],
) -> Result<Released, CatalogError> {
    let owned = state
        .lexicons
        .owned_by_plugin(&state.db, state.db_backend, &plugin.plugin_id)
        .await?;
    release_ids(state, plugin, owned, disposals, leaving).await
}

/// Keep or remove the dropped lexicons `disposals` names, leaving the rest
/// waiting. An id that is not one of `plugin`'s dropped lexicons is refused
/// before anything changes.
pub async fn release_dropped(
    state: &AppState,
    plugin: &PluginOrigin,
    disposals: &Disposals,
) -> Result<Released, CatalogError> {
    let dropped = dropped(state, &plugin.plugin_id);
    if let Some(id) = disposals.keys().find(|id| !dropped.contains(id)) {
        return Err(CatalogError::Invalid(format!(
            "'{id}' is not a lexicon the plugin '{}' stopped shipping",
            plugin.plugin_id
        )));
    }
    let ids = disposals.keys().cloned().collect();
    release_ids(
        state,
        plugin,
        ids,
        disposals,
        std::slice::from_ref(&plugin.plugin_id),
    )
    .await
}

async fn release_ids(
    state: &AppState,
    plugin: &PluginOrigin,
    ids: Vec<String>,
    disposals: &Disposals,
    leaving: &[String],
) -> Result<Released, CatalogError> {
    let (db, backend) = (&state.db, state.db_backend);
    let mut released = Released::default();
    for id in ids {
        match disposals.get(&id).copied().unwrap_or(Disposal::Keep) {
            Disposal::Keep => {
                if state
                    .lexicons
                    .adopt_plugin(db, backend, &id, plugin)
                    .await?
                {
                    released.kept.push(id);
                }
            }
            Disposal::Remove => {
                if let Some(to) = successor(state, &id, leaving).await?
                    && state
                        .lexicons
                        .hand_plugin(
                            db,
                            backend,
                            &id,
                            &plugin.plugin_id,
                            &to.origin.plugin_id,
                            to.lexicon,
                        )
                        .await?
                {
                    released.handed.push(Handed {
                        id,
                        plugin: to.origin.plugin_id,
                        differing: to.differing,
                    });
                    continue;
                }
                let is_record = state
                    .lexicons
                    .stored_json(&id)
                    .is_some_and(|l| l.pointer("/defs/main/type") == Some(&"record".into()));
                if !state
                    .lexicons
                    .remove_plugin(db, backend, &id, &plugin.plugin_id)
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

    fn declaring(network: Value, lexicons: Vec<Value>) -> Result<(), String> {
        let manifest: PluginManifest = serde_json::from_value(serde_json::json!({
            "id": "p", "name": "p", "version": "1.0.0", "api_version": "2",
            "plugin_type": "library", "lexicons": lexicons, "network_lexicons": network,
        }))
        .unwrap();
        validate(&manifest)
    }

    #[test]
    fn a_network_lexicon_is_one_exact_nsid_it_may_pin() {
        let cid = crate::cid_verify::compute_record_cid(&serde_json::json!({"a": 1}))
            .unwrap()
            .to_string();
        let raw = crate::cid_verify::raw_cid(b"a").unwrap().to_string();
        assert!(
            declaring(
                serde_json::json!([{"nsid": "com.example.net.a", "cid": cid}]),
                vec![]
            )
            .is_ok()
        );
        assert!(
            declaring(
                serde_json::json!([{"nsid": RECORD}]),
                vec![record("fallback")]
            )
            .is_ok(),
            "a shipped copy of a declared lexicon is its fallback"
        );
        let refused = [
            (serde_json::json!([{"nsid": "com.example.*"}]), "wildcards"),
            (
                serde_json::json!([{"nsid": "not an nsid"}]),
                "network lexicon",
            ),
            (
                serde_json::json!([{"nsid": "com.atproto.repo.strongRef"}]),
                "serves itself",
            ),
            (
                serde_json::json!([{"nsid": "dev.happyview.thing"}]),
                "serves itself",
            ),
            (
                serde_json::json!([{"nsid": "Com.Atproto.repo.strongRef"}]),
                "serves itself",
            ),
            (
                serde_json::json!([{"nsid": "com.example.net.a"}, {"nsid": "com.example.net.a"}]),
                "twice",
            ),
            (
                serde_json::json!([{"nsid": "com.example.net.a", "cid": "bafy-not-a-cid"}]),
                "CIDv1",
            ),
            (
                serde_json::json!([{"nsid": "com.example.net.a", "cid": raw}]),
                "dag-cbor",
            ),
        ];
        for (network, why) in refused {
            let err = declaring(network.clone(), vec![]).unwrap_err();
            assert!(err.contains(why), "{network}: {err}");
        }
        let many: Vec<Value> = (0..=MAX_LEXICONS)
            .map(|i| serde_json::json!({"nsid": format!("com.example.net.n{i}")}))
            .collect();
        let err = declaring(Value::Array(many), vec![]).unwrap_err();
        assert!(err.contains("at most"), "{err}");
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

    /// [`plugin`], installed from the registry of `did:plc:pub`.
    fn from_registry(lexicons: Vec<Value>) -> LoadedPlugin {
        LoadedPlugin {
            source: PluginSource::Url {
                url: "https://registry.test/p".into(),
                sha256: None,
                registry: Some(Box::new(crate::plugin::RegistryInstall {
                    did: PUBLISHER.into(),
                    name: "p".into(),
                    channel: None,
                    version: "1.0.0".into(),
                    version_uri: None,
                    manifest_cid: None,
                    manifest_url: String::new(),
                    manifest_blob_cid: String::new(),
                    package_url: String::new(),
                    package_cid: String::new(),
                })),
            },
            ..plugin(lexicons)
        }
    }

    const PUBLISHER: &str = "did:plc:pub";

    async fn state() -> AppState {
        test_state_with_pool(migrated_memory_pool().await)
    }

    fn origin(plugin_id: &str, publisher_did: Option<&str>) -> PluginOrigin {
        PluginOrigin {
            plugin_id: plugin_id.to_string(),
            publisher_did: publisher_did.map(str::to_string),
        }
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
    async fn a_lexicon_a_new_version_drops_waits_for_the_operator() {
        let state = state().await;
        sync(&state, &plugin(vec![record("a"), query()]))
            .await
            .unwrap();
        let synced = sync(&state, &plugin(vec![query()])).await.unwrap();
        assert_eq!(synced.dropped, vec![RECORD.to_string()]);
        assert_eq!(
            state.lexicons.get_entry(RECORD).await.unwrap().layer,
            Layer::Plugin
        );
        assert_eq!(state.lexicons.plugin_owner(RECORD).as_deref(), Some("p"));
        assert!(state.lexicons.is_indexed(RECORD));
        assert!(state.lexicons.check_writable(RECORD).is_err());
        assert_eq!(dropped(&state, "p"), vec![RECORD.to_string()]);

        let again = sync(&state, &plugin(vec![query()])).await.unwrap();
        assert!(again.dropped.is_empty());

        let not_dropped = Disposals::from([(QUERY.to_string(), Disposal::Keep)]);
        let p = origin("p", None);
        assert!(release_dropped(&state, &p, &not_dropped).await.is_err());
        let keep = Disposals::from([(RECORD.to_string(), Disposal::Keep)]);
        let released = release_dropped(&state, &p, &keep).await.unwrap();
        assert_eq!(released.kept, vec![RECORD.to_string()]);
        assert_eq!(
            state.lexicons.get_entry(RECORD).await.unwrap().layer,
            Layer::Manual
        );
        assert_eq!(state.lexicons.plugin_owner(QUERY).as_deref(), Some("p"));
    }

    #[tokio::test]
    async fn shipping_a_dropped_lexicon_again_clears_the_mark() {
        let state = state().await;
        sync(&state, &plugin(vec![record("a")])).await.unwrap();
        sync(&state, &plugin(vec![])).await.unwrap();
        assert!(state.lexicons.plugin_dropped(RECORD));
        let synced = sync(&state, &plugin(vec![record("a")])).await.unwrap();
        assert_eq!(synced.updated, vec![RECORD.to_string()]);
        assert!(!state.lexicons.plugin_dropped(RECORD));
        assert!(dropped(&state, "p").is_empty());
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
        let released = release(&state, &origin("p", None), &disposals, &[])
            .await
            .unwrap();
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

    #[tokio::test]
    async fn a_reinstall_takes_back_what_its_uninstall_kept() {
        let state = state().await;
        let p = origin("p", Some(PUBLISHER));
        sync(&state, &from_registry(vec![record("a"), query()]))
            .await
            .unwrap();
        let keep = Disposals::from([
            (RECORD.to_string(), Disposal::Keep),
            (QUERY.to_string(), Disposal::Keep),
        ]);
        release(&state, &p, &keep, &[]).await.unwrap();
        state.lexicons.load_from_db(&state.db).await.unwrap();
        assert!(state.lexicons.kept_from(RECORD, &p));

        let synced = sync(&state, &from_registry(vec![record("b"), query()]))
            .await
            .unwrap();
        assert_eq!(
            synced.reclaimed,
            vec![RECORD.to_string(), QUERY.to_string()]
        );
        assert!(synced.added.is_empty() && synced.held_elsewhere.is_empty());
        let entry = state.lexicons.get_entry(RECORD).await.unwrap();
        assert_eq!(entry.layer, Layer::Plugin);
        assert_eq!(entry.value.raw["description"], "b");
        assert_eq!(state.lexicons.plugin_owner(RECORD).as_deref(), Some("p"));
        assert!(!state.lexicons.kept_from(RECORD, &p));
    }

    #[tokio::test]
    async fn a_reinstall_from_a_url_leaves_what_its_uninstall_kept() {
        let state = state().await;
        sync(&state, &plugin(vec![record("a")])).await.unwrap();
        let keep = Disposals::from([(RECORD.to_string(), Disposal::Keep)]);
        release(&state, &origin("p", None), &keep, &[])
            .await
            .unwrap();

        let synced = sync(&state, &plugin(vec![record("a")])).await.unwrap();
        assert_eq!(synced.held_elsewhere, vec![RECORD.to_string()]);
        assert_eq!(
            state.lexicons.get_entry(RECORD).await.unwrap().layer,
            Layer::Manual
        );
    }

    #[tokio::test]
    async fn a_reinstall_takes_back_only_a_copy_that_is_the_kept_one_or_extends_it() {
        let wider = serde_json::json!({
            "lexicon": 1, "id": RECORD,
            "defs": {"main": {"type": "record", "key": "tid", "record": {
                "type": "object", "properties": {"extra": {"type": "string"}},
            }}},
        });
        let narrower = record("a");
        let other_key = serde_json::json!({
            "lexicon": 1, "id": RECORD,
            "defs": {"main": {"type": "record", "key": "any", "record": {"type": "object", "properties": {}}}},
        });
        for (kept, shipped, reclaims) in [
            (narrower.clone(), narrower.clone(), true),
            (narrower.clone(), wider.clone(), true),
            (wider.clone(), narrower.clone(), false),
            (narrower.clone(), other_key, false),
        ] {
            let state = state().await;
            let p = origin("p", Some(PUBLISHER));
            sync(&state, &from_registry(vec![kept])).await.unwrap();
            let keep = Disposals::from([(RECORD.to_string(), Disposal::Keep)]);
            release(&state, &p, &keep, &[]).await.unwrap();

            assert_eq!(
                state.lexicons.reclaims(RECORD, &p, &shipped),
                reclaims,
                "{shipped}"
            );
            let synced = sync(&state, &from_registry(vec![shipped.clone()]))
                .await
                .unwrap();
            assert_eq!(synced.reclaimed.len(), usize::from(reclaims), "{shipped}");
            assert_eq!(
                synced.held_elsewhere.len(),
                usize::from(!reclaims),
                "{shipped}"
            );
        }
    }

    #[tokio::test]
    async fn only_the_same_plugin_from_the_same_publisher_takes_a_kept_lexicon_back() {
        let state = state().await;
        let (db, backend) = (&state.db, state.db_backend);
        let ours = origin("p", Some("did:plc:ours"));
        state
            .lexicons
            .put_plugin(db, backend, &ours, record("a"))
            .await
            .unwrap();
        assert!(
            state
                .lexicons
                .adopt_plugin(db, backend, RECORD, &ours)
                .await
                .unwrap()
        );

        for other in [
            origin("p", Some("did:plc:theirs")),
            origin("p", None),
            origin("q", Some("did:plc:ours")),
        ] {
            assert!(
                state
                    .lexicons
                    .held_by_other_than(RECORD, &other, &record("theirs")),
                "{other:?}"
            );
            let put = state
                .lexicons
                .put_plugin(db, backend, &other, record("theirs"))
                .await
                .unwrap();
            assert!(put.is_none(), "{other:?}");
        }
        assert_eq!(
            state.lexicons.get_entry(RECORD).await.unwrap().layer,
            Layer::Manual
        );

        assert!(
            !state
                .lexicons
                .held_by_other_than(RECORD, &ours, &record("b"))
        );
        let put = state
            .lexicons
            .put_plugin(db, backend, &ours, record("b"))
            .await
            .unwrap();
        assert!(put.is_some());
        assert_eq!(state.lexicons.plugin_owner(RECORD).as_deref(), Some("p"));
    }

    #[tokio::test]
    async fn an_operators_write_makes_a_kept_lexicon_theirs() {
        let state = state().await;
        sync(&state, &plugin(vec![record("a")])).await.unwrap();
        let keep = Disposals::from([(RECORD.to_string(), Disposal::Keep)]);
        release(&state, &origin("p", None), &keep, &[])
            .await
            .unwrap();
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
                    indexed: true,
                    rate_limited: true,
                },
            )
            .await
            .unwrap();
        assert!(!state.lexicons.kept_from(RECORD, &origin("p", None)));

        let synced = sync(&state, &plugin(vec![record("a")])).await.unwrap();
        assert_eq!(synced.held_elsewhere, vec![RECORD.to_string()]);
        let entry = state.lexicons.get_entry(RECORD).await.unwrap();
        assert_eq!(entry.layer, Layer::Manual);
        assert_eq!(entry.value.raw["description"], "mine");
    }
}
