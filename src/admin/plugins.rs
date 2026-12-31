use axum::Json;
use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::response::IntoResponse;
use base64::{Engine as _, engine::general_purpose::STANDARD as BASE64};
use sha2::{Digest, Sha256};
use std::collections::{HashMap, HashSet};

use crate::AppState;
use crate::catalog::{LexiconHolder, PluginOrigin};
use crate::db::{adapt_sql, now_rfc3339};
use crate::error::{AppError, HeldLexicon};
use crate::event_log::{EventLog, Severity, log_event};
use crate::plugin::capabilities;
use crate::plugin::compat;
use crate::plugin::consent::{Accepted, Grants, PreviewDigest};
use crate::plugin::encryption::encrypt;
use crate::plugin::graph::GraphError;
use crate::plugin::lexicons as plugin_lexicons;
use crate::plugin::loader;
use crate::plugin::network_lexicons;
use crate::plugin::official_registry::{
    CatalogueEntry, OFFICIAL_PUBLISHER_DID, OfficialRegistryState, ReleaseEntry,
};
use crate::plugin::publisher::Pick;
use crate::plugin::records::{Held, HeldElsewhere, RecordScriptsError};
use crate::plugin::reference;
use crate::plugin::registry_source::{LATEST, RegistrySource, TRACKS, VersionView};
use crate::plugin::{LoadedPlugin, PluginSource, PluginType, RegistryInstall};

/// If the reload request provides a new URL, use it and clear the old sha256
/// (the new version has its own hash). Otherwise keep the stored values.
fn resolve_reload_url(
    current: (String, Option<String>),
    new_url: Option<String>,
) -> (String, Option<String>) {
    match new_url {
        Some(url) => (url, None),
        None => current,
    }
}

/// Whose updates an installed plugin may be offered (see `official_registry`).
enum InstalledPublisher {
    /// The publisher of the catalogue entry or registry project it was
    /// installed from.
    Recorded(String),
    /// Installed from a URL the catalogue did not offer, or before the
    /// publisher was recorded. Nothing ties it to a publisher, so only the
    /// official one may update it.
    Unrecorded,
}

impl InstalledPublisher {
    fn of(recorded: Option<String>) -> Self {
        match recorded {
            Some(did) => Self::Recorded(did),
            None => Self::Unrecorded,
        }
    }

    /// Whether a release by `publisher` may replace this install.
    fn accepts(&self, publisher: Option<&str>) -> bool {
        match self {
            Self::Recorded(did) => publisher == Some(did.as_str()),
            Self::Unrecorded => publisher == Some(OFFICIAL_PUBLISHER_DID),
        }
    }

    fn may_be_updated_by(&self, entry: &CatalogueEntry) -> bool {
        self.accepts(crate::plugin::official_registry::effective_publisher(entry))
    }
}

/// What a plugin's row says about where it came from.
#[derive(Debug, Default, Clone)]
pub(super) struct InstalledRow {
    pub(super) publisher_did: Option<String>,
    pub(super) registry_did: Option<String>,
    pub(super) registry_name: Option<String>,
    registry_channel: Option<String>,
    version_uri: Option<String>,
    unresolved: bool,
    /// The module was installed by its CID from the registry. A plugin
    /// attached to its project after a URL install has none until its first
    /// registry install.
    installed_by_cid: bool,
}

impl InstalledRow {
    /// The registry project this plugin belongs to, when it has one.
    fn project(&self) -> Option<(&str, &str)> {
        Some((
            self.registry_did.as_deref()?,
            self.registry_name.as_deref()?,
        ))
    }

    /// How updates are judged for this plugin.
    fn follows(&self) -> Follows<'_> {
        let channel = self.registry_channel.as_deref();
        match self.project() {
            Some(_) if self.installed_by_cid => Follows::Registry(channel),
            Some(_) => Follows::Attached(channel),
            None => Follows::Nothing,
        }
    }
}

/// Whether `entry` describes the project this plugin was installed from: for
/// a registry install, only that publisher's project of that name; for any
/// other plugin, whatever the catalogue holds under its id.
fn speaks_for(row: &InstalledRow, entry: &CatalogueEntry) -> bool {
    match row.project() {
        Some((did, name)) => entry.publisher_did.as_deref() == Some(did) && entry.id == name,
        None => true,
    }
}

/// What an installed plugin's updates are judged against.
#[derive(Debug, Clone, Copy)]
enum Follows<'a> {
    /// A registry install, following a channel, or pinned (`None`). The
    /// channel is the publisher's say: whatever version it names other than
    /// the installed one is the update, even an older one.
    Registry(Option<&'a str>),
    /// A URL install attached to its registry project, following a channel,
    /// until its first install by CID. Its version was chosen by hand, not
    /// by the channel, so only a newer version is offered: a prerelease
    /// installed ahead of the channel isn't "updated" back to an older one.
    Attached(Option<&'a str>),
    /// A URL install with no registry project. Nothing names its updates,
    /// so none are offered; adding it from the registry makes it follow a
    /// channel.
    Nothing,
}

type InstalledRowTuple = (
    String,
    Option<String>,
    Option<String>,
    Option<String>,
    Option<String>,
    Option<String>,
    i64,
    Option<String>,
);

const INSTALLED_ROW_SELECT: &str = "SELECT id, publisher_did, registry_did, registry_name,
        registry_channel, version_uri, CAST(registry_unresolved AS BIGINT), package_cid
     FROM happyview_plugins";

fn installed_row_from(row: InstalledRowTuple) -> (String, InstalledRow) {
    (
        row.0,
        InstalledRow {
            publisher_did: row.1,
            registry_did: row.2,
            registry_name: row.3,
            registry_channel: row.4,
            version_uri: row.5,
            unresolved: row.6 != 0,
            installed_by_cid: row.7.is_some_and(|c| !c.is_empty()),
        },
    )
}

/// Every plugin row, by id. A plugin registered without a row (file plugins
/// on an instance that doesn't persist them) is absent.
pub(super) async fn installed_rows(
    state: &AppState,
) -> Result<HashMap<String, InstalledRow>, AppError> {
    let sql = adapt_sql(INSTALLED_ROW_SELECT, state.db_backend);
    let rows: Vec<InstalledRowTuple> = crate::db::query_as(&sql)
        .fetch_all(&state.db)
        .await
        .map_err(|e| AppError::Internal(format!("Failed to read plugin rows: {e}")))?;
    Ok(rows.into_iter().map(installed_row_from).collect())
}

async fn installed_row(state: &AppState, plugin_id: &str) -> Result<InstalledRow, AppError> {
    let sql = adapt_sql(
        &format!("{INSTALLED_ROW_SELECT} WHERE id = ?"),
        state.db_backend,
    );
    let row: Option<InstalledRowTuple> = crate::db::query_as(&sql)
        .bind(plugin_id)
        .fetch_optional(&state.db)
        .await
        .map_err(|e| AppError::Internal(format!("Failed to read plugin row: {e}")))?;
    Ok(row.map(|r| installed_row_from(r).1).unwrap_or_default())
}

async fn set_publisher(
    state: &AppState,
    plugin_id: &str,
    publisher: Option<&str>,
) -> Result<(), AppError> {
    let sql = adapt_sql(
        "UPDATE happyview_plugins SET publisher_did = ? WHERE id = ?",
        state.db_backend,
    );
    crate::db::query(&sql)
        .bind(publisher)
        .bind(plugin_id)
        .execute(&state.db)
        .await
        .map_err(|e| AppError::Internal(format!("Failed to record plugin publisher: {e}")))?;
    Ok(())
}

/// A plugin installed from a plain URL is no registry project's, whatever
/// it was before: keeping the old project would offer it that project's
/// updates and reload it through the registry.
async fn forget_registry_project(state: &AppState, plugin_id: &str) -> Result<(), AppError> {
    let sql = adapt_sql(
        "UPDATE happyview_plugins SET registry_did = NULL, registry_name = NULL,
             registry_channel = NULL, version_uri = NULL, registry_unresolved = 0
         WHERE id = ?",
        state.db_backend,
    );
    crate::db::query(&sql)
        .bind(plugin_id)
        .execute(&state.db)
        .await
        .map_err(|e| AppError::Internal(format!("Failed to clear the plugin's project: {e}")))?;
    Ok(())
}

#[derive(Debug, Default)]
struct UpdateInfo {
    update_available: bool,
    latest_version: Option<String>,
    latest_version_installable: Option<bool>,
    latest_state: Option<String>,
    pending_releases: Vec<ReleaseEntry>,
    stable_version: Option<String>,
}

/// Whether `version` was published on `channel`'s track: `latest` carries
/// releases, and a prerelease channel carries its own prereleases, named
/// after it (`1.2.0-beta.1` on `beta`).
fn on_track(channel: &str, version: &semver::Version) -> bool {
    if channel == LATEST {
        version.pre.is_empty()
    } else {
        version.pre.as_str().split('.').next() == Some(channel)
    }
}

/// The `latest` channel's version, when a plugin following a prerelease
/// channel could switch to it: it may be installed and is newer than both
/// the installed version and the followed channel's.
fn newer_stable(
    entry: &CatalogueEntry,
    followed: Option<&str>,
    installed_version: &str,
) -> Option<String> {
    let followed = followed.filter(|c| *c != LATEST)?;
    let head = entry.channels.get(LATEST).filter(|h| h.installable)?;
    if entry
        .releases
        .iter()
        .any(|r| r.version == head.version && !r.runs_here())
    {
        return None;
    }
    let stable = semver::Version::parse(&head.version).ok()?;
    let installed = semver::Version::parse(installed_version).ok()?;
    let followed_head = entry
        .channels
        .get(followed)
        .and_then(|h| semver::Version::parse(&h.version).ok());
    (stable > installed && followed_head.is_none_or(|h| stable > h)).then(|| head.version.clone())
}

/// What the catalogue offers an installed plugin. A plugin with no registry
/// project is offered nothing, and a pinned one is shown where `latest`
/// stands but offered nothing. Otherwise an update is offered when the
/// followed channel points at a version that may be installed and that, as
/// `follows` says, differs from or is newer than the installed one.
fn compute_update_info(
    installed_version: &str,
    installed: &InstalledPublisher,
    follows: Follows<'_>,
    cache_entry: Option<&CatalogueEntry>,
) -> UpdateInfo {
    let followed = match follows {
        Follows::Registry(channel) | Follows::Attached(channel) => channel,
        Follows::Nothing => return UpdateInfo::default(),
    };
    let Some(entry) = cache_entry.filter(|e| installed.may_be_updated_by(e)) else {
        return UpdateInfo::default();
    };
    let stable_version = newer_stable(entry, followed, installed_version);
    let channel = followed.unwrap_or(LATEST);
    let Some(head) = entry.channels.get(channel) else {
        return UpdateInfo {
            stable_version,
            ..UpdateInfo::default()
        };
    };
    // The channel says whether its version may be installed, suspect
    // included; the release, when the catalogue lists it, carries its state.
    let release = entry.releases.iter().find(|r| r.version == head.version);
    let installable = head.installable && release.is_none_or(|r| r.runs_here());
    let state = release.map_or_else(|| head.state.clone(), |r| r.state.clone());

    let pending_releases = match (followed, semver::Version::parse(installed_version)) {
        (Some(channel), Ok(installed)) => {
            let head_version = semver::Version::parse(&head.version).ok();
            entry
                .releases
                .iter()
                .filter(|r| r.runs_here())
                .filter(|r| {
                    semver::Version::parse(&r.version).is_ok_and(|v| {
                        v > installed
                            && on_track(channel, &v)
                            && head_version.as_ref().is_none_or(|head| &v <= head)
                    })
                })
                .cloned()
                .collect()
        }
        _ => Vec::new(),
    };

    let moved = match follows {
        Follows::Registry(_) => head.version != installed_version,
        Follows::Nothing => false,
        Follows::Attached(_) => match (
            semver::Version::parse(&head.version),
            semver::Version::parse(installed_version),
        ) {
            (Ok(head), Ok(installed)) => head > installed,
            _ => false,
        },
    };

    UpdateInfo {
        update_available: followed.is_some() && installable && moved,
        latest_version: Some(head.version.clone()),
        latest_version_installable: Some(installable),
        latest_state: Some(state),
        pending_releases,
        stable_version,
    }
}

/// Where an installed plugin stands in the registry, from its row and the
/// catalogue entry for its project. `None` for a plugin with no project
/// that was never flagged unresolved.
fn registry_status(
    row: &InstalledRow,
    installed_version: &str,
    entry: Option<&CatalogueEntry>,
) -> Option<super::types::PluginRegistryStatus> {
    if row.project().is_none() && !row.unresolved {
        return None;
    }
    let entry = entry.filter(|e| row.project().is_some() && speaks_for(row, e));
    let installed = entry.and_then(|e| {
        e.releases
            .iter()
            .find(|r| row.version_uri.as_deref() == Some(r.version_uri.as_str()))
            .or_else(|| e.releases.iter().find(|r| r.version == installed_version))
    });
    let channel_state = entry.and_then(|e| {
        let head = e.channels.get(row.registry_channel.as_deref()?)?;
        let release = e.releases.iter().find(|r| r.version == head.version);
        Some(release.map_or_else(|| head.state.clone(), |r| r.state.clone()))
    });
    Some(super::types::PluginRegistryStatus {
        did: row.registry_did.clone(),
        name: row.registry_name.clone(),
        channel: row.registry_channel.clone(),
        version_uri: row.version_uri.clone(),
        installed_state: installed.map(|r| r.state.clone()),
        installed_reason: installed.and_then(|r| r.reason.clone()),
        channel_state,
        unresolved: row.unresolved,
    })
}

/// The catalogue entry that speaks for an installed plugin: its own
/// project's for a registry install, whoever holds the name in the
/// catalogue; for any other plugin, the entry under its id.
fn entry_for<'a>(
    row: &InstalledRow,
    plugin_id: &str,
    cache: &'a OfficialRegistryState,
) -> Option<&'a CatalogueEntry> {
    match row.project() {
        Some((did, name)) => cache.project(did, name),
        None => cache.plugins.get(plugin_id),
    }
}

