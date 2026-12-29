//! Lexicons, layered: a project file, then a manual row, then a network row.

use std::collections::{BTreeMap, HashMap};
use std::path::PathBuf;
use std::sync::{Arc, RwLock, RwLockReadGuard, RwLockWriteGuard};

use serde_json::Value;
use sqlx::AnyPool;
use tracing::{info, warn};

use super::{CatalogError, Entry, Layer, lexicon_rows};
use crate::db::DatabaseBackend;
use crate::lexicon::compat::{self, Compatibility, LexiconMatch};
use crate::lexicon::{LexiconType, ParsedLexicon};
use crate::project::{ProjectLexicon, SharedSnapshot, shared_empty};

/// A plugin as far as the lexicons it ships go: its id, and the publisher
/// whose registry project it was installed from. A plugin added from a URL
/// has none.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PluginOrigin {
    pub plugin_id: String,
    pub publisher_did: Option<String>,
}

/// Whether two lexicon documents are the same, ignoring the `$type` a copy
/// fetched as a `com.atproto.lexicon.schema` record carries.
fn same_document(a: &Value, b: &Value) -> bool {
    let (Some(a), Some(b)) = (a.as_object(), b.as_object()) else {
        return a == b;
    };
    let own = |(k, _): &(&String, &Value)| k.as_str() != "$type";
    a.iter().filter(own).count() == b.iter().filter(own).count()
        && a.iter().filter(own).all(|(k, v)| b.get(k) == Some(v))
}

/// Who answers for a lexicon id here.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum LexiconHolder {
    Project,
    Manual,
    Network,
    Plugin { id: String },
}

/// A stored row's parsed copy. A row is manual or network, never both: the
/// table is keyed by id.
#[derive(Debug, Clone)]
struct StoredLexicon {
    parsed: ParsedLexicon,
    layer: Layer,
    authority_did: Option<String>,
    indexed: bool,
    plugin_id: Option<String>,
    plugin_dropped: bool,
    /// The plugin whose uninstall kept this manual row, until anything else
    /// writes it.
    kept_from: Option<PluginOrigin>,
    /// The plugin whose declaration first tracked this network row.
    declared_by: Option<String>,
}

fn network_authority(lexicon: &LexiconWrite) -> Result<String, CatalogError> {
    lexicon.authority_did.clone().ok_or_else(|| {
        CatalogError::Invalid("a network lexicon needs the DID its NSID resolved to".into())
    })
}

impl StoredLexicon {
    fn entry(&self) -> Entry<ParsedLexicon> {
        Entry {
            value: self.parsed.clone(),
            layer: self.layer,
            path: None,
        }
    }
}

fn project_entry(lex: &ProjectLexicon) -> Entry<ParsedLexicon> {
    Entry {
        value: lex.parsed.clone(),
        layer: Layer::Project,
        path: Some(lex.path.clone()),
    }
}

/// A network row's parsed copy and the authority its NSID resolved to.
#[derive(Debug, Clone)]
pub struct NetworkLexicon {
    pub parsed: ParsedLexicon,
    pub authority_did: Option<String>,
    pub indexed: bool,
}

impl From<&StoredLexicon> for NetworkLexicon {
    fn from(s: &StoredLexicon) -> Self {
        Self {
            parsed: s.parsed.clone(),
            authority_did: s.authority_did.clone(),
            indexed: s.indexed,
        }
    }
}

/// What an operator or the network asks to store.
#[derive(Debug, Clone)]
pub struct LexiconWrite {
    pub lexicon_json: Value,
    pub backfill: bool,
    pub token_cost: Option<i32>,
    /// The DID the NSID resolved to. Required by `put_network`, ignored by
    /// `put_manual`.
    pub authority_did: Option<String>,
    /// Whether the collection is ingested from the network. Only a record
    /// lexicon can be indexed; the flag is inert on any other type.
    pub indexed: bool,
    /// Whether a call to this query or procedure pays its token cost.
    pub rate_limited: bool,
}

impl LexiconWrite {
    fn id(&self) -> Result<String, CatalogError> {
        self.lexicon_json
            .get("id")
            .and_then(Value::as_str)
            .map(str::to_string)
            .ok_or_else(|| {
                CatalogError::Invalid("lexicon JSON must have a string 'id' field".into())
            })
    }

    fn parse(&self, revision: i32) -> Result<ParsedLexicon, CatalogError> {
        let mut parsed = ParsedLexicon::parse(
            self.lexicon_json.clone(),
            revision,
            self.token_cost.map(|c| c as u32),
        )
        .map_err(|e| CatalogError::Invalid(format!("failed to parse lexicon: {e}")))?;
        parsed.rate_limited = self.rate_limited;
        Ok(parsed)
    }
}

/// One lexicon as the admin API lists it: the layer answering for the id,
/// and the stored row's columns when there is one.
#[derive(Debug, Clone)]
pub struct LexiconListing {
    pub id: String,
    pub layer: Layer,
    pub path: Option<PathBuf>,
    /// A stored row sits under this project file. It is kept, untouched, and
    /// answers again when the file goes.
    pub shadows_stored: bool,
    pub lexicon_json: Value,
    pub revision: i32,
    pub backfill: bool,
    pub authority_did: Option<String>,
    pub plugin_id: Option<String>,
    pub plugin_dropped_at: Option<String>,
    pub last_fetched_at: Option<String>,
    pub created_at: Option<String>,
    pub updated_at: Option<String>,
    pub token_cost: Option<i32>,
    pub indexed: bool,
    pub rate_limited: bool,
}

impl LexiconListing {
    fn from_row(row: lexicon_rows::FullRow) -> Self {
        Self {
            layer: Layer::from_source(&row.source),
            path: None,
            shadows_stored: false,
            // A row that no longer parses is listed anyway, so an operator can
            // find and delete it.
            lexicon_json: serde_json::from_str(&row.lexicon_json).unwrap_or_default(),
            id: row.id,
            revision: row.revision,
            backfill: row.backfill,
            authority_did: row.authority_did,
            plugin_id: row.plugin_id,
            plugin_dropped_at: row.plugin_dropped_at,
            last_fetched_at: row.last_fetched_at,
            created_at: Some(row.created_at),
            updated_at: Some(row.updated_at),
            token_cost: row.token_cost,
            indexed: row.indexed,
            rate_limited: row.rate_limited,
        }
    }

    fn from_project(lex: &crate::project::ProjectLexicon, shadows_stored: bool) -> Self {
        Self {
            id: lex.parsed.id.clone(),
            layer: Layer::Project,
            path: Some(lex.path.clone()),
            shadows_stored,
            lexicon_json: lex.parsed.raw.clone(),
            revision: lex.parsed.revision,
            backfill: lex.backfill,
            authority_did: None,
            plugin_id: None,
            plugin_dropped_at: None,
            last_fetched_at: None,
            created_at: None,
            updated_at: None,
            token_cost: lex.parsed.token_cost.map(|c| c as i32),
            indexed: lex.indexed,
            rate_limited: lex.parsed.rate_limited,
        }
    }
}

/// Why a network-driven write failed. The database error stays whole
/// because the Jetstream handler classifies it: an outage is retried, a
/// refusal is not.
#[derive(Debug, thiserror::Error)]
pub enum NetworkWriteError {
    #[error("{0}")]
    Invalid(String),
    #[error(transparent)]
    Db(#[from] sqlx::Error),
}

impl From<NetworkWriteError> for CatalogError {
    fn from(e: NetworkWriteError) -> Self {
        match e {
            NetworkWriteError::Invalid(message) => CatalogError::Invalid(message),
            NetworkWriteError::Db(e) => e.into(),
        }
    }
}

impl From<NetworkWriteError> for crate::error::AppError {
    fn from(e: NetworkWriteError) -> Self {
        CatalogError::from(e).into()
    }
}

#[derive(Debug, Clone)]
pub struct LexiconCatalog {
    stored: Arc<RwLock<HashMap<String, StoredLexicon>>>,
    /// Held across each row write and the memory update that follows it.
    /// Without it two writers to one id can commit in one order and update
    /// memory in the other, leaving memory on a version the table no longer
    /// holds. Writes are rare, so serialising them costs nothing.
    write_gate: Arc<tokio::sync::Mutex<()>>,
    project: SharedSnapshot,
}

impl LexiconCatalog {
    /// A catalog with an empty project layer, for a process that runs no
    /// project, and for tests.
    pub fn detached() -> Self {
        Self::new(shared_empty())
    }

    pub fn new(project: SharedSnapshot) -> Self {
        Self {
            stored: Arc::new(RwLock::new(HashMap::new())),
            write_gate: Arc::new(tokio::sync::Mutex::new(())),
            project,
        }
    }

    // A guard is never held across an `.await`: the lock is a std lock so
    // `shadowed` can answer synchronously, and a std guard held over a
    // suspension point would make every handler future `!Send`. A writer that
    // panicked left the map as it was before its insert, so poisoning is not a
    // reason to stop answering.
    fn stored(&self) -> RwLockReadGuard<'_, HashMap<String, StoredLexicon>> {
        self.stored.read().unwrap_or_else(|e| e.into_inner())
    }