use super::auth::UserAuth;
use super::permissions::Permission;
use super::types::{
    AddPluginBody, LexiconDisposalQuery, ListPluginsQuery, PluginAllowedHostsResponse,
    PluginPreviewResponse, PluginSecretsResponse, PluginSettingsResponse, PluginSummary,
    PluginsListResponse, PreviewPluginBody, PreviewRegistry, RegistrySelector, RemovePluginQuery,
    ShippedLexicon, ShippedStatus, UpdatePluginAllowedHostsBody, UpdatePluginSecretsBody,
    UpdatePluginSettingsBody,
};

/// The type/namespace/language/dependency/host/capability fields shared by every
/// `PluginSummary` and `PluginPreviewResponse` response.
struct CapabilityFields {
    plugin_type: String,
    namespace: Option<String>,
    language_id: Option<String>,
    extensions: Vec<String>,
    dependencies: Vec<crate::plugin::PluginDependency>,
    allowed_hosts: Vec<String>,
    capabilities: capabilities::CapabilityReport,
}

/// What a surface shows about a plugin before it shows what it does.
/// Gathered here so every summary reads the same source.
struct PresentationFields {
    description: Option<String>,
    icon_url: Option<String>,
    banner_url: Option<String>,
}

fn presentation_fields(p: &LoadedPlugin) -> PresentationFields {
    PresentationFields {
        description: p.description().map(String::from),
        icon_url: p.icon_url().map(String::from),
        banner_url: p.banner_url().map(String::from),
    }
}

fn capability_fields(p: &LoadedPlugin, held: &HeldElsewhere) -> CapabilityFields {
    let report = if p.wasm_bytes.is_empty() {
        capabilities::declared_report(p, held)
    } else {
        capabilities::report(p, held).unwrap_or_else(|e| capabilities::CapabilityReport {
            declared: Vec::new(),
            required_by_imports: Vec::new(),
            undeclared: vec![e],
        })
    };
    CapabilityFields {
        plugin_type: p.plugin_type().as_str().to_string(),
        namespace: p.namespace().map(String::from),
        language_id: p.language_id().map(String::from),
        extensions: p.extensions().into_iter().map(String::from).collect(),
        dependencies: p.dependencies().to_vec(),
        allowed_hosts: p.allowed_hosts().to_vec(),
        capabilities: report,
    }
}

fn required_secrets(p: &LoadedPlugin) -> Vec<super::types::SecretDefinition> {
    match &p.manifest {
        Some(manifest) => manifest
            .required_secrets
            .iter()
            .map(|s| super::types::SecretDefinition {
                key: s.key.clone(),
                name: s.name.clone(),
                description: s.description.clone(),
            })
            .collect(),
        // No manifest (the loader always attaches one; this only covers a
        // plugin registered directly, bypassing it) - fall back to minimal
        // definitions from the keys.
        None => p
            .info
            .required_secrets
            .iter()
            .map(|key| super::types::SecretDefinition {
                key: key.clone(),
                name: key.clone(),
                description: None,
            })
            .collect(),
    }
}

/// The plugins with a stored configuration.
async fn configured_plugins(state: &AppState) -> HashSet<String> {
    let sql = adapt_sql(
        "SELECT plugin_id FROM happyview_plugin_configs WHERE config IS NOT NULL",
        state.db_backend,
    );
    crate::db::query_scalar::<String>(&sql)
        .fetch_all(&state.db)
        .await
        .unwrap_or_default()
        .into_iter()
        .collect()
}

/// Whether a plugin's secrets are configured: it needs none, or has a
/// stored configuration.
fn secrets_configured(p: &LoadedPlugin, configured: &HashSet<String>) -> bool {
    required_secrets(p).is_empty() || configured.contains(&p.info.id)
}

/// A plugin's summary, judged against `entry`, the catalogue entry under its
/// id (or a fresher read of it).
fn summarize(
    p: &LoadedPlugin,
    row: &InstalledRow,
    entry: Option<&CatalogueEntry>,
    secrets_configured: bool,
    loaded_at: Option<String>,
    held: &HeldElsewhere,
) -> PluginSummary {
    let (source, url, sha256) = match &p.source {
        PluginSource::File { path } => ("file".to_string(), Some(path.display().to_string()), None),
        PluginSource::Url { url, sha256, .. } => {
            ("url".to_string(), Some(url.clone()), sha256.clone())
        }
    };
    let entry = entry.filter(|e| speaks_for(row, e));
    let update = compute_update_info(
        &p.info.version,
        &InstalledPublisher::of(row.publisher_did.clone()),
        row.follows(),
        entry,
    );
    let cap_fields = capability_fields(p, held);
    let pres = presentation_fields(p);
    PluginSummary {
        id: p.info.id.clone(),
        name: p.info.name.clone(),
        version: p.info.version.clone(),
        description: pres.description,
        icon_url: pres.icon_url,
        banner_url: pres.banner_url,
        source,
        url,
        sha256,
        enabled: true, // Currently all loaded plugins are enabled
        loaded: true,
        auth_type: p.info.auth_type.clone(),
        required_secrets: required_secrets(p),
        hooks: p.hooks().to_vec(),
        lexicons: Vec::new(),
        dropped_lexicons: Vec::new(),
        shipped_lexicons: Vec::new(),
        beyond_consent: Vec::new(),
        record_scripts: p.record_scripts().to_vec(),
        secrets_configured,
        loaded_at,
        update_available: update.update_available,
        latest_version: update.latest_version,
        pending_releases: update.pending_releases,
        latest_version_installable: update.latest_version_installable,
        latest_state: update.latest_state,
        stable_version: update.stable_version,
        registry: registry_status(row, &p.info.version, entry),
        plugin_type: cap_fields.plugin_type,
        namespace: cap_fields.namespace,
        language_id: cap_fields.language_id,
        extensions: cap_fields.extensions,
        dependencies: cap_fields.dependencies,
        allowed_hosts: cap_fields.allowed_hosts,
        capabilities: cap_fields.capabilities,
        updated_lexicons: Vec::new(),
        not_updated_lexicons: Vec::new(),
    }
}

/// `summarize`, reading the plugin's row and the cached catalogue entry.
async fn summary_of(
    state: &AppState,
    p: &LoadedPlugin,
    loaded_at: Option<String>,
) -> Result<PluginSummary, AppError> {
    let row = installed_row(state, &p.info.id).await?;
    let configured = secrets_configured(p, &configured_plugins(state).await);
    let guard = state.official_registry.read().await;
    let held = held_elsewhere(state, p);
    let mut summary = summarize(
        p,
        &row,
        entry_for(&row, &p.info.id, &guard),
        configured,
        loaded_at,
        &held,
    );
    set_instance_fields(state, p, &held, &mut summary);
    Ok(summary)
}

/// The lexicons `p` ships that another source here already holds.
fn held_elsewhere(state: &AppState, p: &LoadedPlugin) -> HeldElsewhere {
    HeldElsewhere::of(state, &p.origin(), p.manifest.as_ref())
}

/// What `summary` says about `p` on this instance: its lexicons, and what its
/// source asks beyond the operator's consent.
fn set_instance_fields(
    state: &AppState,
    p: &LoadedPlugin,
    held: &HeldElsewhere,
    summary: &mut PluginSummary,
) {
    summary.lexicons = shipped_lexicons(state, p, held, false)
        .into_iter()
        .filter(|l| l.status == ShippedStatus::Owned)
        .map(|l| l.id)
        .collect();
    summary.dropped_lexicons = plugin_lexicons::dropped(state, &p.info.id);
    summary.shipped_lexicons = shipped_lexicons(state, p, held, false);
    summary.beyond_consent = state.plugin_registry.beyond_consent(&p.info.id);
}

/// Each lexicon `p` ships, and where it stands here. A record lexicon the
/// install adds is indexed, and backfilled when `backfills`. One `p` owns
/// says whether it is indexed now.
fn shipped_lexicons(
    state: &AppState,
    p: &LoadedPlugin,
    held: &HeldElsewhere,
    backfills: bool,
) -> Vec<ShippedLexicon> {
    let origin = p.origin();
    p.lexicons()
        .iter()
        .filter_map(|l| {
            let id = l.get("id").and_then(serde_json::Value::as_str)?;
            let lexicon_type = l
                .pointer("/defs/main/type")
                .and_then(serde_json::Value::as_str)
                .map(str::to_string);
            let status = if held.differs(id) {
                ShippedStatus::HeldElsewhere
            } else if state.lexicons.plugin_owner(id).as_deref() == Some(p.info.id.as_str())
                || state.lexicons.reclaims(id, &origin, l)
            {
                ShippedStatus::Owned
            } else if state.lexicons.held_by_other_than(id, &origin, l) {
                ShippedStatus::Shared
            } else {
                ShippedStatus::Adds
            };
            let held_by = match status {
                ShippedStatus::Shared | ShippedStatus::HeldElsewhere => state.lexicons.holder(id),
                ShippedStatus::Adds | ShippedStatus::Owned => None,
            };
            let record = lexicon_type.as_deref() == Some("record");
            let indexes = match status {
                ShippedStatus::Adds => record,
                ShippedStatus::Owned | ShippedStatus::Shared => state.lexicons.is_indexed(id),
                ShippedStatus::HeldElsewhere => false,
            };
            let compatibility = match held.get(id) {
                Some(Held::Shared(c)) if status == ShippedStatus::Shared => Some(*c),
                _ => None,
            };
            let updatable = updatable(state, held, id);
            Some(ShippedLexicon {
                id: id.to_string(),
                lexicon_type,
                status,
                indexes,
                backfills: status == ShippedStatus::Adds && indexes && backfills,
                held_by,
                compatibility,
                changes: held.changes(id).to_vec(),
                updatable,
            })
        })
        .collect()
}

/// Whether the copy of `id` here is the operator's own, and the plugin's
/// extends it.
fn updatable(state: &AppState, held: &HeldElsewhere, id: &str) -> bool {
    held.get(id)
        == Some(&Held::Shared(
            crate::lexicon::compat::Compatibility::Extends,
        ))
        && state.lexicons.holder(id) == Some(crate::catalog::LexiconHolder::Manual)
}

/// Refuses an `update_lexicons` id the preview didn't mark `updatable`, and
/// gives each the revision its update must still find.
fn check_updates(
    state: &AppState,
    held: &HeldElsewhere,
    updates: &[String],
) -> Result<Vec<(String, i32)>, AppError> {
    updates
        .iter()
        .map(|id| {
            let revision = state
                .lexicons
                .manual_revision(id)
                .filter(|_| updatable(state, held, id));
            revision.map(|r| (id.clone(), r)).ok_or_else(|| {
                AppError::BadRequest(format!(
                    "'{id}' can't be updated to the plugin's copy: only an operator's own lexicon that the plugin's copy extends can"
                ))
            })
        })
        .collect()
}

/// GET /admin/plugins - list every installed plugin, loaded or not,
/// optionally filtered by `?type=library|interpreter|auth`.
pub(super) async fn list(
    State(state): State<AppState>,
    auth: UserAuth,
    Query(q): Query<ListPluginsQuery>,
) -> Result<Json<PluginsListResponse>, AppError> {
    auth.require(Permission::PluginsRead).await?;

    let plugin_type = q
        .plugin_type
        .as_deref()
        .map(|t| {
            PluginType::parse_str(t)
                .ok_or_else(|| AppError::BadRequest(format!("Unknown plugin type '{t}'")))
        })
        .transpose()?;
    let plugins = match plugin_type {
        Some(t) => state.plugin_registry.list_by_type(t).await,
        None => state.plugin_registry.list().await,
    };
    let unloaded: Vec<(String, LoadedPlugin)> = state
        .plugin_registry
        .unloaded()
        .await
        .map_err(AppError::Internal)?
        .into_iter()
        .filter(|(_, p)| plugin_type.is_none_or(|t| p.manifest.is_some() && p.plugin_type() == t))
        .collect();

    let configured = configured_plugins(&state).await;

    let rows = installed_rows(&state).await?;
    let official_guard = state.official_registry.read().await;

    let summaries: Vec<PluginSummary> = plugins
        .into_iter()
        .map(|p| {
            let row = rows.get(&p.info.id).cloned().unwrap_or_default();
            let held = held_elsewhere(&state, &p);
            let mut summary = summarize(
                &p,
                &row,
                entry_for(&row, &p.info.id, &official_guard),
                secrets_configured(&p, &configured),
                None, // Would need to track this in registry
                &held,
            );
            set_instance_fields(&state, &p, &held, &mut summary);
            summary
        })
        .chain(unloaded.iter().map(|(id, p)| {
            let row = rows.get(id).cloned().unwrap_or_default();
            let held = held_elsewhere(&state, p);
            let mut summary = summarize(
                p,
                &row,
                entry_for(&row, id, &official_guard),
                secrets_configured(p, &configured),
                None,
                &held,
            );
            set_instance_fields(&state, p, &held, &mut summary);
            summary.id = id.clone();
            summary.loaded = false;
            summary
        }))
        .collect();

    Ok(Json(PluginsListResponse {
        plugins: summaries,
        encryption_configured: state.config.token_encryption_key.is_some(),
    }))
}

// ---------------------------------------------------------------------------
// Installing from the registry.
// ---------------------------------------------------------------------------

/// The registry installs resolve against: the one the catalogue reads.
pub(super) fn registry_source(state: &AppState) -> Result<&RegistrySource, AppError> {
    let config = &state.official_registry_config;
    match &config.registry {
        Some(source) if !config.disabled => Ok(source),
        _ => Err(AppError::BadRequest(
            "the plugin registry is turned off (PLUGIN_REGISTRY_URL=off)".into(),
        )),
    }
}

pub(super) fn check_selector(selector: &RegistrySelector) -> Result<(), AppError> {
    match (&selector.channel, &selector.version) {
        (Some(_), Some(_)) => Err(AppError::BadRequest(
            "name a channel or a version, not both".into(),
        )),
        (Some(channel), None) if !TRACKS.contains(&channel.as_str()) => Err(AppError::BadRequest(
            format!("channel '{channel}' must be one of {}", TRACKS.join(", ")),
        )),
        _ => Ok(()),
    }
}

/// Why a version may not be installed, or `None` when it may. Says what an
/// operator would act on: the publisher's state and reason, the registry
/// not holding the files, or the version being suspect.
pub(super) fn not_installable_because(view: &VersionView) -> Option<String> {
    if view.installable() {
        return None;
    }
    let mut why = Vec::new();
    if !view.lifecycle.installable {
        why.push(match &view.lifecycle.reason {
            Some(reason) => format!("its publisher marked it {}: {reason}", view.lifecycle.state),
            None => format!("its publisher marked it {}", view.lifecycle.state),
        });
    }
    if view.availability != "available" {
        why.push(format!(
            "the registry doesn't hold its files ({})",
            view.availability
        ));
    }
    if view.suspect {
        why.push(
            "the registry flagged it as suspect because its records changed after it was published"
                .into(),
        );
    }
    Some(format!(
        "{} {} can't be installed: {}",
        view.name,
        view.version,
        why.join("; ")
    ))
}

/// A registry version, resolved, with its artifacts fetched and checked
/// against their CIDs.
struct ResolvedRelease {
    view: VersionView,
    channel: Option<String>,
    preview: loader::PluginPreview,
}

/// Resolve `did`'s project `name` at `version`, or else at `channel`'s
/// current version (`latest` by default), refusing a version that may not be
/// installed, and fetch and verify its artifacts. Nothing is installed.
async fn resolve_release(
    state: &AppState,
    did: &str,
    name: &str,
    selector: &RegistrySelector,
) -> Result<ResolvedRelease, AppError> {
    check_selector(selector)?;
    let source = registry_source(state)?;
    let pick = match &selector.version {
        Some(version) => Pick::Version(version.clone()),
        None => Pick::Channel(selector.channel.as_deref().unwrap_or(LATEST).to_string()),
    };
    let sources = state.plugin_registry.artifacts();
    let found = reference::lookup(&state.http, sources, Some(source), did, name, &pick)
        .await
        .map_err(|e| AppError::BadGateway(e.to_string()))?
        .ok_or_else(|| {
            AppError::NotFound(match &pick {
                Pick::Version(version) => {
                    format!("{did} has published no version {version} of {name}")
                }
                Pick::Channel(channel) => {
                    format!("{did} has published no {name} on the {channel} channel")
                }
            })
        })?;
    let reference::Found {
        view,
        channel,
        install,
    } = found;
    // The publisher recorded for the install is the registry's answer, so it
    // must be the project that was asked for.
    if view.did != did || view.name != name {
        return Err(AppError::BadGateway(format!(
            "the registry answered for {}'s {} when asked for {did}'s {name}",
            view.did, view.name
        )));
    }
    // The caller reviewed one version; a channel that moved since names
    // another, whose capabilities and notes nobody saw.
    if let Some(expected) = &selector.expected_version
        && expected != &view.version
    {
        return Err(AppError::Conflict(format!(
            "{name} resolved to {} where {expected} was previewed; the channel moved, so \
             preview it again",
            view.version
        )));
    }
    if let Some(why) = not_installable_because(&view) {
        return Err(AppError::BadRequest(why));
    }
    if let Err(e) = compat::check_here(view.artifact.happyview_requirement()) {
        return Err(incompatible(format!("{name} {} {e}", view.version)));
    }

    let preview = loader::fetch_registry_artifacts(&state.http, sources, &install)
        .await
        .map_err(|e| AppError::BadRequest(format!("Failed to fetch the plugin: {e}")))?;
    // The project name is the plugin's id; a manifest naming another plugin
    // would install under an id the project doesn't own.
    if preview.manifest.id != name {
        return Err(AppError::BadRequest(format!(
            "{name} {}'s manifest names the plugin '{}', not '{name}'",
            view.version, preview.manifest.id
        )));
    }
    Ok(ResolvedRelease {
        view,
        channel,
        preview,
    })
}

/// How a refusal for a plugin this HappyView can't run is coded, so a client
/// can offer an upgrade without reading the message.
const INCOMPATIBLE: &str = "IncompatibleHappyView";

fn incompatible(message: String) -> AppError {
    AppError::XrpcError {
        status: StatusCode::BAD_REQUEST,
        code: INCOMPATIBLE,
        message,
    }
}

/// A plugin that failed to load. One that calls a host function this
/// HappyView lacks is refused as incompatible; anything else as a bad
/// request, after `context` when there is one.
fn load_failed(context: Option<&str>, e: loader::LoadError) -> AppError {
    match (&e, context) {
        (loader::LoadError::NeedsNewerHappyView { .. }, _) => incompatible(e.to_string()),
        (_, Some(context)) => AppError::BadRequest(format!("{context}: {e}")),
        (_, None) => AppError::BadRequest(e.to_string()),
    }
}

/// A URL or a registry project, exactly one.
pub(super) enum Origin<'a> {
    Url(&'a str),
    Registry(&'a super::types::RegistryProjectRef),
}

fn origin<'a>(
    url: &'a Option<String>,
    registry: &'a Option<super::types::RegistryProjectRef>,
) -> Result<Origin<'a>, AppError> {
    match (url, registry) {
        (Some(url), None) => Ok(Origin::Url(url)),
        (None, Some(project)) => Ok(Origin::Registry(project)),
        _ => Err(AppError::BadRequest(
            "name a plugin by its url or by its registry project, one of the two".into(),
        )),
    }
}

/// POST /admin/plugins/preview - preview a plugin from a URL or a registry
/// project, fetching and checking everything an install would.
pub(super) async fn preview(
    State(state): State<AppState>,
    auth: UserAuth,
    Json(body): Json<PreviewPluginBody>,
) -> Result<Json<PluginPreviewResponse>, AppError> {
    auth.require(Permission::PluginsCreate).await?;
    let origin = origin(&body.url, &body.registry)?;
    preview_of(&state, origin, auth.has(Permission::BackfillCreate))
        .await
        .map(Json)
}

/// What installing the plugin `origin` names would do here, fetched and
/// checked as an install would.
pub(super) async fn preview_of(
    state: &AppState,
    origin: Origin<'_>,
    may_backfill: bool,
) -> Result<PluginPreviewResponse, AppError> {
    let state = state.clone();
    let (preview, registry) = match origin {
        Origin::Url(url) => (
            loader::fetch_manifest(&state.http, url)
                .await
                .map_err(|e| AppError::BadRequest(format!("Failed to fetch manifest: {}", e)))?,
            None,
        ),
        Origin::Registry(project) => {
            let resolved =
                resolve_release(&state, &project.did, &project.name, &project.selector()).await?;
            let registry = PreviewRegistry {
                did: resolved.view.did.clone(),
                name: resolved.view.name.clone(),
                channel: resolved.channel.clone(),
                version: resolved.view.version.clone(),
                version_uri: resolved.view.uri.clone(),
                state: resolved.view.lifecycle.state.clone(),
            };
            (resolved.preview, Some(registry))
        }
    };

    // Download the WASM too, so the capability report and sha256 reflect
    // what would actually be installed. A `CapabilityMismatch` or
    // `UnknownImport` here is surfaced verbatim: it's the reason the
    // plugin cannot be installed.
    let plugin = loader::load_from_manifest(&state.http, &preview, None)
        .await
        .map_err(|e| load_failed(None, e))?;

    let held = held_elsewhere(&state, &plugin);
    check_record_scripts_here(&state, &plugin, &held)?;
    let resolutions = network_lexicons::resolve_all(&state, plugin.manifest.as_ref()).await;
    let declared = network_lexicons::previewed(&state, &plugin, &resolutions).await;
    let cap_fields = capability_fields(&plugin, &held);
    let pres = presentation_fields(&plugin);
    let sha256 = hex::encode(Sha256::digest(&plugin.wasm_bytes));
    let preview_digest = PreviewDigest::of(
        &preview.manifest_url,
        &preview.wasm_url,
        &plugin,
        &held,
        &resolutions,
    );
    let lexicons = shipped_lexicons(&state, &plugin, &held, may_backfill);

    Ok(PluginPreviewResponse {
        id: preview.manifest.id,
        name: preview.manifest.name,
        version: preview.manifest.version,
        description: pres.description,
        icon_url: pres.icon_url,
        banner_url: pres.banner_url,
        auth_type: preview.manifest.auth_type,
        required_secrets: preview
            .manifest
            .required_secrets
            .into_iter()
            .map(|s| super::types::SecretDefinition {
                key: s.key,
                name: s.name,
                description: s.description,
            })
            .collect(),
        manifest_url: preview.manifest_url,
        wasm_url: preview.wasm_url,
        plugin_type: cap_fields.plugin_type,
        namespace: cap_fields.namespace,
        language_id: cap_fields.language_id,
        extensions: cap_fields.extensions,
        dependencies: cap_fields.dependencies,
        allowed_hosts: cap_fields.allowed_hosts,
        capabilities: cap_fields.capabilities,
        lexicons,
        network_lexicons: declared,
        sha256,
        preview_digest,
        registry,
    })
}

/// Everything `plugin` would be granted here must be accepted: each
/// capability, each collection a record-script capability reaches, each host
/// `network:request` reaches, and each lexicon it ships. Used identically by
/// `add` and `reload`, so an update can't widen what the operator agreed to
/// without asking again.
///
/// An omitted field accepts nothing. A plugin that declares and ships nothing
/// still installs with no fields, because there is then nothing to accept.
fn check_consent(
    plugin: &LoadedPlugin,
    held: &HeldElsewhere,
    accepted: &Accepted,
) -> Result<Grants, AppError> {
    let grants = Grants::of(plugin, held);
    let missing = grants.unaccepted(accepted);
    if !missing.is_empty() {
        return Err(AppError::BadRequest(format!(
            "{CONSENT_MISSING}: {}",
            missing.join(", ")
        )));
    }
    Ok(grants)
}

/// How a refusal for missing consent begins.
const CONSENT_MISSING: &str = "capability consent missing";

/// Refuses a plugin that differs from what its preview showed, when the
/// request names that preview.
fn check_previewed(
    expected: Option<&PreviewDigest>,
    preview: &loader::PluginPreview,
    plugin: &LoadedPlugin,
    held: &HeldElsewhere,
    declared: &[network_lexicons::Resolution],
) -> Result<(), AppError> {
    let Some(expected) = expected else {
        return Ok(());
    };
    let actual = PreviewDigest::of(
        &preview.manifest_url,
        &preview.wasm_url,
        plugin,
        held,
        declared,
    );
    if *expected != actual {
        return Err(AppError::Conflict(PREVIEW_CHANGED.into()));
    }
    Ok(())
}

/// How a refusal for a plugin changed since its preview reads.
const PREVIEW_CHANGED: &str =
    "the plugin changed since it was previewed; preview it again and review what it asks for";

/// A record script for a lexicon another source here holds is a named one,
/// so it needs `record_scripts:named` whatever the manifest ships.
fn check_record_scripts_here(
    state: &AppState,
    plugin: &LoadedPlugin,
    held: &HeldElsewhere,
) -> Result<(), AppError> {
    let Some(manifest) = plugin.manifest.as_ref() else {
        return Ok(());
    };
    let Err(e) = crate::plugin::records::validate(manifest, held) else {
        return Ok(());
    };
    let message = e.to_string();
    Err(match e {
        RecordScriptsError::Invalid(_) => AppError::XrpcError {
            status: StatusCode::BAD_REQUEST,
            code: NOT_INSTALLABLE_HERE,
            message,
        },
        RecordScriptsError::HeldElsewhere(ids) => AppError::LexiconConflict {
            message,
            lexicons: ids
                .into_iter()
                .map(|id| HeldLexicon {
                    held_by: state.lexicons.holder(&id),
                    changes: held.changes(&id).to_vec(),
                    id,
                })
                .collect(),
        },
    })
}

/// How a refusal for a plugin read fine that this instance won't install is
/// coded, so a client doesn't say it couldn't read the plugin.
const NOT_INSTALLABLE_HERE: &str = "NotInstallableHere";

/// What the event log records of what an install granted.
fn log_grants(detail: &mut serde_json::Value, grants: &Grants) {
    detail["capabilities"] = serde_json::json!(grants.capability_names());
    let hosts = grants.hosts();
    let collections: std::collections::BTreeMap<_, _> = grants
        .capabilities
        .iter()
        .filter(|(c, reach)| {
            !reach.is_empty()
                && c.as_str() != capabilities::PluginCapability::NetworkRequest.as_str()
        })
        .collect();
    if !collections.is_empty() {
        detail["collections"] = serde_json::json!(collections);
    }
    if !hosts.is_empty() {
        detail["hosts"] = serde_json::json!(hosts);
    }
    if !grants.lexicons.is_empty() {
        detail["shipped_lexicons"] = serde_json::json!(grants.lexicons);
    }
}

/// The registry release a loaded plugin was fetched from, if it was.
fn registry_install_of(p: &LoadedPlugin) -> Option<&RegistryInstall> {
    match &p.source {
        PluginSource::Url { registry, .. } => registry.as_deref(),
        PluginSource::File { .. } => None,
    }
}

fn registry_detail(install: &RegistryInstall) -> serde_json::Value {
    serde_json::json!({
        "did": install.did,
        "name": install.name,
        "channel": install.channel,
        "version": install.version,
    })
}