    fn stored_mut(&self) -> RwLockWriteGuard<'_, HashMap<String, StoredLexicon>> {
        self.stored.write().unwrap_or_else(|e| e.into_inner())
    }

    /// Load every stored row, replacing what memory held.
    pub async fn load_from_db(&self, db: &sqlx::AnyPool) -> Result<(), String> {
        let rows = lexicon_rows::load_all(db)
            .await
            .map_err(|e| format!("failed to load lexicons: {e}"))?;

        let mut loaded = HashMap::new();
        for row in rows {
            let id = row.id;
            let json: Value = match serde_json::from_str(&row.lexicon_json) {
                Ok(v) => v,
                Err(e) => {
                    warn!(%id, "failed to parse lexicon_json: {e}");
                    continue;
                }
            };
            match ParsedLexicon::parse(json, row.revision, row.token_cost.map(|c| c as u32)) {
                Ok(mut parsed) => {
                    parsed.rate_limited = row.rate_limited;
                    loaded.insert(
                        id,
                        StoredLexicon {
                            parsed,
                            layer: Layer::from_source(&row.source),
                            authority_did: row.authority_did,
                            indexed: row.indexed,
                            plugin_id: row.plugin_id,
                            plugin_dropped: row.plugin_dropped,
                            kept_from: row.kept_from,
                            declared_by: row.declared_by,
                        },
                    );
                }
                Err(e) => warn!(%id, "failed to parse lexicon: {e}"),
            }
        }

        let count = loaded.len();
        *self.stored_mut() = loaded;
        info!(count, "loaded lexicons into catalog");
        Ok(())
    }

    /// Every id this catalog answers for, with the layer that answers it.
    fn effective(&self) -> BTreeMap<String, Entry<ParsedLexicon>> {
        let mut out: BTreeMap<String, Entry<ParsedLexicon>> = self
            .stored()
            .iter()
            .map(|(id, s)| (id.clone(), s.entry()))
            .collect();
        for (id, lex) in &self.project.load().lexicons {
            out.insert(id.clone(), project_entry(lex));
        }
        out
    }

    fn ids_of_type(&self, lexicon_type: LexiconType) -> Vec<String> {
        self.effective()
            .into_iter()
            .filter(|(_, e)| e.value.lexicon_type == lexicon_type)
            .map(|(id, _)| id)
            .collect()
    }

    pub async fn get_entry(&self, id: &str) -> Option<Entry<ParsedLexicon>> {
        if let Some(lex) = self.project.load().lexicons.get(id) {
            return Some(project_entry(lex));
        }
        self.stored().get(id).map(StoredLexicon::entry)
    }

    pub async fn get(&self, id: &str) -> Option<ParsedLexicon> {
        self.get_entry(id).await.map(|e| e.value)
    }

    /// The layer answering for `id` says whether its collection is ingested.
    /// Only a record lexicon can be; the flag means nothing on other types.
    pub fn is_indexed(&self, id: &str) -> bool {
        if let Some(lex) = self.project.load().lexicons.get(id) {
            return lex.parsed.lexicon_type == LexiconType::Record && lex.indexed;
        }
        self.stored()
            .get(id)
            .is_some_and(|s| s.parsed.lexicon_type == LexiconType::Record && s.indexed)
    }

    /// The `key` rule of the record lexicon answering for `id`.
    pub fn record_key_rule(&self, id: &str) -> Option<crate::lexicon::record_key::KeyRule> {
        let rule = |parsed: &ParsedLexicon| {
            (parsed.lexicon_type == LexiconType::Record)
                .then(|| crate::lexicon::record_key::KeyRule::parse(parsed.record_key.as_deref()))
        };
        if let Some(lex) = self.project.load().lexicons.get(id) {
            return rule(&lex.parsed);
        }
        self.stored().get(id).and_then(|s| rule(&s.parsed))
    }

    /// Sorted, so the Jetstream filter and every listing built from it are
    /// stable between calls. A record lexicon installed unindexed is left out:
    /// nothing subscribes to, backfills or counts its collection.
    pub async fn get_record_collections(&self) -> Vec<String> {
        self.ids_of_type(LexiconType::Record)
            .into_iter()
            .filter(|id| self.is_indexed(id))
            .collect()
    }

    /// Every record lexicon's id, indexed or not, sorted. The operator views
    /// list these, so rows held in an unindexed collection can be browsed,
    /// counted and deleted; ingestion uses [`Self::get_record_collections`].
    pub async fn get_record_lexicon_ids(&self) -> Vec<String> {
        self.ids_of_type(LexiconType::Record)
    }

    pub async fn get_queries(&self) -> Vec<String> {
        self.ids_of_type(LexiconType::Query)
    }

    pub async fn get_procedures(&self) -> Vec<String> {
        self.ids_of_type(LexiconType::Procedure)
    }

    pub async fn count(&self) -> usize {
        self.effective().len()
    }

    /// Every lexicon the instance answers for, by id, each from the layer a
    /// read would take it from.
    pub fn all(&self) -> Vec<ParsedLexicon> {
        self.effective().into_values().map(|e| e.value).collect()
    }

    pub async fn get_space_declaration(&self, id: &str) -> Option<ParsedLexicon> {
        self.get(id)
            .await
            .filter(|lex| lex.lexicon_type == LexiconType::Space)
    }

    /// A stored network row, whether or not a project file shadows it: the
    /// row is still the network's to refresh.
    pub async fn get_network(&self, id: &str) -> Option<NetworkLexicon> {
        self.stored()
            .get(id)
            .filter(|s| s.layer == Layer::Network)
            .map(NetworkLexicon::from)
    }

    /// Every stored network row, by id.
    pub async fn network_lexicons(&self) -> Vec<NetworkLexicon> {
        let mut out: Vec<NetworkLexicon> = self
            .stored()
            .values()
            .filter(|s| s.layer == Layer::Network)
            .map(NetworkLexicon::from)
            .collect();
        out.sort_by(|a, b| a.parsed.id.cmp(&b.parsed.id));
        out
    }

    pub async fn count_by_layer(&self) -> BTreeMap<Layer, usize> {
        let mut counts = BTreeMap::new();
        for entry in self.effective().values() {
            *counts.entry(entry.layer).or_insert(0) += 1;
        }
        counts
    }

    /// Stored ids, manual or network, that a project file overrides. The rows
    /// are kept and answer again when the file goes.
    pub fn shadowed(&self) -> Vec<(String, PathBuf)> {
        let project = self.project.load();
        let stored = self.stored();
        project
            .lexicons
            .iter()
            .filter(|(id, _)| stored.contains_key(*id))
            .map(|(id, lex)| (id.clone(), lex.path.clone()))
            .collect()
    }

    /// Refuses an id a project file owns. Writes an operator asks for check
    /// this; writes the network drives do not.
    pub fn check_writable(&self, id: &str) -> Result<(), CatalogError> {
        if let Some(lex) = self.project.load().lexicons.get(id) {
            return Err(CatalogError::ProjectOwned {
                path: lex.path.clone(),
            });
        }
        match self.plugin_owner(id) {
            Some(plugin) => Err(CatalogError::PluginOwned { plugin }),
            None => Ok(()),
        }
    }

    /// The document a stored row holds for `id`, whichever layer answers.
    pub fn stored_json(&self, id: &str) -> Option<Value> {
        self.stored().get(id).map(|s| s.parsed.raw.clone())
    }

    /// The plugin whose row holds `id`.
    pub fn plugin_owner(&self, id: &str) -> Option<String> {
        self.stored().get(id).and_then(|s| s.plugin_id.clone())
    }

    /// Every plugin-owned id, with its plugin.
    pub fn plugin_owned(&self) -> Vec<(String, String)> {
        self.stored()
            .iter()
            .filter_map(|(id, s)| s.plugin_id.clone().map(|plugin| (id.clone(), plugin)))
            .collect()
    }

    /// Who answers for `id`: the project file, else its stored row.
    pub fn holder(&self, id: &str) -> Option<LexiconHolder> {
        if self.project.load().lexicons.contains_key(id) {
            return Some(LexiconHolder::Project);
        }
        let stored = self.stored();
        let s = stored.get(id)?;
        Some(match (&s.plugin_id, s.layer) {
            (Some(plugin), _) => LexiconHolder::Plugin { id: plugin.clone() },
            (None, Layer::Network) => LexiconHolder::Network,
            (None, _) => LexiconHolder::Manual,
        })
    }

    /// Whether the copy of `id` that answers here is `lexicon`, key order
    /// and a schema record's `$type` aside.
    pub fn holds_same(&self, id: &str, lexicon: &Value) -> bool {
        match self.project.load().lexicons.get(id) {
            Some(project) => same_document(&project.parsed.raw, lexicon),
            None => self
                .stored()
                .get(id)
                .is_some_and(|s| same_document(&s.parsed.raw, lexicon)),
        }
    }

    /// The copy of `id` that answers here: a project file's, else a stored
    /// row's.
    pub fn held_document(&self, id: &str) -> Option<Value> {
        match self.project.load().lexicons.get(id) {
            Some(project) => Some(project.parsed.raw.clone()),
            None => self.stored().get(id).map(|s| s.parsed.raw.clone()),
        }
    }

    /// The revision of the operator's own copy of `id`.
    pub fn manual_revision(&self, id: &str) -> Option<i32> {
        self.stored()
            .get(id)
            .filter(|s| s.layer == Layer::Manual)
            .map(|s| s.parsed.revision)
    }

    /// Whether `plugin`'s uninstall kept `id`, untouched since.
    pub fn kept_from(&self, id: &str, plugin: &PluginOrigin) -> bool {
        self.stored()
            .get(id)
            .is_some_and(|s| s.kept_from.as_ref() == Some(plugin))
    }

    /// Whether installing `plugin` with its copy `lexicon` takes back the row
    /// its uninstall kept: only from a registry, and only when that copy is
    /// the kept one or extends it.
    pub fn reclaims(&self, id: &str, plugin: &PluginOrigin, lexicon: &Value) -> bool {
        plugin.publisher_did.is_some()
            && !self.project.load().lexicons.contains_key(id)
            && self.stored().get(id).is_some_and(|s| {
                s.kept_from.as_ref() == Some(plugin)
                    && matches!(
                        compat::compare(&s.parsed.raw, lexicon),
                        LexiconMatch::Compatible(
                            Compatibility::Identical
                                | Compatibility::Equivalent
                                | Compatibility::Extends
                        )
                    )
            })
    }

    /// Whether a source other than `plugin` holds `id`: a project file, a
    /// stored row it can't take back with `lexicon`, or another plugin.
    pub fn held_by_other_than(&self, id: &str, plugin: &PluginOrigin, lexicon: &Value) -> bool {
        if self.project.load().lexicons.contains_key(id) {
            return true;
        }
        let other = self
            .stored()
            .get(id)
            .is_some_and(|s| s.plugin_id.as_ref() != Some(&plugin.plugin_id));
        other && !self.reclaims(id, plugin, lexicon)
    }

    /// Stores `plugin`'s copy of a lexicon it ships, indexed unless the
    /// operator has turned that off, taking back one its uninstall kept.
    /// `None` when another source holds the id.
    pub async fn put_plugin(
        &self,
        db: &AnyPool,
        backend: DatabaseBackend,
        plugin: &PluginOrigin,
        lexicon_json: Value,
    ) -> Result<Option<i32>, CatalogError> {
        let lexicon = LexiconWrite {
            lexicon_json,
            backfill: true,
            token_cost: None,
            authority_did: None,
            indexed: true,
            rate_limited: true,
        };
        let id = lexicon.id()?;
        let mut parsed = lexicon.parse(1)?;
        let _gate = self.write_gate.lock().await;
        let reclaim = self.reclaims(&id, plugin, &lexicon.lexicon_json);
        let Some(revision) =
            lexicon_rows::upsert_plugin(db, backend, &id, &lexicon.lexicon_json, plugin, reclaim)
                .await?
        else {
            return Ok(None);
        };
        parsed.revision = revision;
        let indexed = match self.stored().get(&id) {
            Some(current) => {
                parsed.token_cost = current.parsed.token_cost;
                parsed.rate_limited = current.parsed.rate_limited;
                current.indexed
            }
            None => true,
        };
        self.stored_mut().insert(
            id,
            StoredLexicon {
                parsed,
                layer: Layer::Plugin,
                authority_did: None,
                indexed,
                plugin_id: Some(plugin.plugin_id.clone()),
                plugin_dropped: false,
                kept_from: None,
                declared_by: None,
            },
        );
        Ok(Some(revision))
    }

    /// Changes the settings of a lexicon a plugin owns. Its document is the
    /// plugin's, so one that differs from the stored copy is refused.
    pub async fn put_plugin_settings(
        &self,
        db: &AnyPool,
        backend: DatabaseBackend,
        plugin_id: &str,
        lexicon: LexiconWrite,
    ) -> Result<i32, CatalogError> {
        let id = lexicon.id()?;
        let plugin = plugin_id.to_string();
        let _gate = self.write_gate.lock().await;
        let Some(mut stored) = self
            .stored()
            .get(&id)
            .filter(|s| s.plugin_id.as_deref() == Some(plugin_id))
            .cloned()
        else {
            return Err(CatalogError::Invalid(format!(
                "'{id}' is not a lexicon the plugin '{plugin}' owns"
            )));
        };
        if stored.parsed.raw != lexicon.lexicon_json {
            return Err(CatalogError::PluginOwned { plugin });
        }
        let Some(revision) =
            lexicon_rows::update_plugin_settings(db, backend, &id, plugin_id, &lexicon).await?
        else {
            return Err(CatalogError::PluginOwned { plugin });
        };
        stored.parsed.revision = revision;
        stored.parsed.token_cost = lexicon.token_cost.map(|c| c as u32);
        stored.parsed.rate_limited = lexicon.rate_limited;
        stored.indexed = lexicon.indexed;
        self.stored_mut().insert(id, stored);
        Ok(revision)
    }

    /// Hands `plugin`'s row for `id` to the operator as a manual row, which
    /// `plugin` takes back if it is installed again before anything else
    /// writes it.
    pub async fn adopt_plugin(
        &self,
        db: &AnyPool,
        backend: DatabaseBackend,
        id: &str,
        plugin: &PluginOrigin,
    ) -> Result<bool, CatalogError> {
        let _gate = self.write_gate.lock().await;
        let adopted = lexicon_rows::adopt_plugin(db, backend, id, plugin).await?;
        if adopted && let Some(stored) = self.stored_mut().get_mut(id) {
            stored.layer = Layer::Manual;
            stored.plugin_id = None;
            stored.plugin_dropped = false;
            stored.kept_from = Some(plugin.clone());
        }
        Ok(adopted)
    }

    /// Hands `from`'s row for `id` to `to`, with `to`'s copy of the lexicon
    /// and the row's settings. `false` when `from` does not own `id`.
    pub async fn hand_plugin(
        &self,
        db: &AnyPool,
        backend: DatabaseBackend,
        id: &str,
        from: &str,
        to: &str,
        lexicon_json: Value,
    ) -> Result<bool, CatalogError> {
        let mut parsed = ParsedLexicon::parse(lexicon_json.clone(), 1, None)
            .map_err(|e| CatalogError::Invalid(format!("failed to parse lexicon: {e}")))?;
        let _gate = self.write_gate.lock().await;
        let Some(revision) =
            lexicon_rows::hand_plugin(db, backend, id, from, to, &lexicon_json).await?
        else {
            return Ok(false);
        };
        if let Some(stored) = self.stored_mut().get_mut(id) {
            parsed.revision = revision;
            parsed.token_cost = stored.parsed.token_cost;
            parsed.rate_limited = stored.parsed.rate_limited;
            stored.parsed = parsed;
            stored.plugin_id = Some(to.to_string());
            stored.plugin_dropped = false;
        }
        Ok(true)
    }

    /// Gives the stored row for `id` to `to` in place, with `lexicon_json`
    /// and the row's settings, so its collection stays tracked throughout.
    /// Only a manual or network row, or one of `from` when given; `false`
    /// when there is none.
    pub async fn hand_row(
        &self,
        db: &AnyPool,
        backend: DatabaseBackend,
        id: &str,
        from: Option<Layer>,
        to: &PluginOrigin,
        lexicon_json: Value,
    ) -> Result<bool, CatalogError> {
        let mut parsed = ParsedLexicon::parse(lexicon_json.clone(), 1, None)
            .map_err(|e| CatalogError::Invalid(format!("failed to parse lexicon: {e}")))?;
        let _gate = self.write_gate.lock().await;
        let Some(revision) = lexicon_rows::hand_row(
            db,
            backend,
            id,
            from.map(Layer::as_str),
            &to.plugin_id,
            &lexicon_json,
        )
        .await?
        else {
            return Ok(false);
        };
        if let Some(stored) = self.stored_mut().get_mut(id) {
            parsed.revision = revision;
            parsed.token_cost = stored.parsed.token_cost;
            parsed.rate_limited = stored.parsed.rate_limited;
            stored.parsed = parsed;
            stored.layer = Layer::Plugin;
            stored.authority_did = None;
            stored.plugin_id = Some(to.plugin_id.clone());
            stored.plugin_dropped = false;
            stored.kept_from = None;
        }
        Ok(true)
    }

    /// Stores `plugin`'s row for an id no row holds, with `lexicon`'s
    /// settings, in one write. `None` when a row already holds it.
    pub async fn insert_plugin(
        &self,
        db: &AnyPool,
        backend: DatabaseBackend,
        plugin: &PluginOrigin,
        lexicon: LexiconWrite,
    ) -> Result<Option<i32>, CatalogError> {
        let id = lexicon.id()?;
        let mut parsed = lexicon.parse(1)?;
        let _gate = self.write_gate.lock().await;
        let Some(revision) =
            lexicon_rows::insert_plugin(db, backend, &id, &plugin.plugin_id, &lexicon).await?
        else {
            return Ok(None);
        };
        parsed.revision = revision;
        self.stored_mut().insert(
            id,
            StoredLexicon {
                parsed,
                layer: Layer::Plugin,
                authority_did: None,
                indexed: lexicon.indexed,
                plugin_id: Some(plugin.plugin_id.clone()),
                plugin_dropped: false,
                kept_from: None,
                declared_by: None,
            },
        );
        Ok(Some(revision))
    }

    /// Marks `plugin_id`'s row for `id` as one the plugin no longer ships.
    /// It stays the plugin's, and in use, until the operator keeps or
    /// removes it.
    pub async fn mark_plugin_dropped(
        &self,
        db: &AnyPool,
        backend: DatabaseBackend,
        id: &str,
        plugin_id: &str,
    ) -> Result<bool, CatalogError> {
        let _gate = self.write_gate.lock().await;
        let marked = lexicon_rows::mark_plugin_dropped(db, backend, id, plugin_id).await?;
        if marked && let Some(stored) = self.stored_mut().get_mut(id) {
            stored.plugin_dropped = true;
        }
        Ok(marked)
    }

    /// The ids `plugin_id` owns and no longer ships, sorted.
    pub fn plugin_dropped_ids(&self, plugin_id: &str) -> Vec<String> {
        let mut ids: Vec<String> = self
            .stored()
            .iter()
            .filter(|(_, s)| s.plugin_dropped && s.plugin_id.as_deref() == Some(plugin_id))
            .map(|(id, _)| id.clone())
            .collect();
        ids.sort();
        ids
    }

    /// Whether `id` is a plugin's row that the plugin no longer ships.
    pub fn plugin_dropped(&self, id: &str) -> bool {
        self.stored().get(id).is_some_and(|s| s.plugin_dropped)
    }

    pub async fn remove_plugin(
        &self,
        db: &AnyPool,
        backend: DatabaseBackend,
        id: &str,
        plugin_id: &str,
    ) -> Result<bool, CatalogError> {
        let _gate = self.write_gate.lock().await;
        let removed = lexicon_rows::delete_plugin(db, backend, id, plugin_id).await?;
        if removed {
            self.stored_mut().remove(id);
        }
        Ok(removed)
    }

    /// The ids `plugin_id`'s rows hold, sorted.
    pub async fn owned_by_plugin(
        &self,
        db: &AnyPool,
        backend: DatabaseBackend,
        plugin_id: &str,
    ) -> Result<Vec<String>, CatalogError> {
        Ok(lexicon_rows::owned_by_plugin(db, backend, plugin_id).await?)
    }

    pub async fn put_manual(
        &self,
        db: &AnyPool,
        backend: DatabaseBackend,
        lexicon: LexiconWrite,
    ) -> Result<i32, CatalogError> {
        let id = lexicon.id()?;
        self.check_writable(&id)?;
        let mut parsed = lexicon.parse(1)?;
        let _gate = self.write_gate.lock().await;
        let revision = lexicon_rows::upsert_manual(db, backend, &id, &lexicon).await?;
        parsed.revision = revision;
        self.stored_mut().insert(
            id,
            StoredLexicon {
                parsed,
                layer: Layer::Manual,
                authority_did: None,
                indexed: lexicon.indexed,
                plugin_id: None,
                plugin_dropped: false,
                kept_from: None,
                declared_by: None,
            },
        );
        Ok(revision)
    }

    /// Replaces the document of the operator's own copy of `id`, keeping its
    /// settings, while it is still at `revision`. `false` when it isn't.
    pub async fn update_manual_document(
        &self,
        db: &AnyPool,
        backend: DatabaseBackend,
        id: &str,
        revision: i32,
        lexicon_json: Value,
    ) -> Result<bool, CatalogError> {
        let _gate = self.write_gate.lock().await;
        let Some(old) = self
            .stored()
            .get(id)
            .filter(|s| s.layer == Layer::Manual)
            .map(|s| (s.parsed.token_cost, s.parsed.rate_limited))
        else {
            return Ok(false);
        };
        let mut parsed = ParsedLexicon::parse(lexicon_json.clone(), revision, old.0)
            .map_err(|e| CatalogError::Invalid(format!("failed to parse lexicon: {e}")))?;
        parsed.rate_limited = old.1;
        let Some(revision) =
            lexicon_rows::update_manual_document(db, backend, id, revision, &lexicon_json).await?
        else {
            return Ok(false);
        };
        parsed.revision = revision;
        if let Some(stored) = self
            .stored_mut()
            .get_mut(id)
            .filter(|s| s.layer == Layer::Manual)
        {
            stored.parsed = parsed;
            stored.kept_from = None;
        }
        Ok(true)
    }

    pub async fn put_network(
        &self,
        db: &AnyPool,
        backend: DatabaseBackend,
        expected_id: &str,
        lexicon: LexiconWrite,
    ) -> Result<i32, CatalogError> {
        let id = lexicon.id()?;
        if id != expected_id {
            return Err(CatalogError::Invalid(format!(
                "the lexicon for '{expected_id}' declares the id '{id}'"
            )));
        }
        self.check_writable(&id)?;
        self.write_network(db, backend, id, lexicon).await
    }

    /// [`Self::put_network`] over `plugin_id`'s row, once the plugins
    /// relying on it are known to be able to use the network's copy. `None`
    /// when the row is no longer that plugin's.
    pub async fn put_network_over_plugin(
        &self,
        db: &AnyPool,
        backend: DatabaseBackend,
        expected_id: &str,
        lexicon: LexiconWrite,
        plugin_id: &str,
        declared_by: Option<&str>,
    ) -> Result<Option<i32>, CatalogError> {
        let id = self.network_id(expected_id, &lexicon)?;
        if let Some(lex) = self.project.load().lexicons.get(&id) {
            return Err(CatalogError::ProjectOwned {
                path: lex.path.clone(),
            });
        }
        let authority_did = network_authority(&lexicon)?;
        let parsed = lexicon.parse(1)?;
        let _gate = self.write_gate.lock().await;
        let written = lexicon_rows::network_over_plugin(
            db,
            backend,
            &id,
            &lexicon,
            &authority_did,
            plugin_id,
            declared_by,
        )
        .await?;
        Ok(written.inspect(|&revision| {
            self.remember_network(id, parsed, revision, &lexicon, authority_did, declared_by);
        }))
    }

    /// Tracks the network lexicon `expected_id` for `plugin_id`'s
    /// declaration. `None` when another row already has the id.
    pub async fn track_network(
        &self,
        db: &AnyPool,
        backend: DatabaseBackend,
        expected_id: &str,
        lexicon: LexiconWrite,
        plugin_id: &str,
    ) -> Result<Option<i32>, CatalogError> {
        let id = self.network_id(expected_id, &lexicon)?;
        self.check_writable(&id)?;
        let authority_did = network_authority(&lexicon)?;
        let parsed = lexicon.parse(1)?;
        let _gate = self.write_gate.lock().await;
        let written =
            lexicon_rows::insert_network(db, backend, &id, &lexicon, &authority_did, plugin_id)
                .await?;
        Ok(written.inspect(|&revision| {
            self.remember_network(
                id,
                parsed,
                revision,
                &lexicon,
                authority_did,
                Some(plugin_id),
            );
        }))
    }

    /// Forgets that `plugin_id`'s declarations tracked any network row, as
    /// once it is removed: the rows are the operator's from then on.
    pub async fn forget_declarer(
        &self,
        db: &AnyPool,
        backend: DatabaseBackend,
        plugin_id: &str,
    ) -> Result<(), CatalogError> {
        let _gate = self.write_gate.lock().await;
        lexicon_rows::forget_declarer(db, backend, plugin_id).await?;
        for stored in self.stored_mut().values_mut() {
            if stored.declared_by.as_deref() == Some(plugin_id) {
                stored.declared_by = None;
            }
        }
        Ok(())
    }

    /// The plugin whose declaration first tracked the network row for `id`.
    pub fn declared_by(&self, id: &str) -> Option<String> {
        self.stored()
            .get(id)
            .filter(|s| s.layer == Layer::Network)
            .and_then(|s| s.declared_by.clone())
    }

    fn network_id(
        &self,
        expected_id: &str,
        lexicon: &LexiconWrite,
    ) -> Result<String, CatalogError> {
        let id = lexicon.id()?;
        if id != expected_id {
            return Err(CatalogError::Invalid(format!(
                "the lexicon for '{expected_id}' declares the id '{id}'"
            )));
        }
        Ok(id)
    }

    fn remember_network(
        &self,
        id: String,
        mut parsed: ParsedLexicon,
        revision: i32,
        lexicon: &LexiconWrite,
        authority_did: String,
        declared_by: Option<&str>,
    ) {
        parsed.revision = revision;
        self.stored_mut().insert(
            id,
            StoredLexicon {
                parsed,
                layer: Layer::Network,
                authority_did: Some(authority_did),
                indexed: lexicon.indexed,
                plugin_id: None,
                plugin_dropped: false,
                kept_from: None,
                declared_by: declared_by.map(String::from),
            },
        );
    }

    async fn write_network(
        &self,
        db: &AnyPool,
        backend: DatabaseBackend,
        id: String,
        lexicon: LexiconWrite,
    ) -> Result<i32, CatalogError> {
        let authority_did = network_authority(&lexicon)?;
        let parsed = lexicon.parse(1)?;
        let _gate = self.write_gate.lock().await;
        let revision =
            lexicon_rows::upsert_network(db, backend, &id, &lexicon, &authority_did).await?;
        let declared_by = self.declared_by(&id);
        self.remember_network(
            id,
            parsed,
            revision,
            &lexicon,
            authority_did,
            declared_by.as_deref(),
        );
        Ok(revision)
    }

    /// Holds `pending` on the network row for `id` instead of applying it.
    pub async fn hold_network(
        &self,
        db: &AnyPool,
        backend: DatabaseBackend,
        id: &str,
        pending: &crate::plugin::claims::PendingUpdate,
    ) -> Result<bool, NetworkWriteError> {
        use crate::plugin::claims::PendingUpdate;
        let lexicon = match pending {
            PendingUpdate::Update { lexicon, .. } => Some(lexicon),
            PendingUpdate::Authority { lexicon, .. } => lexicon.as_ref(),
            PendingUpdate::Delete { .. } => None,
        };
        if let Some(declared) = lexicon.map(|l| l.get("id").and_then(Value::as_str))
            && declared != Some(id)
        {
            return Err(NetworkWriteError::Invalid(format!(
                "the update held for '{id}' declares the id '{}'",
                declared.unwrap_or_default()
            )));
        }
        let value = serde_json::to_string(pending)
            .map_err(|e| NetworkWriteError::Invalid(e.to_string()))?;
        Ok(lexicon_rows::set_pending(db, backend, id, Some(&value)).await?)
    }

    /// The update held on the network row for `id`.
    pub async fn pending_network(
        &self,
        db: &AnyPool,
        backend: DatabaseBackend,
        id: &str,
    ) -> Result<Option<crate::plugin::claims::PendingUpdate>, CatalogError> {
        Ok(lexicon_rows::pending(db, backend, id)
            .await?
            .and_then(|p| serde_json::from_value(p).ok()))
    }

    /// Drops the update held on the network row for `id`.
    pub async fn clear_pending_network(
        &self,
        db: &AnyPool,
        backend: DatabaseBackend,
        id: &str,
    ) -> Result<bool, CatalogError> {
        Ok(lexicon_rows::set_pending(db, backend, id, None).await?)
    }

    /// Replaces a network row's document, keeping its other settings and an
    /// authority change held on it. `None` when no network row has this id. A row memory could not load is read
    /// from the table, so refreshing it repairs it.
    pub async fn refresh_network(
        &self,
        db: &AnyPool,
        backend: DatabaseBackend,
        id: &str,
        lexicon_json: Value,
    ) -> Result<Option<i32>, NetworkWriteError> {
        let declared = lexicon_json.get("id").and_then(Value::as_str);
        if declared != Some(id) {
            return Err(NetworkWriteError::Invalid(format!(
                "the lexicon for '{id}' declares the id {}",
                declared.map_or("nothing".to_string(), |d| format!("'{d}'"))
            )));
        }
        let _gate = self.write_gate.lock().await;
        let current = match self.get_network(id).await {
            Some(current) => current,
            None => match self.unloaded_network_row(db, backend, id).await? {
                Some(current) => current,
                None => return Ok(None),
            },
        };
        let mut parsed =
            ParsedLexicon::parse(lexicon_json.clone(), 1, current.parsed.token_cost)
                .map_err(|e| NetworkWriteError::Invalid(format!("failed to parse lexicon: {e}")))?;
        parsed.rate_limited = current.parsed.rate_limited;
        let Some(revision) = crate::db::retry_on_busy(|| {
            lexicon_rows::refresh_network(db, backend, id, &lexicon_json)
        })
        .await?
        else {
            return Ok(None);
        };
        parsed.revision = revision;
        let declared_by = self.declared_by(id);
        self.stored_mut().insert(
            id.to_string(),
            StoredLexicon {
                parsed,
                layer: Layer::Network,
                authority_did: current.authority_did,
                indexed: current.indexed,
                plugin_id: None,
                plugin_dropped: false,
                kept_from: None,
                declared_by,
            },
        );
        Ok(Some(revision))
    }

    /// Points a network row at `resolved`, the DID its NSID resolves to now,
    /// when it names another. `true` when it changed.
    pub async fn align_network_authority(
        &self,
        db: &AnyPool,
        backend: DatabaseBackend,
        id: &str,
        resolved: &str,
    ) -> Result<bool, NetworkWriteError> {
        let changed = self
            .set_network_authority(db, backend, id, Some(resolved))
            .await?;
        if let Some(stored) = &changed {
            tracing::warn!(
                nsid = id,
                stored = stored.as_deref().unwrap_or("none"),
                resolved,
                "network lexicon authority changed; following the DID its NSID resolves to"
            );
        }
        Ok(changed.is_some())
    }

    /// Clears a network row's authority, for an NSID that no longer resolves
    /// to one, so no schema event applies to it. The DID it had, when it had
    /// one.
    pub async fn clear_network_authority(
        &self,
        db: &AnyPool,
        backend: DatabaseBackend,
        id: &str,
    ) -> Result<Option<String>, NetworkWriteError> {
        Ok(self
            .set_network_authority(db, backend, id, None)
            .await?
            .flatten())
    }

    /// Sets a network row's authority to `did` when it differs. The one it
    /// replaced, when it changed.
    async fn set_network_authority(
        &self,
        db: &AnyPool,
        backend: DatabaseBackend,
        id: &str,
        did: Option<&str>,
    ) -> Result<Option<Option<String>>, NetworkWriteError> {
        let _gate = self.write_gate.lock().await;
        let stored = match self.get_network(id).await {
            Some(current) => current.authority_did,
            None => match self.unloaded_network_row(db, backend, id).await? {
                Some(current) => current.authority_did,
                None => return Ok(None),
            },
        };
        if stored.as_deref() == did {
            return Ok(None);
        }
        if crate::db::retry_on_busy(|| lexicon_rows::set_network_authority(db, backend, id, did))
            .await?
            .is_none()
        {
            return Ok(None);
        }
        if let Some(row) = self.stored_mut().get_mut(id) {
            row.authority_did = did.map(str::to_string);
        }
        Ok(Some(stored))
    }

    /// The settings of a network row that is in the table but not in memory,
    /// because its document no longer parsed when memory loaded.
    async fn unloaded_network_row(
        &self,
        db: &AnyPool,
        backend: DatabaseBackend,
        id: &str,
    ) -> Result<Option<NetworkLexicon>, NetworkWriteError> {
        let Some(row) = lexicon_rows::get_full(db, backend, id).await? else {
            return Ok(None);
        };
        if row.source != "network" {
            return Ok(None);
        }
        // A placeholder document: the caller replaces it, and only the row's
        // settings are read from it.
        let mut placeholder = ParsedLexicon::parse(
            serde_json::json!({"lexicon": 1, "id": id, "defs": {}}),
            row.revision,
            row.token_cost.map(|c| c as u32),
        )
        .map_err(|e| NetworkWriteError::Invalid(format!("failed to parse lexicon: {e}")))?;
        placeholder.rate_limited = row.rate_limited;
        Ok(Some(NetworkLexicon {
            parsed: placeholder,
            authority_did: row.authority_did,
            indexed: row.indexed,
        }))
    }

    pub async fn remove(
        &self,
        db: &AnyPool,
        backend: DatabaseBackend,
        id: &str,
    ) -> Result<bool, CatalogError> {
        self.check_writable(id)?;
        let _gate = self.write_gate.lock().await;
        let removed = lexicon_rows::delete(db, backend, id).await? > 0;
        if removed {
            self.stored_mut().remove(id);
        }
        Ok(removed)
    }

    /// Drops a network row and leaves a manual one alone. On an error memory
    /// is left alone too, so it and the table still agree.
    pub async fn remove_network(
        &self,
        db: &AnyPool,
        backend: DatabaseBackend,
        id: &str,
    ) -> Result<bool, NetworkWriteError> {
        let _gate = self.write_gate.lock().await;
        let removed =
            crate::db::retry_on_busy(|| lexicon_rows::delete_network(db, backend, id)).await? > 0;
        if removed {
            self.stored_mut().remove(id);
        }
        Ok(removed)
    }

    /// Every stored row plus every project lexicon, by id. Rows come from the
    /// table rather than memory, so a row too broken to load is still listed.
    pub async fn list(
        &self,
        db: &AnyPool,
        backend: DatabaseBackend,
    ) -> Result<Vec<LexiconListing>, CatalogError> {
        let project = self.project.load_full();
        let mut out: BTreeMap<String, LexiconListing> = BTreeMap::new();
        for row in lexicon_rows::list_full(db, backend).await? {
            out.insert(row.id.clone(), LexiconListing::from_row(row));
        }
        for (id, lex) in &project.lexicons {
            let shadows_stored = out.contains_key(id);
            out.insert(
                id.clone(),
                LexiconListing::from_project(lex, shadows_stored),
            );
        }
        Ok(out.into_values().collect())
    }

    /// The stored network rows, shadowed or not, since each is the network's
    /// to refresh or stop watching.
    pub async fn list_network(
        &self,
        db: &AnyPool,
        backend: DatabaseBackend,
    ) -> Result<Vec<LexiconListing>, CatalogError> {
        Ok(lexicon_rows::list_full(db, backend)
            .await?
            .into_iter()
            .filter(|row| row.source == "network")
            .map(LexiconListing::from_row)
            .collect())
    }

    pub async fn get_listing(
        &self,
        db: &AnyPool,
        backend: DatabaseBackend,
        id: &str,
    ) -> Result<Option<LexiconListing>, CatalogError> {
        let project = self.project.load_full();
        let row = lexicon_rows::get_full(db, backend, id).await?;
        Ok(match project.lexicons.get(id) {
            Some(lex) => Some(LexiconListing::from_project(lex, row.is_some())),
            None => row.map(LexiconListing::from_row),
        })
    }

    /// Puts a lexicon in memory as a manual entry with no row, for tests that
    /// exercise readers rather than storage.
    #[cfg(test)]
    pub(crate) async fn upsert(&self, parsed: ParsedLexicon) {
        self.upsert_with(parsed, true);
    }

    /// [`Self::upsert`] for a lexicon installed without indexing.
    #[cfg(test)]
    pub(crate) async fn upsert_unindexed(&self, parsed: ParsedLexicon) {
        self.upsert_with(parsed, false);
    }

    #[cfg(test)]
    fn upsert_with(&self, parsed: ParsedLexicon, indexed: bool) {
        self.stored_mut().insert(
            parsed.id.clone(),
            StoredLexicon {
                parsed,
                layer: Layer::Manual,
                authority_did: None,
                indexed,
                plugin_id: None,
                plugin_dropped: false,
                kept_from: None,
                declared_by: None,
            },
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    use crate::project::{ProjectLexicon, ProjectSnapshot, shared_empty};
    use std::path::PathBuf;
    use std::sync::Arc;

    #[test]
    fn a_schema_records_type_does_not_make_a_copy_differ() {
        let shipped = json!({"lexicon": 1, "id": "a.b.c", "defs": {}});
        let fetched =
            json!({"$type": "com.atproto.lexicon.schema", "defs": {}, "id": "a.b.c", "lexicon": 1});
        assert!(same_document(&shipped, &fetched));
        let changed = json!({"lexicon": 1, "id": "a.b.c", "defs": {}, "description": "x"});
        assert!(!same_document(&shipped, &changed));
    }

    use crate::catalog::CatalogError;

    fn record_lexicon_json() -> Value {
        json!({
            "lexicon": 1,
            "id": "games.gamesgamesgamesgames.game",
            "defs": {
                "main": {
                    "type": "record",
                    "key": "tid",
                    "record": {
                        "type": "object",
                        "properties": {
                            "title": { "type": "string" }
                        }
                    }
                }
            }
        })
    }

    fn query_lexicon_json() -> Value {
        json!({
            "lexicon": 1,
            "id": "games.gamesgamesgamesgames.listGames",
            "defs": {
                "main": {
                    "type": "query",
                    "parameters": {
                        "type": "params",
                        "properties": {
                            "limit": { "type": "integer" }
                        }
                    },
                    "output": {
                        "encoding": "application/json"
                    }
                }
            }
        })
    }

    fn procedure_lexicon_json() -> Value {
        json!({
            "lexicon": 1,
            "id": "games.gamesgamesgamesgames.createGame",
            "defs": {
                "main": {
                    "type": "procedure",
                    "input": {
                        "encoding": "application/json"
                    },
                    "output": {
                        "encoding": "application/json"
                    }
                }
            }
        })
    }

    fn definitions_lexicon_json() -> Value {
        json!({
            "lexicon": 1,
            "id": "games.gamesgamesgamesgames.defs",
            "defs": {
                "genre": {
                    "type": "string",
                    "knownValues": ["action", "rpg"]
                }
            }
        })
    }

    fn space_declaration_lexicon_json() -> Value {
        json!({
            "lexicon": 1,
            "id": "com.example.forum",
            "defs": {
                "main": {
                    "type": "space",
                    "key": "slug",
                    "name": "Forum",
                    "collections": [
                        "com.example.forum.post",
                        "com.example.forum.comment"
                    ]
                }
            }
        })
    }

    fn parse(json: Value, revision: i32) -> ParsedLexicon {
        ParsedLexicon::parse(json, revision, None).unwrap()
    }

    fn snapshot_with(lexicons: &[(Value, &str)]) -> ProjectSnapshot {
        let mut snap = ProjectSnapshot::empty();
        for (json, path) in lexicons {
            let parsed = parse(json.clone(), 0);
            snap.lexicons.insert(
                parsed.id.clone(),
                ProjectLexicon {
                    parsed,
                    path: PathBuf::from(path),
                    backfill: false,
                    indexed: true,
                },
            );
        }
        snap
    }

    #[tokio::test]
    async fn catalog_new_is_empty() {
        let reg = LexiconCatalog::detached();
        assert_eq!(reg.count().await, 0);
    }

    #[tokio::test]
    async fn catalog_upsert_and_get() {
        let reg = LexiconCatalog::detached();
        reg.upsert(parse(record_lexicon_json(), 1)).await;
        let got = reg.get("games.gamesgamesgamesgames.game").await;
        assert!(got.is_some());
        assert_eq!(got.unwrap().lexicon_type, LexiconType::Record);
    }

    #[tokio::test]
    async fn catalog_upsert_replaces() {
        let reg = LexiconCatalog::detached();
        reg.upsert(parse(record_lexicon_json(), 1)).await;
        reg.upsert(parse(record_lexicon_json(), 5)).await;
        assert_eq!(reg.count().await, 1);
        assert_eq!(
            reg.get("games.gamesgamesgamesgames.game")
                .await
                .unwrap()
                .revision,
            5
        );
    }

    #[tokio::test]
    async fn catalog_get_nonexistent() {
        let reg = LexiconCatalog::detached();
        assert!(reg.get("nonexistent").await.is_none());
    }

    #[tokio::test]
    async fn catalog_type_filtered_collections() {
        let reg = LexiconCatalog::detached();
        reg.upsert(parse(record_lexicon_json(), 1)).await;
        reg.upsert(parse(query_lexicon_json(), 1)).await;
        reg.upsert(parse(procedure_lexicon_json(), 1)).await;
        reg.upsert(parse(definitions_lexicon_json(), 1)).await;

        assert_eq!(reg.count().await, 4);
        assert_eq!(
            reg.get_record_collections().await,
            vec!["games.gamesgamesgamesgames.game".to_string()]
        );
        assert_eq!(
            reg.get_queries().await,
            vec!["games.gamesgamesgamesgames.listGames".to_string()]
        );
        assert_eq!(
            reg.get_procedures().await,
            vec!["games.gamesgamesgamesgames.createGame".to_string()]
        );
    }

    #[tokio::test]
    async fn catalog_get_space_declaration() {
        let reg = LexiconCatalog::detached();
        reg.upsert(parse(space_declaration_lexicon_json(), 1)).await;

        let decl = reg.get_space_declaration("com.example.forum").await;
        assert!(decl.is_some());
        assert_eq!(
            decl.unwrap().space_collections,
            Some(vec![
                "com.example.forum.post".to_string(),
                "com.example.forum.comment".to_string()
            ])
        );
        assert!(reg.get_space_declaration("nonexistent").await.is_none());
    }

    #[tokio::test]
    async fn catalog_get_space_declaration_excludes_non_space_types() {
        let reg = LexiconCatalog::detached();
        reg.upsert(parse(record_lexicon_json(), 1)).await;
        assert!(
            reg.get_space_declaration("games.gamesgamesgamesgames.game")
                .await
                .is_none()
        );
    }

    #[tokio::test]
    async fn every_lexicon_is_listed_once_from_the_layer_a_read_takes() {
        let project = shared_empty();
        let catalog = LexiconCatalog::new(project.clone());
        catalog.upsert(parse(record_lexicon_json(), 3)).await;
        catalog.upsert(parse(query_lexicon_json(), 1)).await;
        project.store(Arc::new(snapshot_with(&[(
            record_lexicon_json(),
            "src/lexicons/games/gamesgamesgamesgames/game.json",
        )])));

        let all = catalog.all();
        let ids: Vec<(&str, i32)> = all.iter().map(|l| (l.id.as_str(), l.revision)).collect();
        // The project's copy (revision 0) answers for the id both layers hold.
        assert_eq!(
            ids,
            [
                ("games.gamesgamesgamesgames.game", 0),
                ("games.gamesgamesgamesgames.listGames", 1),
            ]
        );
    }

    #[tokio::test]
    async fn a_project_file_answers_ahead_of_a_stored_row_until_it_goes() {
        let project = shared_empty();
        let catalog = LexiconCatalog::new(project.clone());
        catalog.upsert(parse(record_lexicon_json(), 3)).await;

        project.store(Arc::new(snapshot_with(&[(
            record_lexicon_json(),
            "src/lexicons/games/gamesgamesgamesgames/game.json",
        )])));
        let entry = catalog
            .get_entry("games.gamesgamesgamesgames.game")
            .await
            .unwrap();
        assert_eq!(entry.layer, Layer::Project);
        assert_eq!(
            entry.path.as_deref(),
            Some(std::path::Path::new(
                "src/lexicons/games/gamesgamesgamesgames/game.json"
            ))
        );
        assert_eq!(entry.value.revision, 0);

        project.store(Arc::new(ProjectSnapshot::empty()));
        let entry = catalog
            .get_entry("games.gamesgamesgamesgames.game")
            .await
            .unwrap();
        assert_eq!(entry.layer, Layer::Manual);
        assert_eq!(entry.value.revision, 3);
        assert!(entry.path.is_none());
    }

    #[tokio::test]
    async fn record_collections_list_each_id_once_sorted_across_layers() {
        let project = shared_empty();
        let catalog = LexiconCatalog::new(project.clone());
        catalog.upsert(parse(record_lexicon_json(), 1)).await;
        let mut other = record_lexicon_json();
        other["id"] = json!("aaa.example.first");
        project.store(Arc::new(snapshot_with(&[
            (record_lexicon_json(), "src/lexicons/game.json"),
            (other, "src/lexicons/first.json"),
            (query_lexicon_json(), "src/lexicons/list.json"),
        ])));

        assert_eq!(
            catalog.get_record_collections().await,
            vec![
                "aaa.example.first".to_string(),
                "games.gamesgamesgamesgames.game".to_string()
            ]
        );
        assert_eq!(
            catalog.get_queries().await,
            vec!["games.gamesgamesgamesgames.listGames".to_string()]
        );
        assert_eq!(catalog.count().await, 3);
    }

    #[tokio::test]
    async fn shadowed_names_stored_ids_a_project_file_overrides() {
        let project = shared_empty();
        let catalog = LexiconCatalog::new(project.clone());
        catalog.upsert(parse(record_lexicon_json(), 1)).await;
        catalog.upsert(parse(query_lexicon_json(), 1)).await;
        project.store(Arc::new(snapshot_with(&[
            (record_lexicon_json(), "src/lexicons/game.json"),
            (procedure_lexicon_json(), "src/lexicons/create.json"),
        ])));

        assert_eq!(
            catalog.shadowed(),
            vec![(
                "games.gamesgamesgamesgames.game".to_string(),
                PathBuf::from("src/lexicons/game.json")
            )]
        );
    }

    #[tokio::test]
    async fn count_by_layer_counts_each_id_under_the_layer_that_answers_it() {
        let project = shared_empty();
        let catalog = LexiconCatalog::new(project.clone());
        catalog.upsert(parse(record_lexicon_json(), 1)).await;
        catalog.upsert(parse(query_lexicon_json(), 1)).await;
        project.store(Arc::new(snapshot_with(&[
            (record_lexicon_json(), "src/lexicons/game.json"),
            (procedure_lexicon_json(), "src/lexicons/create.json"),
        ])));

        let counts = catalog.count_by_layer().await;
        assert_eq!(counts.get(&Layer::Project), Some(&2));
        assert_eq!(counts.get(&Layer::Manual), Some(&1));
        assert_eq!(counts.get(&Layer::Network), None);
    }

    #[tokio::test]
    async fn a_space_declaration_in_the_project_is_found() {
        let project = shared_empty();
        let catalog = LexiconCatalog::new(project.clone());
        project.store(Arc::new(snapshot_with(&[(
            space_declaration_lexicon_json(),
            "src/lexicons/com/example/forum.json",
        )])));
        assert!(
            catalog
                .get_space_declaration("com.example.forum")
                .await
                .is_some()
        );
    }

    /// The handle `AppState.lexicons` reads is the one `AppState.project`
    /// stores into. Two handles would leave every project lexicon invisible
    /// to every route while each half looked correct on its own.
    #[tokio::test]
    async fn the_app_state_catalog_reads_the_app_state_snapshot() {
        let state =
            crate::test_support::test_state_with_pool(crate::test_support::memory_pool().await);
        state.project.store(Arc::new(snapshot_with(&[(
            record_lexicon_json(),
            "src/lexicons/game.json",
        )])));
        assert!(
            state
                .lexicons
                .get("games.gamesgamesgamesgames.game")
                .await
                .is_some()
        );
    }

    use crate::db::DatabaseBackend;
    use sqlx::AnyPool;

    /// SQLite always; Postgres when `TEST_DATABASE_URL` names one. Ids are
    /// unique per call because the Postgres test database is shared.
    async fn backends() -> Vec<(AnyPool, DatabaseBackend)> {
        crate::test_support::test_pools().await
    }

    fn unique(name: &str) -> String {
        let tag = uuid::Uuid::new_v4().simple().to_string();
        format!("com.example.c{}.{name}", &tag[..10])
    }

    fn record_json(id: &str) -> Value {
        json!({ "lexicon": 1, "id": id, "defs": { "main": { "type": "record", "key": "tid" } } })
    }

    fn manual(json: Value) -> LexiconWrite {
        LexiconWrite {
            lexicon_json: json,
            backfill: false,
            token_cost: None,
            rate_limited: true,
            authority_did: None,
            indexed: true,
        }
    }

    fn network(json: Value, authority: &str) -> LexiconWrite {
        LexiconWrite {
            authority_did: Some(authority.to_string()),
            ..manual(json)
        }
    }

    fn owning(id: &str, path: &str) -> ProjectSnapshot {
        snapshot_with(&[(record_json(id), path)])
    }

    #[tokio::test]
    async fn a_declaration_tracks_only_an_id_no_row_has() {
        for (db, backend) in backends().await {
            let catalog = LexiconCatalog::detached();
            let id = unique("declared");
            catalog
                .put_manual(&db, backend, manual(record_json(&id)))
                .await
                .unwrap();
            let tracked = catalog
                .track_network(
                    &db,
                    backend,
                    &id,
                    network(record_json(&id), "did:plc:a"),
                    "p",
                )
                .await
                .unwrap();
            assert_eq!(tracked, None);
            assert_eq!(catalog.holder(&id), Some(LexiconHolder::Manual));

            let fresh = unique("fresh");
            let tracked = catalog
                .track_network(
                    &db,
                    backend,
                    &fresh,
                    network(record_json(&fresh), "did:plc:a"),
                    "p",
                )
                .await
                .unwrap();
            assert_eq!(tracked, Some(1));
            assert_eq!(catalog.declared_by(&fresh).as_deref(), Some("p"));
            let reloaded = LexiconCatalog::detached();
            reloaded.load_from_db(&db).await.unwrap();
            assert_eq!(reloaded.declared_by(&fresh).as_deref(), Some("p"));

            catalog
                .put_network(
                    &db,
                    backend,
                    &fresh,
                    network(record_json(&fresh), "did:plc:a"),
                )
                .await
                .unwrap();
            assert_eq!(catalog.declared_by(&fresh).as_deref(), Some("p"));
        }
    }

    #[tokio::test]
    async fn a_plugins_row_becomes_the_networks_only_while_it_is_that_plugins() {
        for (db, backend) in backends().await {
            let catalog = LexiconCatalog::detached();
            let id = unique("handed");
            let owner = PluginOrigin {
                plugin_id: "owner".into(),
                publisher_did: None,
            };
            catalog
                .put_plugin(&db, backend, &owner, record_json(&id))
                .await
                .unwrap()
                .unwrap();
            let write = || network(record_json(&id), "did:plc:a");
            let taken = catalog
                .put_network_over_plugin(&db, backend, &id, write(), "other", Some("other"))
                .await
                .unwrap();
            assert_eq!(taken, None);
            assert_eq!(
                catalog.holder(&id),
                Some(LexiconHolder::Plugin { id: "owner".into() })
            );

            let taken = catalog
                .put_network_over_plugin(&db, backend, &id, write(), "owner", Some("owner"))
                .await
                .unwrap();
            assert!(taken.is_some());
            assert_eq!(catalog.holder(&id), Some(LexiconHolder::Network));
            assert_eq!(catalog.declared_by(&id).as_deref(), Some("owner"));
        }
    }

    #[tokio::test]
    async fn put_manual_writes_the_row_and_memory_together() {
        for (db, backend) in backends().await {
            let catalog = LexiconCatalog::detached();
            let id = unique("thing");

            assert_eq!(
                catalog
                    .put_manual(&db, backend, manual(record_json(&id)))
                    .await
                    .unwrap(),
                1
            );
            assert_eq!(
                catalog
                    .put_manual(&db, backend, manual(record_json(&id)))
                    .await
                    .unwrap(),
                2
            );
            assert_eq!(catalog.get(&id).await.unwrap().revision, 2);

            let fresh = LexiconCatalog::detached();
            fresh.load_from_db(&db).await.unwrap();
            let entry = fresh.get_entry(&id).await.unwrap();
            assert_eq!((entry.layer, entry.value.revision), (Layer::Manual, 2));

            assert!(catalog.remove(&db, backend, &id).await.unwrap());
            assert!(catalog.get(&id).await.is_none());
            assert!(!catalog.remove(&db, backend, &id).await.unwrap());
        }
    }

    #[tokio::test]
    async fn put_manual_refuses_a_project_owned_id_and_writes_nothing() {
        for (db, backend) in backends().await {
            let project = shared_empty();
            let catalog = LexiconCatalog::new(project.clone());
            let id = unique("owned");
            project.store(Arc::new(owning(&id, "src/lexicons/owned.json")));

            let err = catalog
                .put_manual(&db, backend, manual(record_json(&id)))
                .await
                .unwrap_err();
            assert!(
                matches!(&err, CatalogError::ProjectOwned { path } if path == std::path::Path::new("src/lexicons/owned.json")),
                "{err:?}"
            );
            assert!(
                lexicon_rows::get_full(&db, backend, &id)
                    .await
                    .unwrap()
                    .is_none()
            );
        }
    }

    #[tokio::test]
    async fn remove_refuses_a_shadowed_id_and_the_row_answers_again_when_the_file_goes() {
        for (db, backend) in backends().await {
            let project = shared_empty();
            let catalog = LexiconCatalog::new(project.clone());
            let id = unique("shadowed");
            catalog
                .put_manual(&db, backend, manual(record_json(&id)))
                .await
                .unwrap();
            project.store(Arc::new(owning(&id, "src/lexicons/shadowed.json")));

            assert!(matches!(
                catalog.remove(&db, backend, &id).await,
                Err(CatalogError::ProjectOwned { .. })
            ));
            let listing = catalog
                .get_listing(&db, backend, &id)
                .await
                .unwrap()
                .unwrap();
            assert_eq!(listing.layer, Layer::Project);
            assert!(listing.shadows_stored);
            assert_eq!(catalog.shadowed().len(), 1);

            project.store(Arc::new(ProjectSnapshot::empty()));
            let listing = catalog
                .get_listing(&db, backend, &id)
                .await
                .unwrap()
                .unwrap();
            assert_eq!((listing.layer, listing.revision), (Layer::Manual, 1));
            assert!(catalog.remove(&db, backend, &id).await.unwrap());
        }
    }

    #[tokio::test]
    async fn put_network_needs_an_authority_and_records_it() {
        for (db, backend) in backends().await {
            let catalog = LexiconCatalog::detached();
            let id = unique("net");

            assert!(matches!(
                catalog
                    .put_network(&db, backend, &id, manual(record_json(&id)))
                    .await,
                Err(CatalogError::Invalid(_))
            ));
            assert!(matches!(
                catalog
                    .put_network(
                        &db,
                        backend,
                        "com.example.elsewhere",
                        network(record_json(&id), "did:plc:authority")
                    )
                    .await,
                Err(CatalogError::Invalid(_))
            ));
            catalog
                .put_network(
                    &db,
                    backend,
                    &id,
                    network(record_json(&id), "did:plc:authority"),
                )
                .await
                .unwrap();
            let net = catalog.get_network(&id).await.unwrap();
            assert_eq!(net.authority_did.as_deref(), Some("did:plc:authority"));
            assert_eq!(catalog.get_entry(&id).await.unwrap().layer, Layer::Network);
            assert!(catalog.remove_network(&db, backend, &id).await.unwrap());
        }
    }

    #[tokio::test]
    async fn refresh_network_touches_only_network_rows_and_keeps_their_settings() {
        for (db, backend) in backends().await {
            let catalog = LexiconCatalog::detached();
            let net_id = unique("net");
            let man_id = unique("man");
            let write = network(record_json(&net_id), "did:plc:authority");
            catalog
                .put_network(&db, backend, &net_id, write)
                .await
                .unwrap();
            catalog
                .put_manual(&db, backend, manual(record_json(&man_id)))
                .await
                .unwrap();

            let mut changed = record_json(&net_id);
            changed["description"] = json!("v2");
            assert_eq!(
                catalog
                    .refresh_network(&db, backend, &net_id, changed)
                    .await
                    .unwrap(),
                Some(2)
            );
            let net = catalog.get_network(&net_id).await.unwrap();
            assert_eq!(net.parsed.raw["description"], "v2");
            assert_eq!(net.authority_did.as_deref(), Some("did:plc:authority"));

            assert_eq!(
                catalog
                    .refresh_network(&db, backend, &man_id, record_json(&man_id))
                    .await
                    .unwrap(),
                None
            );
            assert!(!catalog.remove_network(&db, backend, &man_id).await.unwrap());
            assert!(catalog.get(&man_id).await.is_some());

            let other = catalog
                .refresh_network(&db, backend, &net_id, record_json(&man_id))
                .await;
            assert!(matches!(other, Err(NetworkWriteError::Invalid(_))));
            assert_eq!(
                catalog.get_network(&net_id).await.unwrap().parsed.revision,
                2
            );

            catalog.remove(&db, backend, &net_id).await.unwrap();
            catalog.remove(&db, backend, &man_id).await.unwrap();
        }
    }

    #[tokio::test]
    async fn an_unindexed_record_lexicon_is_left_out_of_the_record_collections() {
        for (db, backend) in backends().await {
            let catalog = LexiconCatalog::detached();
            let kept = unique("kept");
            let quiet = unique("quiet");
            catalog
                .put_manual(&db, backend, manual(record_json(&kept)))
                .await
                .unwrap();
            let mut write = manual(record_json(&quiet));
            write.indexed = false;
            catalog.put_manual(&db, backend, write).await.unwrap();

            let collections = catalog.get_record_collections().await;
            assert!(collections.contains(&kept));
            assert!(!collections.contains(&quiet));
            assert!(catalog.is_indexed(&kept));
            assert!(!catalog.is_indexed(&quiet));
            assert!(!catalog.is_indexed("com.example.missing"));

            let listings = catalog.list(&db, backend).await.unwrap();
            let indexed_of = |id: &str| listings.iter().find(|l| l.id == id).unwrap().indexed;
            assert!(indexed_of(&kept));
            assert!(!indexed_of(&quiet));

            catalog.remove(&db, backend, &kept).await.unwrap();
            catalog.remove(&db, backend, &quiet).await.unwrap();
        }
    }

    #[tokio::test]
    async fn only_a_record_lexicon_is_indexed() {
        let catalog = LexiconCatalog::detached();
        catalog.upsert(parse(query_lexicon_json(), 1)).await;
        assert!(!catalog.is_indexed("games.gamesgamesgamesgames.listGames"));
    }

    #[tokio::test]
    async fn refresh_network_keeps_indexed() {
        for (db, backend) in backends().await {
            let catalog = LexiconCatalog::detached();
            let id = unique("net");
            let mut write = network(record_json(&id), "did:plc:authority");
            write.indexed = false;
            catalog.put_network(&db, backend, &id, write).await.unwrap();

            let mut changed = record_json(&id);
            changed["description"] = json!("v2");
            catalog
                .refresh_network(&db, backend, &id, changed)
                .await
                .unwrap();
            assert!(!catalog.is_indexed(&id));
            assert!(!catalog.get_record_collections().await.contains(&id));

            catalog.remove(&db, backend, &id).await.unwrap();
        }
    }

    #[tokio::test]
    async fn an_unindexed_project_lexicon_is_left_out() {
        let project = shared_empty();
        let catalog = LexiconCatalog::new(project.clone());
        let mut snap = snapshot_with(&[
            (
                record_json("com.example.projquiet"),
                "src/lexicons/quiet.json",
            ),
            (
                record_json("com.example.projloud"),
                "src/lexicons/loud.json",
            ),
        ]);
        snap.lexicons
            .get_mut("com.example.projquiet")
            .unwrap()
            .indexed = false;
        project.store(Arc::new(snap));

        assert_eq!(
            catalog.get_record_collections().await,
            vec!["com.example.projloud".to_string()]
        );
        assert!(catalog.is_indexed("com.example.projloud"));
        assert!(!catalog.is_indexed("com.example.projquiet"));
    }

    #[tokio::test]
    async fn a_project_entry_that_is_unindexed_shadows_an_indexed_stored_row() {
        for (db, backend) in backends().await {
            let project = shared_empty();
            let catalog = LexiconCatalog::new(project.clone());
            let id = unique("shadowquiet");
            catalog
                .put_manual(&db, backend, manual(record_json(&id)))
                .await
                .unwrap();
            assert!(catalog.is_indexed(&id));

            let mut snap = snapshot_with(&[(record_json(&id), "src/lexicons/shadow.json")]);
            snap.lexicons.get_mut(&id).unwrap().indexed = false;
            project.store(Arc::new(snap));

            assert!(!catalog.is_indexed(&id));
            assert!(!catalog.get_record_collections().await.contains(&id));

            project.store(Arc::new(ProjectSnapshot::empty()));
            catalog.remove(&db, backend, &id).await.unwrap();
        }
    }

    #[tokio::test]
    async fn a_project_entry_that_is_indexed_shadows_an_unindexed_stored_row() {
        for (db, backend) in backends().await {
            let project = shared_empty();
            let catalog = LexiconCatalog::new(project.clone());
            let id = unique("shadowloud");
            let mut write = manual(record_json(&id));
            write.indexed = false;
            catalog.put_manual(&db, backend, write).await.unwrap();
            assert!(!catalog.is_indexed(&id));

            project.store(Arc::new(snapshot_with(&[(
                record_json(&id),
                "src/lexicons/shadow.json",
            )])));

            assert!(catalog.is_indexed(&id));
            assert!(catalog.get_record_collections().await.contains(&id));

            project.store(Arc::new(ProjectSnapshot::empty()));
            catalog.remove(&db, backend, &id).await.unwrap();
        }
    }

    #[tokio::test]
    async fn indexed_survives_a_reload_from_the_database() {
        for (db, backend) in backends().await {
            let catalog = LexiconCatalog::detached();
            let id = unique("reload");
            let mut write = manual(record_json(&id));
            write.indexed = false;
            catalog.put_manual(&db, backend, write).await.unwrap();

            let fresh = LexiconCatalog::detached();
            fresh.load_from_db(&db).await.unwrap();
            assert!(!fresh.is_indexed(&id));
            assert!(!fresh.get_record_collections().await.contains(&id));

            catalog.remove(&db, backend, &id).await.unwrap();
        }
    }

    #[tokio::test]
    async fn the_listing_merges_the_project_layer_and_keeps_rows_that_do_not_parse() {
        for (db, backend) in backends().await {
            let project = shared_empty();
            let catalog = LexiconCatalog::new(project.clone());
            let file_id = unique("file");
            let broken_id = unique("broken");
            lexicon_rows::insert_raw_for_test(&db, backend, &broken_id, "{not json").await;
            project.store(Arc::new(owning(&file_id, "src/lexicons/file.json")));

            catalog.load_from_db(&db).await.unwrap();
            assert!(
                catalog.get(&broken_id).await.is_none(),
                "an unparseable row is not served"
            );

            let listed = catalog.list(&db, backend).await.unwrap();
            let file = listed.iter().find(|l| l.id == file_id).unwrap();
            assert_eq!(file.layer, Layer::Project);
            assert_eq!(
                file.path.as_deref(),
                Some(std::path::Path::new("src/lexicons/file.json"))
            );
            assert!(file.created_at.is_none());
            let broken = listed.iter().find(|l| l.id == broken_id).unwrap();
            assert_eq!(broken.layer, Layer::Manual);
            assert!(broken.created_at.is_some());

            catalog.remove(&db, backend, &broken_id).await.unwrap();
        }
    }

    #[tokio::test]
    async fn load_from_db_reads_back_layers_and_authority_and_skips_unparseable_rows() {
        for (db, backend) in backends().await {
            let catalog = LexiconCatalog::detached();
            let man_id = unique("man");
            let net_id = unique("net");
            let broken_id = unique("broken");
            catalog
                .put_manual(&db, backend, manual(record_json(&man_id)))
                .await
                .unwrap();
            catalog
                .put_network(
                    &db,
                    backend,
                    &net_id,
                    network(record_json(&net_id), "did:plc:authority"),
                )
                .await
                .unwrap();
            lexicon_rows::insert_raw_for_test(&db, backend, &broken_id, "{not json").await;

            let fresh = LexiconCatalog::detached();
            fresh.load_from_db(&db).await.unwrap();
            assert_eq!(fresh.get_entry(&man_id).await.unwrap().layer, Layer::Manual);
            assert_eq!(
                fresh.get_entry(&net_id).await.unwrap().layer,
                Layer::Network
            );
            assert_eq!(
                fresh
                    .get_network(&net_id)
                    .await
                    .unwrap()
                    .authority_did
                    .as_deref(),
                Some("did:plc:authority")
            );
            assert!(fresh.get(&broken_id).await.is_none());
            assert!(
                fresh
                    .list(&db, backend)
                    .await
                    .unwrap()
                    .iter()
                    .any(|l| l.id == broken_id)
            );

            for id in [&man_id, &net_id, &broken_id] {
                catalog.remove(&db, backend, id).await.unwrap();
            }
        }
    }

    #[tokio::test]
    async fn a_manual_write_over_a_network_row_clears_its_authority() {
        for (db, backend) in backends().await {
            let catalog = LexiconCatalog::detached();
            let id = unique("convert");
            catalog
                .put_network(
                    &db,
                    backend,
                    &id,
                    network(record_json(&id), "did:plc:authority"),
                )
                .await
                .unwrap();
            catalog
                .put_manual(&db, backend, manual(record_json(&id)))
                .await
                .unwrap();

            let fresh = LexiconCatalog::detached();
            fresh.load_from_db(&db).await.unwrap();
            assert_eq!(fresh.get_entry(&id).await.unwrap().layer, Layer::Manual);
            assert!(fresh.get_network(&id).await.is_none());
            for listing in [
                catalog
                    .get_listing(&db, backend, &id)
                    .await
                    .unwrap()
                    .unwrap(),
                fresh.get_listing(&db, backend, &id).await.unwrap().unwrap(),
            ] {
                assert_eq!(listing.layer, Layer::Manual);
                assert!(listing.authority_did.is_none(), "{listing:?}");
                assert!(listing.last_fetched_at.is_none(), "{listing:?}");
            }

            catalog.remove(&db, backend, &id).await.unwrap();
        }
    }

    fn described(id: &str, description: &str) -> Value {
        json!({
            "lexicon": 1, "id": id, "description": description,
            "defs": { "main": { "type": "record", "key": "tid" } },
        })
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn concurrent_writers_to_one_id_leave_memory_matching_the_table() {
        for (db, backend) in backends().await {
            let catalog = LexiconCatalog::detached();
            let id = unique("race");
            catalog
                .put_network(
                    &db,
                    backend,
                    &id,
                    network(record_json(&id), "did:plc:authority"),
                )
                .await
                .unwrap();

            for round in 0..40 {
                let (a, b, c) = tokio::join!(
                    catalog.put_manual(&db, backend, manual(described(&id, &format!("m{round}")))),
                    catalog.put_network(
                        &db,
                        backend,
                        &id,
                        network(described(&id, &format!("n{round}")), "did:plc:authority")
                    ),
                    catalog.refresh_network(
                        &db,
                        backend,
                        &id,
                        described(&id, &format!("r{round}"))
                    ),
                );
                a.unwrap();
                b.unwrap();
                c.unwrap();

                let fresh = LexiconCatalog::detached();
                fresh.load_from_db(&db).await.unwrap();
                let (mem, row) = (
                    catalog.get_entry(&id).await.unwrap(),
                    fresh.get_entry(&id).await.unwrap(),
                );
                assert_eq!(
                    (
                        mem.layer,
                        mem.value.revision,
                        mem.value.raw["description"].clone()
                    ),
                    (
                        row.layer,
                        row.value.revision,
                        row.value.raw["description"].clone()
                    ),
                    "round {round}: memory drifted from the table"
                );
            }

            catalog.remove(&db, backend, &id).await.unwrap();
        }
    }

    #[tokio::test]
    async fn a_network_row_that_failed_to_load_is_listed_for_refresh_and_repaired_by_it() {
        for (db, backend) in backends().await {
            let catalog = LexiconCatalog::detached();
            let id = unique("corrupt");
            catalog
                .put_network(
                    &db,
                    backend,
                    &id,
                    network(record_json(&id), "did:plc:authority"),
                )
                .await
                .unwrap();
            lexicon_rows::corrupt_for_test(&db, backend, &id).await;

            let booted = LexiconCatalog::detached();
            booted.load_from_db(&db).await.unwrap();
            assert!(
                booted
                    .network_lexicons()
                    .await
                    .iter()
                    .all(|n| n.parsed.id != id),
                "memory never loaded it"
            );
            assert!(
                booted
                    .list_network(&db, backend)
                    .await
                    .unwrap()
                    .iter()
                    .any(|l| l.id == id),
                "the refresh set still has it"
            );

            let revision = booted
                .refresh_network(&db, backend, &id, described(&id, "repaired"))
                .await
                .unwrap();
            assert!(revision.is_some());
            let repaired = booted.get_network(&id).await.unwrap();
            assert_eq!(repaired.authority_did.as_deref(), Some("did:plc:authority"));

            let fresh = LexiconCatalog::detached();
            fresh.load_from_db(&db).await.unwrap();
            assert_eq!(fresh.get(&id).await.unwrap().raw["description"], "repaired");

            catalog.remove(&db, backend, &id).await.unwrap();
        }
    }
}