/// Read a just-installed registry plugin's project into the cache, so the
/// listing can show its state before the next full refresh even when another
/// publisher holds its name in the catalogue. The install has happened; a
/// registry that can't be read now only delays that.
async fn track_installed_project(state: &AppState, name: &str, did: Option<&str>) {
    let Some(did) = did else { return };
    if let Err(e) = crate::plugin::official_registry::refresh_project(
        &state.http,
        &state.official_registry_config,
        &state.official_registry,
        did,
        name,
    )
    .await
    {
        tracing::warn!(plugin = %name, publisher = %did, error = %e, "installed project not cached");
    }
}

/// POST /admin/plugins - add a plugin from a URL or a registry project
pub(super) async fn add(
    State(state): State<AppState>,
    auth: UserAuth,
    Json(body): Json<AddPluginBody>,
) -> Result<Json<PluginSummary>, AppError> {
    auth.require(Permission::PluginsCreate).await?;
    if !body.update_lexicons.is_empty() {
        auth.require(Permission::LexiconsCreate).await?;
    }

    let installed = install(
        &state,
        Install {
            origin: origin(&body.url, &body.registry)?,
            sha256: body.sha256.as_deref(),
            preview_digest: body.preview_digest.as_ref(),
            consent: Consent::Accepted(&body.accepted),
            update_lexicons: &body.update_lexicons,
            actor_did: Some(&auth.did),
            if_absent: false,
            backfill_as: auth
                .has(Permission::BackfillCreate)
                .then_some(auth.did.as_str()),
            may_track_network: auth.has(Permission::LexiconsCreate),
        },
    )
    .await?;
    match installed {
        Installed::Added(summary) => Ok(Json(*summary)),
        Installed::AlreadyInstalled(id) => Err(AppError::Internal(format!(
            "'{id}' was left as it was, which only a default plugin install asks for"
        ))),
    }
}

/// Who consented to the capabilities an install grants.
pub(super) enum Consent<'a> {
    /// What the installer accepted.
    Accepted(&'a Accepted),
    /// The operator, by naming the plugin in configuration: every capability
    /// its manifest declares is accepted, as an admin accepting all of them
    /// in the install dialog would.
    Operator,
}

/// One plugin install, from `POST /admin/plugins` or from the instance's
/// default plugins.
pub(super) struct Install<'a> {
    pub(super) origin: Origin<'a>,
    pub(super) sha256: Option<&'a str>,
    /// The preview the install was made from, which it must still match.
    pub(super) preview_digest: Option<&'a PreviewDigest>,
    pub(super) consent: Consent<'a>,
    /// Operator lexicons to update to the plugin's copy first.
    pub(super) update_lexicons: &'a [String],
    /// Who the event log names; `None` for the instance itself.
    pub(super) actor_did: Option<&'a str>,
    /// Leave a plugin already installed under the same id alone, rather
    /// than replacing it.
    pub(super) if_absent: bool,
    /// Who the backfill of a record lexicon the plugin adds runs as; `None`
    /// starts none.
    pub(super) backfill_as: Option<&'a str>,
    /// Whether the installer may track network lexicons, which a plugin
    /// that declares any needs.
    pub(super) may_track_network: bool,
}

pub(super) enum Installed {
    Added(Box<PluginSummary>),
    /// `if_absent` was set and a plugin with this id was installed.
    AlreadyInstalled(String),
}

/// Fetch, check and install a plugin, record its publisher, and log it.
pub(super) async fn install(state: &AppState, req: Install<'_>) -> Result<Installed, AppError> {
    let Install {
        origin,
        sha256,
        preview_digest,
        consent,
        update_lexicons,
        actor_did,
        if_absent,
        backfill_as,
        may_track_network,
    } = req;
    if matches!(origin, Origin::Registry(_)) && sha256.is_some() {
        return Err(AppError::BadRequest(
            "sha256 checks a plugin added from a url; a registry plugin is checked against \
             the CIDs its version names"
                .into(),
        ));
    }
    let (preview, plugin, mut detail) = match origin {
        Origin::Url(url) => {
            let preview = loader::fetch_manifest(&state.http, url)
                .await
                .map_err(|e| AppError::BadRequest(format!("Failed to fetch manifest: {}", e)))?;
            let plugin = loader::load_from_manifest(&state.http, &preview, sha256)
                .await
                .map_err(|e| load_failed(Some("Failed to load plugin"), e))?;
            (preview, plugin, serde_json::json!({ "url": url }))
        }
        Origin::Registry(project) => {
            let resolved =
                resolve_release(state, &project.did, &project.name, &project.selector()).await?;
            let plugin = loader::load_from_manifest(&state.http, &resolved.preview, None)
                .await
                .map_err(|e| load_failed(Some("Failed to load plugin"), e))?;
            let detail = match &resolved.preview.registry {
                Some(install) => serde_json::json!({ "registry": registry_detail(install) }),
                None => serde_json::json!({}),
            };
            (resolved.preview, plugin, detail)
        }
    };

    let resolutions = declared_lexicons(state, &plugin, may_track_network).await?;

    let _changes = state.plugin_registry.lock_changes().await;
    if if_absent && state.plugin_registry.get(&plugin.info.id).await.is_some() {
        return Ok(Installed::AlreadyInstalled(plugin.info.id.clone()));
    }

    // Everything the plugin would be granted here must be accepted. The
    // operator's consent is to everything the manifest declares and ships.
    let held = held_elsewhere(state, &plugin);
    check_previewed(preview_digest, &preview, &plugin, &held, &resolutions)?;
    check_record_scripts_here(state, &plugin, &held)?;
    let update_revisions = check_updates(state, &held, update_lexicons)?;
    let network_plan = network_lexicons::plan(state, &plugin, &resolutions).await?;
    let grants = match consent {
        Consent::Accepted(accepted) => check_consent(&plugin, &held, accepted)?,
        Consent::Operator => {
            let grants = Grants::of(&plugin, &held);
            tracing::info!(
                plugin = %plugin.info.id,
                capabilities = %grants.capability_names().join(", "),
                "granting a default plugin every capability its manifest declares"
            );
            grants
        }
    };

    let plugin_id = plugin.info.id.clone();
    let registry_publisher = registry_install_of(&plugin).map(|r| r.did.clone());
    let shipped_copies: std::collections::HashMap<String, serde_json::Value> = plugin
        .lexicons()
        .iter()
        .filter_map(|l| Some((l.get("id")?.as_str()?.to_string(), l.clone())))
        .collect();

    refuse_a_bad_surface(state, &plugin).await?;
    // Validate against the dependency graph and register (this also
    // persists to DB).
    state
        .plugin_registry
        .install(plugin)
        .await
        .map_err(|e| AppError::BadRequest(e.to_string()))?;
    let tracked = network_lexicons::apply(state, network_plan).await?;
    let synced = store_lexicons(state, &plugin_id, backfill_as).await?;
    let mut updated = Vec::new();
    let mut not_updated = Vec::new();
    for (id, revision) in update_revisions {
        let Some(copy) = shipped_copies.get(&id) else {
            continue;
        };
        match plugin_lexicons::update_operator_copy(state, &id, revision, copy.clone()).await {
            Ok(true) => updated.push(id),
            Ok(false) => not_updated.push(serde_json::json!({
                "id": id,
                "reason": "it changed after the install was checked",
            })),
            Err(e) => not_updated.push(serde_json::json!({ "id": id, "reason": e.to_string() })),
        }
    }

    match origin {
        Origin::Url(_) => {
            if let Err(e) = forget_registry_project(state, &plugin_id).await {
                tracing::warn!(plugin = %plugin_id, error = ?e, "plugin installed from a url still names its registry project");
            }
            // A URL is no publisher's offer, so nothing is recorded: the
            // plugin is matched to the official project of its name at the
            // next refresh, or to none. The plugin is installed whatever
            // happens here.
            if let Err(e) = set_publisher(state, &plugin_id, None).await {
                tracing::warn!(plugin = %plugin_id, error = ?e, "plugin installed from a url keeps an earlier publisher");
            }
        }
        Origin::Registry(_) => {
            // The registry's answer, checked against the request in
            // `resolve_release`, is whose project this is.
            if let Err(e) = set_publisher(state, &plugin_id, registry_publisher.as_deref()).await {
                tracing::warn!(plugin = %plugin_id, error = ?e, "plugin installed without a recorded publisher");
            }
            track_installed_project(state, &plugin_id, registry_publisher.as_deref()).await;
        }
    }

    let installed =
        state.plugin_registry.get(&plugin_id).await.ok_or_else(|| {
            AppError::Internal(format!("'{plugin_id}' vanished as it was installed"))
        })?;
    let mut summary = summary_of(state, &installed, Some(now_rfc3339())).await?;
    if let Origin::Url(url) = origin {
        summary.url = Some(url.to_string());
        summary.sha256 = sha256.map(String::from);
    }

    log_grants(&mut detail, &grants);
    if synced.changed() || !synced.held_elsewhere.is_empty() || !synced.dropped.is_empty() {
        detail["lexicons"] = serde_json::json!(synced);
    }
    if !updated.is_empty() {
        detail["updated_lexicons"] = serde_json::json!(updated);
    }
    if !not_updated.is_empty() {
        detail["not_updated_lexicons"] = serde_json::json!(not_updated);
    }
    if !tracked.is_empty() {
        detail["network_lexicons"] = serde_json::json!(tracked);
    }
    summary.updated_lexicons = updated;
    summary.not_updated_lexicons = not_updated;

    log_event(
        &state.db,
        EventLog {
            event_type: "plugin.added".to_string(),
            severity: Severity::Info,
            actor_did: actor_did.map(String::from),
            subject: Some(plugin_id),
            detail,
        },
        state.db_backend,
    )
    .await;

    Ok(Installed::Added(Box::new(summary)))
}

/// Resolves each lexicon `plugin` declares, refusing a plugin that declares
/// any when the installer may not track network lexicons.
async fn declared_lexicons(
    state: &AppState,
    plugin: &LoadedPlugin,
    may_track_network: bool,
) -> Result<Vec<network_lexicons::Resolution>, AppError> {
    let declares = plugin
        .manifest
        .as_ref()
        .is_some_and(|m| !m.network_lexicons.is_empty());
    if declares && !may_track_network {
        return Err(AppError::Forbidden(
            "this plugin declares network lexicons, which needs lexicons:create".into(),
        ));
    }
    Ok(network_lexicons::resolve_all(state, plugin.manifest.as_ref()).await)
}

/// Store `plugin_id`'s lexicons, and backfill each record collection it
/// adds as `backfill_as`.
async fn store_lexicons(
    state: &AppState,
    plugin_id: &str,
    backfill_as: Option<&str>,
) -> Result<plugin_lexicons::Synced, AppError> {
    let Some(plugin) = state.plugin_registry.get(plugin_id).await else {
        return Ok(plugin_lexicons::Synced::default());
    };
    let synced = plugin_lexicons::sync(state, &plugin).await?;
    let Some(actor) = backfill_as else {
        return Ok(synced);
    };
    for id in &synced.added {
        let is_record = state
            .lexicons
            .get(id)
            .await
            .is_some_and(|l| l.lexicon_type == crate::lexicon::LexiconType::Record);
        if !is_record || !state.lexicons.is_indexed(id) {
            continue;
        }
        if let Err(e) = state.start_automatic_backfill(id.clone(), actor).await {
            tracing::warn!(plugin = %plugin_id, lexicon = %id, "failed to start backfill for a plugin's lexicon: {e}");
        }
    }
    Ok(synced)
}

/// The keep and remove lists of a plugin removal, as one choice per id.
fn disposals_of(q: &LexiconDisposalQuery) -> Result<plugin_lexicons::Disposals, AppError> {
    let ids = |list: &Option<String>| -> Vec<String> {
        list.as_deref()
            .unwrap_or_default()
            .split(',')
            .map(str::trim)
            .filter(|id| !id.is_empty())
            .map(str::to_string)
            .collect()
    };
    let mut disposals = plugin_lexicons::Disposals::new();
    for id in ids(&q.keep_lexicons) {
        disposals.insert(id, plugin_lexicons::Disposal::Keep);
    }
    for id in ids(&q.remove_lexicons) {
        if disposals
            .insert(id.clone(), plugin_lexicons::Disposal::Remove)
            .is_some()
        {
            return Err(AppError::BadRequest(format!(
                "'{id}' is in both keep_lexicons and remove_lexicons"
            )));
        }
    }
    Ok(disposals)
}

/// DELETE /admin/plugins/{id} - remove a plugin
pub(super) async fn remove(
    State(state): State<AppState>,
    auth: UserAuth,
    Path(plugin_id): Path<String>,
    Query(q): Query<RemovePluginQuery>,
) -> Result<axum::response::Response, AppError> {
    auth.require(Permission::PluginsDelete).await?;
    let disposals = disposals_of(&q.lexicons())?;
    let _changes = state.plugin_registry.lock_changes().await;

    // Every lexicon the removed plugins own needs a choice before anything
    // is removed. `order` is dependents-first: for a forced cascade,
    // everything that depended on `plugin_id` comes out before it does. A
    // plugin that didn't load has nothing depending on it and comes out
    // alone.
    let order = match state
        .plugin_registry
        .removal_order(&plugin_id, q.force)
        .await
    {
        Ok(ids) if ids.is_empty() => {
            if !installed_unloaded(&state, &plugin_id).await? {
                return Err(AppError::NotFound(format!(
                    "Plugin '{}' not found",
                    plugin_id
                )));
            }
            vec![plugin_id.clone()]
        }
        Ok(ids) => ids,
        Err(GraphError::HasDependents { dependents, .. }) => {
            return Ok((
                StatusCode::CONFLICT,
                Json(serde_json::json!({
                    "error": format!(
                        "plugin '{plugin_id}' is required by: {}",
                        dependents.join(", ")
                    ),
                    "dependents": dependents,
                })),
            )
                .into_response());
        }
        Err(e) => return Err(AppError::BadRequest(e.to_string())),
    };
    let mut undecided = Vec::new();
    for id in &order {
        undecided.extend(plugin_lexicons::undecided(&state, id, &disposals).await?);
    }
    if !undecided.is_empty() {
        return Ok((
            StatusCode::CONFLICT,
            Json(serde_json::json!({
                "error": format!(
                    "say whether to keep or remove each lexicon the plugin installed: {}",
                    undecided.join(", ")
                ),
                "lexicons": undecided,
            })),
        )
            .into_response());
    }
    require_disposal_permissions(&auth, &disposals).await?;
    let mut origins = HashMap::new();
    let mut still_tracked = Vec::new();
    for id in &order {
        origins.insert(id.clone(), origin_of(&state, id).await?);
        still_tracked.extend(declared_network_rows(&state, id).await);
    }
    still_tracked.sort();
    still_tracked.dedup();

    // Unloaded first, so nothing runs as the plugins while their lexicons
    // go. Should a release fail after this, the rows stay, and the plugins
    // load again at boot owning what they still own, to be removed again.
    let mut removed = state
        .plugin_registry
        .uninstall(&plugin_id, q.force)
        .await
        .map_err(|e| AppError::BadRequest(e.to_string()))?;
    if removed.is_empty() {
        removed = order;
    }
    for id in &removed {
        state
            .lexicons
            .forget_declarer(&state.db, state.db_backend, id)
            .await?;
    }

    let mut outcome = ReleaseOutcome::default();
    for id in &removed {
        let Some(origin) = origins.remove(id) else {
            continue;
        };
        let released = plugin_lexicons::release(&state, &origin, &disposals, &removed).await?;
        outcome.add(&state, &auth, released).await?;
    }
    let ReleaseOutcome {
        kept,
        removed: removed_lexicons,
        jobs,
        warnings,
    } = outcome;

    // Remove each id from the database and log one event per id.
    for id in &removed {
        let sql = adapt_sql(
            "DELETE FROM happyview_plugins WHERE id = ?",
            state.db_backend,
        );
        crate::db::query(&sql)
            .bind(id)
            .execute(&state.db)
            .await
            .map_err(|e| AppError::Internal(format!("Failed to delete plugin: {}", e)))?;

        log_event(
            &state.db,
            EventLog {
                event_type: "plugin.removed".to_string(),
                severity: Severity::Info,
                actor_did: Some(auth.did.clone()),
                subject: Some(id.clone()),
                detail: serde_json::json!({}),
            },
            state.db_backend,
        )
        .await;
    }

    let touched_lexicons = !(kept.is_empty() && removed_lexicons.is_empty());
    if touched_lexicons {
        log_event(
            &state.db,
            EventLog {
                event_type: "plugin.lexicons_released".to_string(),
                severity: Severity::Info,
                actor_did: Some(auth.did.clone()),
                subject: Some(plugin_id.clone()),
                detail: serde_json::json!({
                    "kept": kept,
                    "removed": removed_lexicons,
                    "delete_records_jobs": jobs,
                }),
            },
            state.db_backend,
        )
        .await;
    }

    if removed == [plugin_id]
        && !touched_lexicons
        && warnings.is_empty()
        && still_tracked.is_empty()
    {
        Ok(StatusCode::NO_CONTENT.into_response())
    } else {
        Ok((
            StatusCode::OK,
            Json(serde_json::json!({
                "removed": removed,
                "lexicons": { "kept": kept, "removed": removed_lexicons },
                "network_lexicons_tracked": still_tracked,
                "delete_records_jobs": jobs,
                "warnings": warnings,
            })),
        )
            .into_response())
    }
}

/// The network lexicons `plugin_id` declares that are tracked here. They
/// stay tracked, and indexed, once it is removed.
async fn declared_network_rows(state: &AppState, plugin_id: &str) -> Vec<String> {
    let declared: Vec<String> = match state.plugin_registry.get(plugin_id).await {
        Some(plugin) => declared_ids(&plugin),
        None => unloaded_plugin(state, plugin_id)
            .await
            .map(|p| declared_ids(&p))
            .unwrap_or_default(),
    };
    declared
        .into_iter()
        .filter(|nsid| state.lexicons.holder(nsid) == Some(LexiconHolder::Network))
        .collect()
}

fn declared_ids(plugin: &LoadedPlugin) -> Vec<String> {
    plugin
        .manifest
        .iter()
        .flat_map(|m| &m.network_lexicons)
        .map(|n| n.nsid.clone())
        .collect()
}

/// Who `plugin_id` is, as the lexicons it ships remember it: loaded, or as
/// its row has it.
async fn origin_of(state: &AppState, plugin_id: &str) -> Result<PluginOrigin, AppError> {
    if let Some(plugin) = state.plugin_registry.get(plugin_id).await {
        return Ok(plugin.origin());
    }
    match unloaded_plugin(state, plugin_id).await {
        Ok(plugin) => Ok(plugin.origin()),
        Err(AppError::NotFound(_)) => Ok(PluginOrigin {
            plugin_id: plugin_id.to_string(),
            publisher_did: None,
        }),
        Err(e) => Err(e),
    }
}

/// `plugin_id` as its row has it, for one installed but not loaded.
async fn unloaded_plugin(state: &AppState, plugin_id: &str) -> Result<LoadedPlugin, AppError> {
    state
        .plugin_registry
        .unloaded()
        .await
        .map_err(AppError::Internal)?
        .into_iter()
        .find_map(|(id, p)| (id == plugin_id).then_some(p))
        .ok_or_else(|| AppError::NotFound(format!("Plugin '{plugin_id}' not found")))
}

/// Whether `plugin_id` is installed though not loaded: its row is there, or
/// it still owns lexicons.
async fn installed_unloaded(state: &AppState, plugin_id: &str) -> Result<bool, AppError> {
    let sql = adapt_sql(
        "SELECT id FROM happyview_plugins WHERE id = ?",
        state.db_backend,
    );
    let row: Option<(String,)> = crate::db::query_as(&sql)
        .bind(plugin_id)
        .fetch_optional(&state.db)
        .await
        .map_err(|e| AppError::Internal(format!("Failed to read plugin: {e}")))?;
    Ok(row.is_some()
        || !state
            .lexicons
            .owned_by_plugin(&state.db, state.db_backend, plugin_id)
            .await?
            .is_empty())
}

/// Keeping a lexicon makes it the operator's, as creating one would.
/// Removing one removes its records, so it needs the permissions deleting
/// those would.
async fn require_disposal_permissions(
    auth: &UserAuth,
    disposals: &plugin_lexicons::Disposals,
) -> Result<(), AppError> {
    if disposals
        .values()
        .any(|d| *d == plugin_lexicons::Disposal::Keep)
    {
        auth.require(Permission::LexiconsCreate).await?;
    }
    if disposals
        .values()
        .any(|d| *d == plugin_lexicons::Disposal::Remove)
    {
        auth.require(Permission::LexiconsDelete).await?;
        auth.require(Permission::RecordsDeleteCollection).await?;
        auth.require(Permission::RecordsDelete).await?;
    }
    Ok(())
}

/// What releasing a plugin's lexicons did, with a job deleting the records
/// of each removed collection.
#[derive(Default)]
struct ReleaseOutcome {
    kept: Vec<String>,
    removed: Vec<String>,
    jobs: Vec<serde_json::Value>,
    warnings: Vec<String>,
}

impl ReleaseOutcome {
    async fn add(
        &mut self,
        state: &AppState,
        auth: &UserAuth,
        released: plugin_lexicons::Released,
    ) -> Result<(), AppError> {
        self.kept.extend(released.kept);
        self.removed.extend(released.removed);
        for handed in released.handed {
            self.warnings.extend(handed.warnings());
        }
        for collection in released.collections {
            if let Some(reason) = super::lexicons::records_not_locally_deletable(state, &collection)
            {
                self.warnings.push(reason);
                continue;
            }
            let job_id = crate::jobs::db::create_job(
                state,
                "happyview.delete-collection",
                &serde_json::json!({ "collection": collection }),
                &auth.did,
                false,
                None,
                None,
            )
            .await?;
            self.jobs
                .push(serde_json::json!({ "collection": collection, "job_id": job_id }));
        }
        Ok(())
    }
}

/// POST /admin/plugins/{id}/dropped-lexicons - keep or remove lexicons the
/// plugin stopped shipping. Any it does not name stay waiting.
pub(super) async fn release_dropped(
    State(state): State<AppState>,
    auth: UserAuth,
    Path(plugin_id): Path<String>,
    Query(q): Query<LexiconDisposalQuery>,
) -> Result<Json<serde_json::Value>, AppError> {
    auth.require(Permission::PluginsCreate).await?;
    let disposals = disposals_of(&q)?;
    if disposals.is_empty() {
        return Err(AppError::BadRequest(
            "name at least one lexicon in keep_lexicons or remove_lexicons".into(),
        ));
    }
    let _changes = state.plugin_registry.lock_changes().await;
    if state.plugin_registry.get(&plugin_id).await.is_none()
        && !installed_unloaded(&state, &plugin_id).await?
    {
        return Err(AppError::NotFound(format!(
            "Plugin '{plugin_id}' not found"
        )));
    }
    require_disposal_permissions(&auth, &disposals).await?;
    let origin = origin_of(&state, &plugin_id).await?;
    let released = plugin_lexicons::release_dropped(&state, &origin, &disposals).await?;
    let mut outcome = ReleaseOutcome::default();
    outcome.add(&state, &auth, released).await?;
    log_event(
        &state.db,
        EventLog {
            event_type: "plugin.lexicons_released".to_string(),
            severity: Severity::Info,
            actor_did: Some(auth.did.clone()),
            subject: Some(plugin_id.clone()),
            detail: serde_json::json!({
                "kept": outcome.kept,
                "removed": outcome.removed,
                "delete_records_jobs": outcome.jobs,
            }),
        },
        state.db_backend,
    )
    .await;
    Ok(Json(serde_json::json!({
        "lexicons": { "kept": outcome.kept, "removed": outcome.removed },
        "dropped_lexicons": plugin_lexicons::dropped(&state, &plugin_id),
        "delete_records_jobs": outcome.jobs,
        "warnings": outcome.warnings,
    })))
}

/// POST /admin/plugins/{id}/reload - reload a plugin from its source. A
/// registry plugin reloads from the registry: by default the version it has,
/// fetched again by CID; with `registry`, its channel's current version,
/// another channel's, or a pinned version. A plugin installed but not loaded
/// reloads from what its row records.
pub(super) async fn reload(
    State(state): State<AppState>,
    auth: UserAuth,
    Path(plugin_id): Path<String>,
    body: Option<Json<super::types::ReloadPluginBody>>,
) -> Result<Json<PluginSummary>, AppError> {
    auth.require(Permission::PluginsCreate).await?;

    let current = match state.plugin_registry.get(&plugin_id).await {
        Some(loaded) => loaded,
        None => std::sync::Arc::new(unloaded_plugin(&state, &plugin_id).await?),
    };

    let (url, sha256) = match &current.source {
        PluginSource::Url { url, sha256, .. } => (url.clone(), sha256.clone()),
        PluginSource::File { .. } => {
            return Err(AppError::BadRequest(
                "Cannot reload file-based plugins via API".into(),
            ));
        }
    };

    let body = body.map(|Json(b)| b);
    let accepted = body
        .as_ref()
        .map(|b| b.accepted.clone())
        .unwrap_or_default();
    let preview_digest = body.as_ref().and_then(|b| b.preview_digest.clone());
    let selector = body.as_ref().and_then(|b| b.registry.clone());
    let new_url = body.as_ref().and_then(|b| b.url.clone());
    let row = installed_row(&state, &plugin_id).await?;
    let installed_release = registry_install_of(&current).cloned();

    let reloaded = match (selector, new_url, installed_release) {
        (Some(_), Some(_), _) => {
            return Err(AppError::BadRequest(
                "name a url or a registry version, not both".into(),
            ));
        }
        (Some(selector), None, installed_release) => {
            let Some((did, name)) = row.project() else {
                return Err(AppError::BadRequest(format!(
                    "'{plugin_id}' wasn't installed from the registry; add it from the registry \
                     to follow a channel"
                )));
            };
            // A recorded install stays with its publisher, as a URL reload
            // does: the project must be the recorded publisher's.
            if !InstalledPublisher::of(row.publisher_did.clone()).accepts(Some(did)) {
                return Err(AppError::Conflict(format!(
                    "'{plugin_id}' was installed from {}'s package, and {did}'s {name} is \
                     not that publisher's. Remove the plugin and add it again to install \
                     another publisher's.",
                    row.publisher_did
                        .as_deref()
                        .unwrap_or("an unrecorded publisher")
                )));
            }
            // Naming neither keeps what it has: the channel it follows, or
            // the version it is pinned to.
            let selector = match (&selector.channel, &selector.version) {
                (None, None) => match &row.registry_channel {
                    Some(channel) => RegistrySelector {
                        channel: Some(channel.clone()),
                        version: None,
                        expected_version: selector.expected_version,
                    },
                    None => RegistrySelector {
                        channel: None,
                        version: Some(
                            installed_release
                                .map(|r| r.version)
                                .unwrap_or_else(|| current.info.version.clone()),
                        ),
                        expected_version: selector.expected_version,
                    },
                },
                _ => selector,
            };
            let resolved = resolve_release(&state, did, name, &selector).await?;
            Reloaded::Registry(Box::new(resolved.preview))
        }
        (None, Some(_), Some(_)) => {
            return Err(AppError::BadRequest(format!(
                "'{plugin_id}' is installed from the registry; reload it by channel or \
                 version, or remove it and add it from the url"
            )));
        }
        (None, None, Some(installed_release)) => Reloaded::Registry(Box::new(
            loader::fetch_registry_artifacts(
                &state.http,
                state.plugin_registry.artifacts(),
                &installed_release,
            )
            .await
            .map_err(|e| AppError::BadRequest(format!("Failed to reload plugin: {e}")))?,
        )),
        (None, new_url, None) => {
            let installed_url = url.clone();
            let (url, sha256) = resolve_reload_url((url, sha256), new_url);
            // A recorded install stays with its publisher, and a URL is no
            // publisher's offer, so it can't be moved to a new one. An
            // unrecorded install has no publisher to hold to.
            if url != installed_url
                && let Some(recorded) = &row.publisher_did
            {
                return Err(AppError::Conflict(format!(
                    "'{plugin_id}' was installed from {recorded}'s package, and a URL can't be \
                     checked against that publisher. Update it from the registry, or remove the \
                     plugin and add it again from the URL."
                )));
            }
            let preview = loader::fetch_manifest(&state.http, &url)
                .await
                .map_err(|e| AppError::BadRequest(format!("Failed to fetch manifest: {}", e)))?;
            Reloaded::Url {
                changed: url != installed_url,
                url,
                sha256,
                preview: Box::new(preview),
            }
        }
    };

    let (preview, sha256) = match &reloaded {
        Reloaded::Registry(preview) => (&**preview, None),
        Reloaded::Url {
            preview, sha256, ..
        } => (&**preview, sha256.clone()),
    };
    let plugin = loader::load_from_manifest(&state.http, preview, sha256.as_deref())
        .await
        .map_err(|e| load_failed(Some("Failed to reload plugin"), e))?;

    // Same consent check `add` performs, so a reloaded version can't bring in
    // a capability the operator never agreed to. Checked before the old
    // plugin is removed, so a refusal here leaves the currently-installed
    // version untouched rather than uninstalling it and then failing to
    // reinstall. A surface that does not parse is refused at the same point
    // for the same reason.
    if plugin.info.id != plugin_id {
        return Err(AppError::BadRequest(format!(
            "the source now holds the plugin '{}', not '{plugin_id}'; add it as a new plugin",
            plugin.info.id
        )));
    }
    let resolutions =
        declared_lexicons(&state, &plugin, auth.has(Permission::LexiconsCreate)).await?;
    let _changes = state.plugin_registry.lock_changes().await;
    if state.plugin_registry.get(&plugin_id).await.is_none()
        && !installed_unloaded(&state, &plugin_id).await?
    {
        return Err(AppError::NotFound(format!(
            "Plugin '{plugin_id}' was removed while it reloaded"
        )));
    }
    let held = held_elsewhere(&state, &plugin);
    check_previewed(
        preview_digest.as_ref(),
        preview,
        &plugin,
        &held,
        &resolutions,
    )?;
    check_record_scripts_here(&state, &plugin, &held)?;
    let grants = check_consent(&plugin, &held, &accepted)?;
    let network_plan = network_lexicons::plan(&state, &plugin, &resolutions).await?;
    refuse_a_bad_surface(&state, &plugin).await?;
    let registry_publisher = registry_install_of(&plugin).map(|r| r.did.clone());
    let mut detail = match registry_install_of(&plugin) {
        Some(install) => serde_json::json!({ "registry": registry_detail(install) }),
        None => serde_json::json!({ "url": plugin_url(&reloaded) }),
    };

    // Registered in place of the old one, which also persists it: its URL,
    // sha256 and registry columns. A refusal leaves the old one, and its row,
    // as they were.
    state
        .plugin_registry
        .install(plugin)
        .await
        .map_err(|e| AppError::BadRequest(e.to_string()))?;

    let tracked = network_lexicons::apply(&state, network_plan).await?;
    let synced = store_lexicons(
        &state,
        &plugin_id,
        auth.has(Permission::BackfillCreate)
            .then_some(auth.did.as_str()),
    )
    .await?;

    match &reloaded {
        // A new URL is no publisher's and no registry project's (the guard
        // above let it through only for an unrecorded install); reloading
        // the same URL keeps both.
        Reloaded::Url { changed: true, .. } => {
            set_publisher(&state, &plugin_id, None).await?;
            forget_registry_project(&state, &plugin_id).await?;
        }
        Reloaded::Url { .. } => {}
        // The project's publisher, which the check above held to the
        // recorded one. An unrecorded install the official publisher
        // updated is the official publisher's from now on.
        Reloaded::Registry(_) => {
            set_publisher(&state, &plugin_id, registry_publisher.as_deref()).await?;
            track_installed_project(&state, &plugin_id, registry_publisher.as_deref()).await;
        }
    }

    log_grants(&mut detail, &grants);
    if synced.changed() || !synced.held_elsewhere.is_empty() || !synced.dropped.is_empty() {
        detail["lexicons"] = serde_json::json!(synced);
    }
    if !tracked.is_empty() {
        detail["network_lexicons"] = serde_json::json!(tracked);
    }

    log_event(
        &state.db,
        EventLog {
            event_type: "plugin.reloaded".to_string(),
            severity: Severity::Info,
            actor_did: Some(auth.did.clone()),
            subject: Some(plugin_id.clone()),
            detail,
        },
        state.db_backend,
    )
    .await;

    let reinstalled =
        state.plugin_registry.get(&plugin_id).await.ok_or_else(|| {
            AppError::Internal(format!("'{plugin_id}' vanished as it was reloaded"))
        })?;
    let mut summary = summary_of(&state, &reinstalled, Some(now_rfc3339())).await?;
    if let Reloaded::Url { url, sha256, .. } = &reloaded {
        summary.url = Some(url.clone());
        summary.sha256 = sha256.clone();
    }
    Ok(Json(summary))
}

/// What a reload fetched: a registry release, verified by CID, or a URL's
/// manifest.
enum Reloaded {
    Registry(Box<loader::PluginPreview>),
    Url {
        url: String,
        sha256: Option<String>,
        /// The URL differs from the one installed.
        changed: bool,
        preview: Box<loader::PluginPreview>,
    },
}

fn plugin_url(reloaded: &Reloaded) -> &str {
    match reloaded {
        Reloaded::Registry(preview) => &preview.manifest_url,
        Reloaded::Url { url, .. } => url,
    }
}

/// GET /admin/plugins/{id}/secrets - get plugin secrets (values masked)
pub(super) async fn get_secrets(
    State(state): State<AppState>,
    auth: UserAuth,
    Path(plugin_id): Path<String>,
) -> Result<Json<PluginSecretsResponse>, AppError> {
    auth.require(Permission::PluginsRead).await?;

    let encryption_key = &state
        .config
        .keyring()
        .ok_or_else(|| AppError::Internal("Encryption key not configured".into()))?;

    // Verify plugin exists
    state
        .plugin_registry
        .get(&plugin_id)
        .await
        .ok_or_else(|| AppError::NotFound(format!("Plugin '{}' not found", plugin_id)))?;

    // Get secrets from plugin_configs table
    let sql = adapt_sql(
        "SELECT config FROM happyview_plugin_configs WHERE plugin_id = ?",
        state.db_backend,
    );

    let row: Option<(String,)> = crate::db::query_as(&sql)
        .bind(&plugin_id)
        .fetch_optional(&state.db)
        .await
        .map_err(|e| AppError::Internal(format!("Failed to fetch config: {}", e)))?;

    let secrets: HashMap<String, String> = match row {
        Some((config_json,)) => {
            let config: serde_json::Value = serde_json::from_str(&config_json)
                .map_err(|e| AppError::Internal(format!("Invalid config JSON: {}", e)))?;

            // Extract and decrypt secrets, then mask for display
            if let Some(secrets_obj) = config.get("secrets").and_then(|s| s.as_object()) {
                masked_secrets(secrets_obj, encryption_key)
            } else {
                HashMap::new()
            }
        }
        None => HashMap::new(),
    };

    Ok(Json(PluginSecretsResponse { plugin_id, secrets }))
}

/// What every secret shows in place of its value. Fixed, so it gives away
/// nothing of the value, and `update_plugin_secrets` reads it as "unchanged".
const SECRET_MASK: &str = "********";

/// Each secret that still opens, masked.
fn masked_secrets(
    secrets: &serde_json::Map<String, serde_json::Value>,
    encryption_key: &crate::plugin::encryption::Keyring,
) -> HashMap<String, String> {
    secrets
        .iter()
        .filter_map(|(name, value)| {
            let encrypted = BASE64.decode(value.as_str()?).ok()?;
            let decrypted = encryption_key.decrypt(&encrypted).ok()?;
            String::from_utf8(decrypted).ok()?;
            Some((name.clone(), SECRET_MASK.to_string()))
        })
        .collect()
}

/// The secrets to store after an update. A value that is exactly
/// [`SECRET_MASK`] keeps the stored one, an empty value clears it, and
/// anything else is the new value. Only the exact mask counts, so a real
/// secret that happens to start with asterisks is still saved.
fn merge_secrets(
    existing: &HashMap<String, String>,
    incoming: HashMap<String, String>,
    encryption_key: &[u8; 32],
) -> Result<serde_json::Map<String, serde_json::Value>, AppError> {
    let mut merged = serde_json::Map::new();
    for (key, value) in incoming {
        if value == SECRET_MASK {
            if let Some(stored) = existing.get(&key) {
                merged.insert(key, serde_json::Value::String(stored.clone()));
            }
        } else if !value.is_empty() {
            let encrypted = encrypt(encryption_key, value.as_bytes())
                .map_err(|e| AppError::Internal(format!("Encryption failed: {}", e)))?;
            merged.insert(key, serde_json::Value::String(BASE64.encode(&encrypted)));
        }
    }
    Ok(merged)
}

/// PUT /admin/plugins/{id}/secrets - update plugin secrets
pub(super) async fn update_secrets(
    State(state): State<AppState>,
    auth: UserAuth,
    Path(plugin_id): Path<String>,
    Json(body): Json<UpdatePluginSecretsBody>,
) -> Result<StatusCode, AppError> {
    auth.require(Permission::PluginsCreate).await?;

    let encryption_key = state
        .config
        .token_encryption_key
        .as_ref()
        .ok_or_else(|| AppError::Internal("Encryption key not configured".into()))?;

    // Verify plugin exists
    state
        .plugin_registry
        .get(&plugin_id)
        .await
        .ok_or_else(|| AppError::NotFound(format!("Plugin '{}' not found", plugin_id)))?;

    // Get existing config or create new one
    let sql = adapt_sql(
        "SELECT config FROM happyview_plugin_configs WHERE plugin_id = ?",
        state.db_backend,
    );

    let row: Option<(String,)> = crate::db::query_as(&sql)
        .bind(&plugin_id)
        .fetch_optional(&state.db)
        .await
        .map_err(|e| AppError::Internal(format!("Failed to fetch config: {}", e)))?;

    let mut config: serde_json::Value = match row {
        Some((config_json,)) => serde_json::from_str(&config_json)
            .map_err(|e| AppError::Internal(format!("Invalid config JSON: {}", e)))?,
        None => serde_json::json!({}),
    };

    // Get existing encrypted secrets to preserve unchanged values
    let existing_secrets: HashMap<String, String> = config
        .get("secrets")
        .and_then(|s| s.as_object())
        .map(|obj| {
            obj.iter()
                .filter_map(|(k, v)| v.as_str().map(|s| (k.clone(), s.to_string())))
                .collect()
        })
        .unwrap_or_default();

    let merged_secrets = merge_secrets(&existing_secrets, body.secrets, encryption_key)?;

    // Update config with merged secrets
    config["secrets"] = serde_json::Value::Object(merged_secrets);

    let config_json = serde_json::to_string(&config)
        .map_err(|e| AppError::Internal(format!("Failed to serialize config: {}", e)))?;

    // Upsert into plugin_configs
    let sql = adapt_sql(
        "INSERT INTO happyview_plugin_configs (plugin_id, config, updated_at) VALUES (?, ?, ?)
         ON CONFLICT (plugin_id) DO UPDATE SET config = EXCLUDED.config, updated_at = EXCLUDED.updated_at",
        state.db_backend,
    );

    crate::db::query(&sql)
        .bind(&plugin_id)
        .bind(&config_json)
        .bind(now_rfc3339())
        .execute(&state.db)
        .await
        .map_err(|e| AppError::Internal(format!("Failed to update secrets: {}", e)))?;

    log_event(
        &state.db,
        EventLog {
            event_type: "plugin.secrets_updated".to_string(),
            severity: Severity::Info,
            actor_did: Some(auth.did.clone()),
            subject: Some(plugin_id),
            detail: serde_json::json!({}),
        },
        state.db_backend,
    )
    .await;

    Ok(StatusCode::NO_CONTENT)
}

/// A plugin's `allowed_hosts` only means anything under
/// `network:request:defined` — the operator has nowhere else to point it,
/// since `network:request` takes its list from the manifest and
/// `network:request:unrestricted` needs none. Both allowed-hosts endpoints
/// refuse a plugin that hasn't declared it, the same way they refuse one
/// that doesn't exist.
fn require_network_request_defined(plugin: &LoadedPlugin) -> Result<(), AppError> {
    if plugin
        .declared_capabilities()
        .contains(&capabilities::PluginCapability::NetworkRequestDefined)
    {
        Ok(())
    } else {
        Err(AppError::BadRequest(format!(
            "plugin '{}' does not declare network:request:defined",
            plugin.info.id
        )))
    }
}

/// GET /admin/plugins/{id}/allowed-hosts - operator-configured hosts for a
/// `network:request:defined` plugin
pub(super) async fn get_allowed_hosts(
    State(state): State<AppState>,
    auth: UserAuth,
    Path(plugin_id): Path<String>,
) -> Result<Json<PluginAllowedHostsResponse>, AppError> {
    auth.require(Permission::PluginsRead).await?;

    let plugin = state
        .plugin_registry
        .get(&plugin_id)
        .await
        .ok_or_else(|| AppError::NotFound(format!("Plugin '{}' not found", plugin_id)))?;
    require_network_request_defined(&plugin)?;

    let hosts = crate::plugin::config::load_allowed_hosts(&state.db, state.db_backend, &plugin_id)
        .await
        .map_err(|e| AppError::Internal(format!("Failed to fetch config: {}", e)))?;

    Ok(Json(PluginAllowedHostsResponse { hosts }))
}

/// PUT /admin/plugins/{id}/allowed-hosts - replace the operator-configured
/// hosts for a `network:request:defined` plugin, returning the stored list
pub(super) async fn update_allowed_hosts(
    State(state): State<AppState>,
    auth: UserAuth,
    Path(plugin_id): Path<String>,
    Json(body): Json<UpdatePluginAllowedHostsBody>,
) -> Result<Json<PluginAllowedHostsResponse>, AppError> {
    auth.require(Permission::PluginsCreate).await?;

    let plugin = state
        .plugin_registry
        .get(&plugin_id)
        .await
        .ok_or_else(|| AppError::NotFound(format!("Plugin '{}' not found", plugin_id)))?;
    require_network_request_defined(&plugin)?;

    crate::plugin::config::store_allowed_hosts(
        &state.db,
        state.db_backend,
        &plugin_id,
        &body.hosts,
    )
    .await?;

    log_event(
        &state.db,
        EventLog {
            event_type: "plugin.allowed_hosts_updated".to_string(),
            severity: Severity::Info,
            actor_did: Some(auth.did.clone()),
            subject: Some(plugin_id),
            detail: serde_json::json!({ "allowed_hosts": &body.hosts }),
        },
        state.db_backend,
    )
    .await;

    Ok(Json(PluginAllowedHostsResponse { hosts: body.hosts }))
}

/// The settings response for `plugin`, from what is stored now.
async fn settings_response(
    state: &AppState,
    plugin: &LoadedPlugin,
) -> Result<PluginSettingsResponse, AppError> {
    let plugin_id = plugin.info.id.as_str();
    let stored =
        crate::plugin::settings::load_stored(&state.db, state.db_backend, plugin_id).await?;
    let definitions = plugin.settings().to_vec();
    let values = crate::plugin::settings::effective(plugin_id, &definitions, &stored);
    Ok(PluginSettingsResponse {
        definitions,
        values,
        stored,
    })
}

/// GET /admin/plugins/{id}/settings - the settings a plugin declares, and
/// their values on this instance
pub(super) async fn get_settings(
    State(state): State<AppState>,
    auth: UserAuth,
    Path(plugin_id): Path<String>,
) -> Result<Json<PluginSettingsResponse>, AppError> {
    auth.require(Permission::PluginsRead).await?;
    let plugin = state
        .plugin_registry
        .get(&plugin_id)
        .await
        .ok_or_else(|| AppError::NotFound(format!("Plugin '{}' not found", plugin_id)))?;
    Ok(Json(settings_response(&state, &plugin).await?))
}

/// PUT /admin/plugins/{id}/settings - replace the operator's settings for a
/// plugin, checked against the types its manifest declares
pub(super) async fn update_settings(
    State(state): State<AppState>,
    auth: UserAuth,
    Path(plugin_id): Path<String>,
    Json(body): Json<UpdatePluginSettingsBody>,
) -> Result<Json<PluginSettingsResponse>, AppError> {
    auth.require(Permission::PluginsCreate).await?;
    let plugin = state
        .plugin_registry
        .get(&plugin_id)
        .await
        .ok_or_else(|| AppError::NotFound(format!("Plugin '{}' not found", plugin_id)))?;
    let values = crate::plugin::settings::validate_values(plugin.settings(), &body.values)
        .map_err(AppError::BadRequest)?;
    // The log names which settings are set, not their values: a value is
    // whatever the plugin asked for, and may be more than an audit trail
    // should hold.
    let keys: Vec<String> = values.keys().cloned().collect();
    crate::plugin::settings::store(&state.db, state.db_backend, &plugin_id, values).await?;

    log_event(
        &state.db,
        EventLog {
            event_type: "plugin.settings_updated".to_string(),
            severity: Severity::Info,
            actor_did: Some(auth.did.clone()),
            subject: Some(plugin_id),
            detail: serde_json::json!({ "keys": keys }),
        },
        state.db_backend,
    )
    .await;

    Ok(Json(settings_response(&state, &plugin).await?))
}

/// POST /admin/plugins/{id}/check-update — read one plugin's project from the
/// registry now. A registry plugin's own project is read, whoever holds its
/// name in the catalogue; any other plugin's is the catalogue entry's.
pub(super) async fn check_update(
    State(state): State<AppState>,
    auth: UserAuth,
    Path(plugin_id): Path<String>,
) -> Result<Json<PluginSummary>, AppError> {
    auth.require(Permission::PluginsCreate).await?;

    let row = installed_row(&state, &plugin_id).await?;
    let fresh = match row.project() {
        Some((did, name)) => {
            crate::plugin::official_registry::refresh_project(
                &state.http,
                &state.official_registry_config,
                &state.official_registry,
                did,
                name,
            )
            .await
        }
        None => {
            crate::plugin::official_registry::refresh_plugin(
                &state.http,
                &state.official_registry_config,
                &state.official_registry,
                &plugin_id,
            )
            .await
        }
    }
    .map_err(|e| AppError::BadRequest(format!("Update check failed: {}", e)))?;

    let current = state
        .plugin_registry
        .get(&plugin_id)
        .await
        .ok_or_else(|| AppError::NotFound(format!("Plugin '{}' not found", plugin_id)))?;
    let configured = secrets_configured(&current, &configured_plugins(&state).await);
    let held = held_elsewhere(&state, &current);
    let mut summary = summarize(&current, &row, fresh.as_ref(), configured, None, &held);
    set_instance_fields(&state, &current, &held, &mut summary);
    Ok(Json(summary))
}

/// GET /admin/plugins/official — list plugins from the official registry cache
pub(super) async fn list_official(
    State(state): State<AppState>,
    auth: UserAuth,
) -> Result<Json<super::types::OfficialPluginsListResponse>, AppError> {
    auth.require(Permission::PluginsRead).await?;

    let guard = state.official_registry.read().await;
    let plugins = guard
        .plugins
        .values()
        .map(|p| super::types::OfficialPluginSummary {
            id: p.id.clone(),
            publisher_did: p.publisher_did.clone(),
            name: p.name.clone(),
            description: p.description.clone(),
            icon_url: p.icon_url.clone(),
            plugin_type: p.plugin_type.clone(),
            latest_version: p.latest_version.clone(),
            channels: p.channels.clone(),
            lifecycle_state: p.lifecycle_state.clone(),
            official: p.official,
            banner_url: p.banner_url.clone(),
            releases: p.releases.clone(),
            sections: p.sections.clone(),
            license: p.license.clone(),
            namespace: p.namespace.clone(),
            keywords: p.keywords.clone(),
            authors: p.authors.clone(),
        })
        .collect::<Vec<_>>();

    Ok(Json(super::types::OfficialPluginsListResponse {
        plugins,
        last_refreshed_at: guard.last_refreshed_at.clone(),
    }))
}

/// A library whose surface does not parse would install and then fail every
/// `require` and every `happyview types` run, so it is refused here, naming
/// what is wrong with it. A surface that cannot be read at all is left to
/// the first call that needs it.
async fn refuse_a_bad_surface(state: &AppState, plugin: &LoadedPlugin) -> Result<(), AppError> {
    if plugin.plugin_type() != PluginType::Library {
        return Ok(());
    }
    // A copy, because the module cache holds on to what it instantiates and
    // the original is about to be installed.
    let probe = std::sync::Arc::new(LoadedPlugin {
        info: plugin.info.clone(),
        source: plugin.source.clone(),
        wasm_bytes: plugin.wasm_bytes.clone(),
        manifest: plugin.manifest.clone(),
    });
    match state.plugin_executor().surface_of(&probe).await {
        Err(e @ crate::plugin::ExecutionError::BadSurface { .. }) => {
            Err(AppError::BadRequest(e.to_string()))
        }
        Err(e) => {
            tracing::warn!(plugin = %plugin.info.id, error = %e, "could not read the library's API surface before install");
            Ok(())
        }
        Ok(_) => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A value mustn't show through its mask, and one whose end falls inside a
    /// multi-byte character mustn't take the request down.
    #[test]
    fn a_secret_masks_the_same_whatever_its_value() {
        let key = [6u8; 32];
        let seal = |value: &str| {
            serde_json::Value::String(BASE64.encode(encrypt(&key, value.as_bytes()).unwrap()))
        };
        let secrets = serde_json::Map::from_iter([
            ("LONG".to_string(), seal("abcdefghijkl")),
            ("MULTIBYTE".to_string(), seal("pässwörd-✨✨✨")),
            ("SHORT".to_string(), seal("ab")),
        ]);

        let masked = masked_secrets(&secrets, &crate::plugin::encryption::Keyring::from(key));

        assert_eq!(masked.len(), 3);
        assert!(masked.values().all(|value| value == SECRET_MASK));
    }
    /// Only the exact mask keeps a stored secret. A new value that merely
    /// starts with asterisks is a new value.
    #[test]
    fn only_the_exact_mask_keeps_a_stored_secret() {
        let key = [6u8; 32];
        let existing = HashMap::from([
            ("KEPT".to_string(), "stored-kept".to_string()),
            ("REPLACED".to_string(), "stored-replaced".to_string()),
            ("CLEARED".to_string(), "stored-cleared".to_string()),
        ]);
        let incoming = HashMap::from([
            ("KEPT".to_string(), SECRET_MASK.to_string()),
            ("REPLACED".to_string(), format!("{SECRET_MASK}-and-more")),
            ("CLEARED".to_string(), String::new()),
        ]);

        let merged = merge_secrets(&existing, incoming, &key).unwrap();

        assert_eq!(merged["KEPT"], "stored-kept");
        let replaced = BASE64.decode(merged["REPLACED"].as_str().unwrap()).unwrap();
        let replaced = crate::plugin::encryption::Keyring::from(key)
            .decrypt(&replaced)
            .unwrap();
        assert_eq!(replaced, b"********-and-more");
        assert!(!merged.contains_key("CLEARED"));
    }

    use crate::plugin::official_registry::{CatalogueEntry, ChannelEntry, ReleaseEntry};

    fn release(version: &str) -> ReleaseEntry {
        ReleaseEntry {
            version: version.into(),
            name: format!("v{version}"),
            published_at: Some("2026-04-10T00:00:00Z".into()),
            body: Some("notes".into()),
            state: "active".into(),
            reason: None,
            suspect: false,
            installable: true,
            happyview_requirement: None,
            incompatible: None,
            availability: "available".into(),
            version_uri: format!("at://did:plc:x/software.release.version/steam.{version}"),
            manifest_cid: String::new(),
            package_cid: String::new(),
            manifest_blob_cid: String::new(),
        }
    }

    fn channel(version: &str) -> ChannelEntry {
        ChannelEntry {
            version: version.into(),
            state: "active".into(),
            installable: true,
            availability: "available".into(),
        }
    }

    /// An official entry whose `latest` points at the first of `versions`.
    fn entry(versions: &[&str]) -> CatalogueEntry {
        CatalogueEntry {
            id: "steam".into(),
            publisher_did: Some(OFFICIAL_PUBLISHER_DID.into()),
            official: true,
            name: "steam".into(),
            description: None,
            icon_url: None,
            plugin_type: "auth".into(),
            channels: [("latest".to_string(), channel(versions[0]))]
                .into_iter()
                .collect(),
            latest_version: Some(versions[0].into()),
            lifecycle_state: "active".into(),
            fingerprint: String::new(),
            releases: versions.iter().map(|v| release(v)).collect(),
            sections: Default::default(),
            license: None,
            namespace: None,
            keywords: Vec::new(),
            authors: Vec::new(),
            banner_url: None,
        }
    }

    fn unrecorded() -> InstalledPublisher {
        InstalledPublisher::Unrecorded
    }

    fn latest(
        installed: &str,
        publisher: &InstalledPublisher,
        entry: Option<&CatalogueEntry>,
    ) -> UpdateInfo {
        compute_update_info(installed, publisher, Follows::Registry(Some(LATEST)), entry)
    }

    #[test]
    fn compute_update_info_flags_update_when_behind() {
        let cached = entry(&["1.2.0", "1.1.0", "1.0.0"]);
        let info = latest("1.0.0", &unrecorded(), Some(&cached));
        assert!(info.update_available);
        assert_eq!(info.latest_version.as_deref(), Some("1.2.0"));
        assert_eq!(info.latest_version_installable, Some(true));
        assert_eq!(info.latest_state.as_deref(), Some("active"));
        assert_eq!(info.pending_releases.len(), 2);
        assert_eq!(info.pending_releases[0].version, "1.2.0");
        assert_eq!(info.pending_releases[1].version, "1.1.0");
    }

    #[test]
    fn compute_update_info_no_update_when_current() {
        let cached = entry(&["1.2.0"]);
        let info = latest("1.2.0", &unrecorded(), Some(&cached));
        assert!(!info.update_available);
        assert_eq!(info.latest_version.as_deref(), Some("1.2.0"));
        assert!(info.pending_releases.is_empty());
    }

    #[test]
    fn a_version_this_happyview_cannot_run_is_not_offered() {
        let mut cached = entry(&["1.2.0", "1.1.0", "1.0.0"]);
        cached.releases[0].incompatible =
            Some("needs HappyView 9.0.0 or later; this instance runs 3.0.0".into());

        let info = latest("1.0.0", &unrecorded(), Some(&cached));
        assert!(!info.update_available);
        assert_eq!(info.latest_version_installable, Some(false));
        let pending: Vec<&str> = info
            .pending_releases
            .iter()
            .map(|r| r.version.as_str())
            .collect();
        assert_eq!(pending, vec!["1.1.0"]);
    }

    /// A channel moved to a version that may not be installed: shown, with
    /// its state, and not offered. Releases in between that may be
    /// installed are still listed.
    #[test]
    fn a_channel_on_a_version_that_is_not_installable_is_not_offered() {
        for (state, availability, suspect) in [
            ("unavailable", "available", false),
            ("retired", "available", false),
            ("active", "deletedAtSource", false),
            ("active", "available", true),
        ] {
            let mut cached = entry(&["1.2.0", "1.1.0", "1.0.0"]);
            let head = cached.channels.get_mut("latest").unwrap();
            head.state = state.into();
            head.availability = availability.into();
            head.installable =
                !matches!(state, "unavailable" | "retired") && availability == "available";
            cached.releases[0].state = state.into();
            cached.releases[0].suspect = suspect;
            cached.releases[0].installable = head.installable && !suspect;

            let info = latest("1.0.0", &unrecorded(), Some(&cached));
            assert!(!info.update_available, "{state}/{availability}/{suspect}");
            assert_eq!(info.latest_version.as_deref(), Some("1.2.0"));
            assert_eq!(info.latest_version_installable, Some(false));
            assert_eq!(info.latest_state.as_deref(), Some(state));
            let pending: Vec<&str> = info
                .pending_releases
                .iter()
                .map(|r| r.version.as_str())
                .collect();
            assert_eq!(pending, vec!["1.1.0"]);
        }
    }

    /// Each channel offers its own track: `latest` its releases, a
    /// prerelease channel its own prereleases, never past where it points.
    #[test]
    fn pending_releases_follow_the_channels_track() {
        let mut cached = entry(&[
            "2.0.0-beta.2",
            "2.0.0-beta.1",
            "1.9.0-alpha.1",
            "1.1.0",
            "1.0.0",
        ]);
        cached.channels = [
            ("latest".to_string(), channel("1.1.0")),
            ("beta".to_string(), channel("2.0.0-beta.1")),
        ]
        .into_iter()
        .collect();
        let versions = |info: UpdateInfo| -> Vec<String> {
            info.pending_releases
                .into_iter()
                .map(|r| r.version)
                .collect()
        };

        assert_eq!(
            versions(latest("1.0.0", &unrecorded(), Some(&cached))),
            vec!["1.1.0"]
        );
        let beta = compute_update_info(
            "1.0.0",
            &unrecorded(),
            Follows::Registry(Some("beta")),
            Some(&cached),
        );
        assert!(beta.update_available);
        assert_eq!(beta.latest_version.as_deref(), Some("2.0.0-beta.1"));
        assert_eq!(versions(beta), vec!["2.0.0-beta.1"]);
        assert!(
            !compute_update_info(
                "1.0.0",
                &unrecorded(),
                Follows::Registry(Some("alpha")),
                Some(&cached),
            )
            .update_available,
            "a channel the project doesn't publish offers nothing"
        );
    }

    fn with_channels(versions: &[&str], channels: &[(&str, &str)]) -> CatalogueEntry {
        let mut cached = entry(versions);
        cached.channels = channels
            .iter()
            .map(|(name, version)| (name.to_string(), channel(version)))
            .collect();
        cached
    }

    fn following(installed: &str, channel: Option<&str>, cached: &CatalogueEntry) -> UpdateInfo {
        compute_update_info(
            installed,
            &unrecorded(),
            Follows::Registry(channel),
            Some(cached),
        )
    }

    #[test]
    fn a_prerelease_follower_is_shown_a_newer_stable_release() {
        let cached = with_channels(
            &["1.0.0", "1.0.0-beta.5"],
            &[("latest", "1.0.0"), ("beta", "1.0.0-beta.5")],
        );
        let info = following("1.0.0-beta.5", Some("beta"), &cached);
        assert_eq!(info.stable_version.as_deref(), Some("1.0.0"));
        assert!(!info.update_available);
        assert_eq!(info.latest_version.as_deref(), Some("1.0.0-beta.5"));
    }

    #[test]
    fn a_follower_of_a_channel_the_project_dropped_is_shown_stable() {
        let cached = with_channels(&["1.0.0", "1.0.0-alpha.7"], &[("latest", "1.0.0")]);
        let info = following("1.0.0-alpha.7", Some("alpha"), &cached);
        assert_eq!(info.stable_version.as_deref(), Some("1.0.0"));
        assert!(!info.update_available);
    }

    #[test]
    fn stable_is_not_shown_unless_it_is_newer() {
        let cached = with_channels(
            &["1.1.0", "2.0.0-beta.1"],
            &[("latest", "1.1.0"), ("beta", "2.0.0-beta.1")],
        );
        assert_eq!(
            following("2.0.0-beta.1", Some("beta"), &cached).stable_version,
            None
        );
        assert_eq!(
            following("1.0.0", Some("beta"), &cached).stable_version,
            None
        );
        assert_eq!(
            following("1.2.0-beta.1", Some("beta"), &cached).stable_version,
            None
        );
    }

    #[test]
    fn stable_is_not_shown_when_it_cannot_be_installed() {
        let mut cached = with_channels(
            &["1.0.0", "1.0.0-beta.5"],
            &[("latest", "1.0.0"), ("beta", "1.0.0-beta.5")],
        );
        cached.channels.get_mut("latest").unwrap().installable = false;
        assert_eq!(
            following("1.0.0-beta.5", Some("beta"), &cached).stable_version,
            None
        );

        let mut cached = with_channels(
            &["1.0.0", "1.0.0-beta.5"],
            &[("latest", "1.0.0"), ("beta", "1.0.0-beta.5")],
        );
        cached.releases[0].incompatible =
            Some("needs HappyView 9.0.0 or later; this instance runs 3.0.0".into());
        assert_eq!(
            following("1.0.0-beta.5", Some("beta"), &cached).stable_version,
            None
        );
    }

    #[test]
    fn latest_followers_and_pinned_installs_are_not_shown_stable() {
        let cached = with_channels(
            &["1.0.0", "1.0.0-beta.5"],
            &[("latest", "1.0.0"), ("beta", "1.0.0-beta.5")],
        );
        assert_eq!(
            following("1.0.0-beta.5", Some(LATEST), &cached).stable_version,
            None
        );
        assert_eq!(
            following("1.0.0-beta.5", None, &cached).stable_version,
            None
        );
    }

    /// A pinned install is shown where `latest` stands and offered nothing.
    #[test]
    fn a_pinned_install_is_offered_nothing() {
        let cached = entry(&["1.2.0", "1.0.0"]);
        let info = compute_update_info(
            "1.0.0",
            &unrecorded(),
            Follows::Registry(None),
            Some(&cached),
        );
        assert!(!info.update_available);
        assert_eq!(info.latest_version.as_deref(), Some("1.2.0"));
        assert!(info.pending_releases.is_empty());
    }

    fn stranger(versions: &[&str]) -> CatalogueEntry {
        CatalogueEntry {
            official: false,
            publisher_did: Some("did:plc:someoneelse".into()),
            ..entry(versions)
        }
    }

    /// An install is offered only its own publisher's releases: an official
    /// install never sees a stranger's entry under its id, and a stranger's
    /// install never sees the official one.
    #[test]
    fn an_install_is_only_updated_by_its_own_publisher() {
        let official = InstalledPublisher::Recorded(OFFICIAL_PUBLISHER_DID.into());
        let theirs = InstalledPublisher::Recorded("did:plc:someoneelse".into());
        let third = InstalledPublisher::Recorded("did:plc:third".into());

        assert!(latest("1.0.0", &official, Some(&entry(&["1.2.0"]))).update_available);
        let info = latest("1.0.0", &official, Some(&stranger(&["9.0.0"])));
        assert!(!info.update_available);
        assert!(info.latest_version.is_none());

        assert!(latest("1.0.0", &theirs, Some(&stranger(&["9.0.0"]))).update_available);
        assert!(!latest("1.0.0", &theirs, Some(&entry(&["1.2.0"]))).update_available);
        assert!(!latest("1.0.0", &third, Some(&stranger(&["9.0.0"]))).update_available);
    }

    /// A row that recorded no publisher is tied to none, so only the
    /// official publisher's entry is offered to it.
    #[test]
    fn an_unrecorded_install_is_only_updated_by_the_official_publisher() {
        assert!(!latest("1.0.0", &unrecorded(), Some(&stranger(&["9.0.0"]))).update_available);
        assert!(latest("1.0.0", &unrecorded(), Some(&entry(&["1.2.0"]))).update_available);
    }

    #[test]
    fn compute_update_info_no_cache_entry() {
        let info = latest("1.2.0", &unrecorded(), None);
        assert!(!info.update_available);
        assert!(info.latest_version.is_none());
        assert!(info.pending_releases.is_empty());
    }

    fn attached(installed: &str, entry: &CatalogueEntry) -> UpdateInfo {
        compute_update_info(
            installed,
            &unrecorded(),
            Follows::Attached(Some(LATEST)),
            Some(entry),
        )
    }

    /// A URL install with no registry project is offered nothing, whatever
    /// the catalogue holds under its id.
    #[test]
    fn a_url_install_with_no_project_is_offered_nothing() {
        let cached = entry(&["9.0.0", "1.0.0"]);
        let info = compute_update_info("1.0.0", &unrecorded(), Follows::Nothing, Some(&cached));
        assert!(!info.update_available);
        assert!(info.latest_version.is_none());
        assert!(info.pending_releases.is_empty());
        let row = InstalledRow::default();
        assert!(matches!(row.follows(), Follows::Nothing));
    }

    /// An attached install whose version isn't semver can't be placed
    /// against the channel, so nothing is offered.
    #[test]
    fn compute_update_info_handles_malformed_installed_version() {
        let cached = entry(&["1.2.0"]);
        let info = attached("not-semver", &cached);
        assert!(!info.update_available);
        assert_eq!(info.latest_version.as_deref(), Some("1.2.0"));
        assert!(info.pending_releases.is_empty());
    }

    /// A URL install attached to its project is offered only a newer
    /// version until it is first installed by CID: one installed ahead of
    /// its channel isn't offered the older version. Once installed by CID it
    /// follows the channel wherever it goes.
    #[test]
    fn an_attached_install_ahead_of_its_channel_is_offered_nothing() {
        let cached = entry(&["0.4.0"]);
        let info = attached("0.5.0-alpha.3", &cached);
        assert!(!info.update_available);
        assert!(info.pending_releases.is_empty());
        assert!(attached("0.3.0", &cached).update_available);

        let mut row = registry_row(Some(LATEST));
        assert!(matches!(row.follows(), Follows::Registry(Some(LATEST))));
        row.installed_by_cid = false;
        assert!(matches!(row.follows(), Follows::Attached(Some(LATEST))));
    }

    /// A registry install follows its channel wherever the publisher points
    /// it, even back to an older version.
    #[test]
    fn a_registry_install_is_offered_whatever_its_channel_names() {
        let cached = entry(&["0.4.0"]);
        assert!(latest("0.5.0-alpha.3", &unrecorded(), Some(&cached)).update_available);
        assert!(latest("not-semver", &unrecorded(), Some(&cached)).update_available);
    }

    fn registry_row(channel: Option<&str>) -> InstalledRow {
        InstalledRow {
            publisher_did: Some(OFFICIAL_PUBLISHER_DID.into()),
            registry_did: Some(OFFICIAL_PUBLISHER_DID.into()),
            registry_name: Some("steam".into()),
            registry_channel: channel.map(str::to_owned),
            version_uri: Some("at://did:plc:x/software.release.version/steam.1.0.0".into()),
            unresolved: false,
            installed_by_cid: true,
        }
    }

    /// The installed version's own state and reason, and where the followed
    /// channel stands, from the project's catalogue entry.
    #[test]
    fn registry_status_reads_the_installed_versions_state() {
        let mut cached = entry(&["1.2.0", "1.0.0"]);
        cached.releases[1].state = "retired".into();
        cached.releases[1].reason = Some("leaks tokens".into());
        cached.channels.get_mut("latest").unwrap().state = "deprecated".into();
        cached.releases[0].state = "deprecated".into();

        let status =
            registry_status(&registry_row(Some("latest")), "1.0.0", Some(&cached)).unwrap();
        assert_eq!(status.installed_state.as_deref(), Some("retired"));
        assert_eq!(status.installed_reason.as_deref(), Some("leaks tokens"));
        assert_eq!(status.channel_state.as_deref(), Some("deprecated"));
        assert_eq!(status.channel.as_deref(), Some("latest"));

        // Another publisher's project under the same name says nothing
        // about this one.
        let status = registry_status(
            &registry_row(Some("latest")),
            "1.0.0",
            Some(&stranger(&["1.0.0"])),
        )
        .unwrap();
        assert!(status.installed_state.is_none());
        assert!(status.channel_state.is_none());
    }

    /// A plugin with no project is reported only when it was flagged
    /// unresolved.
    #[test]
    fn registry_status_is_absent_for_a_plain_install() {
        assert!(registry_status(&InstalledRow::default(), "1.0.0", None).is_none());
        let flagged = InstalledRow {
            unresolved: true,
            ..Default::default()
        };
        let status = registry_status(&flagged, "1.0.0", None).unwrap();
        assert!(status.unresolved);
        assert!(status.did.is_none());
    }

    #[test]
    fn a_selector_names_one_known_channel_or_a_version() {
        let ok = |channel: Option<&str>, version: Option<&str>| {
            check_selector(&RegistrySelector {
                channel: channel.map(str::to_owned),
                version: version.map(str::to_owned),
                expected_version: None,
            })
            .is_ok()
        };
        assert!(ok(None, None));
        assert!(ok(Some("beta"), None));
        assert!(ok(None, Some("1.0.0")));
        assert!(!ok(Some("latest"), Some("1.0.0")));
        assert!(!ok(Some("stable"), None));
    }

    #[test]
    fn resolve_reload_url_uses_override_and_clears_sha() {
        let current = ("https://old".to_string(), Some("deadbeef".to_string()));
        let (url, sha) = resolve_reload_url(current, Some("https://new".into()));
        assert_eq!(url, "https://new");
        assert_eq!(sha, None);
    }

    #[test]
    fn resolve_reload_url_keeps_current_without_a_new_url() {
        let current = ("https://old".to_string(), Some("deadbeef".to_string()));
        let (url, sha) = resolve_reload_url(current, None);
        assert_eq!(url, "https://old");
        assert_eq!(sha.as_deref(), Some("deadbeef"));
    }
}
