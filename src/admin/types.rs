use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::rate_limit::BudgetScope;

// ---------------------------------------------------------------------------
// Lexicon types
// ---------------------------------------------------------------------------

#[derive(Serialize)]
pub(super) struct LexiconSummary {
    pub(super) id: String,
    pub(super) revision: i32,
    pub(super) lexicon_type: String,
    pub(super) backfill: bool,
    /// The layer answering for this id, under the name the dashboard has
    /// always read. `layer` says the same and is what new clients should read.
    pub(super) source: String,
    pub(super) layer: crate::catalog::Layer,
    /// Project-relative file path, for a project lexicon only.
    pub(super) path: Option<String>,
    /// A stored row sits under this project file and answers again when the
    /// file goes.
    pub(super) shadows_stored: bool,
    /// Listed in `happyview.toml`'s `[network_lexicons] include`, so a delete
    /// is refused: the file would restore it at the next boot.
    pub(super) declared: bool,
    pub(super) authority_did: Option<String>,
    /// The plugin that installed it, while it owns it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) plugin_id: Option<String>,
    /// When the plugin stopped shipping it. It stays in use, and the
    /// plugin's, until the operator keeps or removes it.
    #[serde(
        skip_serializing_if = "Option::is_none",
        serialize_with = "crate::db::serialize_timestamp_opt"
    )]
    pub(super) plugin_dropped_at: Option<String>,
    #[serde(serialize_with = "crate::db::serialize_timestamp_opt")]
    pub(super) last_fetched_at: Option<String>,
    /// `None` for a project lexicon, which has no row.
    #[serde(serialize_with = "crate::db::serialize_timestamp_opt")]
    pub(super) created_at: Option<String>,
    #[serde(serialize_with = "crate::db::serialize_timestamp_opt")]
    pub(super) updated_at: Option<String>,
    /// For record-type lexicons: the `properties` object from `defs.main.record`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) record_schema: Option<Value>,
    pub(super) token_cost: Option<i32>,
    /// Whether the ingest watches this record lexicon's collection.
    pub(super) indexed: bool,
    /// Whether a call to this query or procedure pays its token cost. True
    /// for every other type, where it means nothing.
    pub(super) rate_limited: bool,
    /// For a project lexicon edited in the dashboard since the last deploy:
    /// when, and by whom.
    pub(super) edited_since_deploy: Option<crate::project::deploy::EditedMark>,
    /// Defined by a file on this instance's disk (`HAPPYVIEW_PROJECT`), so the
    /// dashboard can't change it. A deployed project's lexicons are editable.
    pub(super) locked: bool,
    /// `defs.main.description`, when the lexicon has one.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) description: Option<String>,
    /// Records indexed under a record lexicon's collection, when the list was
    /// asked for counts (`?counts=true`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) record_count: Option<i64>,
}

impl From<crate::catalog::LexiconListing> for LexiconSummary {
    fn from(l: crate::catalog::LexiconListing) -> Self {
        use crate::lexicon::{LexiconType, ParsedLexicon};
        let description = l.lexicon_json["defs"]["main"]["description"]
            .as_str()
            .map(str::to_string);
        let parsed = ParsedLexicon::parse(l.lexicon_json, l.revision, None);
        let lexicon_type = parsed
            .as_ref()
            .map(|p| format!("{:?}", p.lexicon_type).to_lowercase())
            .unwrap_or_else(|_| "unknown".into());
        let record_schema = parsed
            .ok()
            .filter(|p| p.lexicon_type == LexiconType::Record)
            .and_then(|p| p.record_schema);
        Self {
            id: l.id,
            revision: l.revision,
            lexicon_type,
            backfill: l.backfill,
            source: l.layer.as_str().to_string(),
            layer: l.layer,
            path: l.path.as_deref().map(crate::catalog::path_string),
            shadows_stored: l.shadows_stored,
            declared: false,
            authority_did: l.authority_did,
            plugin_id: l.plugin_id,
            plugin_dropped_at: l.plugin_dropped_at,
            last_fetched_at: l.last_fetched_at,
            created_at: l.created_at,
            updated_at: l.updated_at,
            record_schema,
            token_cost: l.token_cost,
            indexed: l.indexed,
            rate_limited: l.rate_limited,
            edited_since_deploy: None,
            locked: false,
            description,
            record_count: None,
        }
    }
}

#[derive(Deserialize)]
pub(super) struct UploadLexiconBody {
    pub(super) lexicon_json: Value,
    /// Left out, a dashboard lexicon backfills and a project lexicon keeps
    /// its setting.
    pub(super) backfill: Option<bool>,
    /// Left out: a dashboard lexicon has none and a project lexicon keeps
    /// its own. `null` removes a project lexicon's.
    #[serde(default, deserialize_with = "present")]
    pub(super) token_cost: Option<Option<i32>>,
    /// Left out, an update keeps the stored setting and a new lexicon is
    /// indexed, so a client that predates the field never flips it.
    pub(super) indexed: Option<bool>,
    /// Left out, an update keeps the stored setting and a new lexicon is
    /// rate limited, as with `indexed`.
    pub(super) rate_limited: Option<bool>,
}

/// A field that may be left out (`None`) or sent as `null` (`Some(None)`).
fn present<'de, D, T>(d: D) -> Result<Option<Option<T>>, D::Error>
where
    D: serde::Deserializer<'de>,
    T: Deserialize<'de>,
{
    Option::<T>::deserialize(d).map(Some)
}

// ---------------------------------------------------------------------------
// Stats types
// ---------------------------------------------------------------------------

#[derive(Serialize)]
pub(super) struct StatsResponse {
    pub(super) total_records: i64,
    pub(super) collections: Vec<CollectionStat>,
}

#[derive(Serialize)]
pub(super) struct CountsResponse {
    /// Admin users (seats), including the super user.
    pub users: i64,
    /// Registered API clients, active or not.
    pub api_clients: i64,
}

#[derive(Serialize)]
pub(super) struct IngestResponse {
    /// `INGEST_PAUSED`: no record source or backfill runs.
    pub paused: bool,
    pub reason: Option<crate::config::PauseReason>,
}

#[derive(Serialize)]
pub(super) struct CollectionStat {
    pub(super) collection: String,
    pub(super) count: i64,
    /// Whether the ingest watches this collection; rows in an unindexed one
    /// were written locally.
    pub(super) indexed: bool,
}

// ---------------------------------------------------------------------------
// Network lexicon types
// ---------------------------------------------------------------------------

#[derive(Deserialize)]
pub(super) struct AddNetworkLexiconBody {
    pub(super) nsid: String,
    #[serde(default)]
    pub(super) backfill: bool,
    /// Left out, an existing lexicon keeps its setting and a new one is indexed.
    pub(super) indexed: Option<bool>,
}

#[derive(Serialize)]
pub(super) struct NetworkLexiconSummary {
    pub(super) nsid: String,
    pub(super) authority_did: String,
    #[serde(serialize_with = "crate::db::serialize_timestamp_opt")]
    pub(super) last_fetched_at: Option<String>,
    #[serde(serialize_with = "crate::db::serialize_timestamp")]
    pub(super) created_at: String,
    pub(super) declared: bool,
    pub(super) indexed: bool,
}

// ---------------------------------------------------------------------------
// User management types
// ---------------------------------------------------------------------------

#[derive(Deserialize)]
pub(super) struct CreateUserBody {
    pub(super) did: String,
    pub(super) template: Option<super::permissions::Template>,
    pub(super) permissions: Option<Vec<String>>,
}

#[derive(Serialize)]
pub(super) struct UserSummary {
    pub(super) id: String,
    pub(super) did: String,
    pub(super) is_super: bool,
    pub(super) permissions: Vec<String>,
    #[serde(serialize_with = "crate::db::serialize_timestamp")]
    pub(super) created_at: String,
    #[serde(serialize_with = "crate::db::serialize_timestamp_opt")]
    pub(super) last_used_at: Option<String>,
}

/// GET /admin/me: the caller, and what this request may do.
#[derive(Serialize)]
pub(super) struct CallerSummary {
    pub(super) did: String,
    pub(super) is_super: bool,
    pub(super) permissions: Vec<&'static str>,
}

// ---------------------------------------------------------------------------
// API key types
// ---------------------------------------------------------------------------

#[derive(Deserialize)]
pub(super) struct CreateApiKeyBody {
    pub(super) name: String,
    pub(super) permissions: Vec<String>,
}

#[derive(Serialize)]
pub(super) struct ApiKeySummary {
    pub(super) id: String,
    pub(super) name: String,
    pub(super) key_prefix: String,
    pub(super) permissions: Vec<String>,
    #[serde(serialize_with = "crate::db::serialize_timestamp")]
    pub(super) created_at: String,
    #[serde(serialize_with = "crate::db::serialize_timestamp_opt")]
    pub(super) last_used_at: Option<String>,
    #[serde(serialize_with = "crate::db::serialize_timestamp_opt")]
    pub(super) revoked_at: Option<String>,
}

#[derive(Serialize)]
pub(super) struct CreateApiKeyResponse {
    pub(super) id: String,
    pub(super) name: String,
    pub(super) key: String,
    pub(super) key_prefix: String,
    pub(super) permissions: Vec<String>,
}

// ---------------------------------------------------------------------------
// Script variable types
// ---------------------------------------------------------------------------

#[derive(Serialize)]
pub(super) struct ScriptVariableSummary {
    pub(super) key: String,
    pub(super) preview: String,
    /// The value can't be read with this instance's key. Setting the variable
    /// again replaces it.
    pub(super) unreadable: bool,
    #[serde(serialize_with = "crate::db::serialize_timestamp")]
    pub(super) created_at: String,
    #[serde(serialize_with = "crate::db::serialize_timestamp")]
    pub(super) updated_at: String,
}

#[derive(Deserialize)]
pub(super) struct UpsertScriptVariableBody {
    pub(super) key: String,
    pub(super) value: String,
}

// ---------------------------------------------------------------------------
// Labeler subscription types
// ---------------------------------------------------------------------------

#[derive(Deserialize)]
pub(super) struct AddLabelerBody {
    pub(super) did: String,
}

#[derive(Serialize)]
pub(super) struct LabelerSummary {
    pub(super) declared: bool,
    pub(super) did: String,
    pub(super) status: String,
    pub(super) cursor: Option<i64>,
    #[serde(serialize_with = "crate::db::serialize_timestamp")]
    pub(super) created_at: String,
    #[serde(serialize_with = "crate::db::serialize_timestamp")]
    pub(super) updated_at: String,
}

#[derive(Deserialize)]
pub(super) struct UpdateLabelerBody {
    pub(super) status: String,
}

// ---------------------------------------------------------------------------
// Settings types
// ---------------------------------------------------------------------------

#[derive(Serialize)]
pub(super) struct SettingEntry {
    pub(super) key: String,
    pub(super) value: String,
    pub(super) source: String,
}

#[derive(Deserialize)]
pub(super) struct UpsertSettingBody {
    pub(super) value: String,
}

// ---------------------------------------------------------------------------
// User permission / transfer types
// ---------------------------------------------------------------------------

#[derive(Deserialize)]
pub(super) struct UpdatePermissionsBody {
    #[serde(default)]
    pub(super) grant: Vec<String>,
    #[serde(default)]
    pub(super) revoke: Vec<String>,
}

#[derive(Deserialize)]
pub(super) struct TransferSuperBody {
    pub(super) target_user_id: String,
}

// ---------------------------------------------------------------------------
// Plugin types
// ---------------------------------------------------------------------------

#[derive(Serialize)]
pub(super) struct PluginsListResponse {
    pub(super) plugins: Vec<PluginSummary>,
    pub(super) encryption_configured: bool,
}

#[derive(Serialize)]
pub(super) struct PluginSummary {
    pub(super) id: String,
    pub(super) name: String,
    pub(super) version: String,
    /// What a surface shows about a plugin before it shows what it does.
    /// Each is independently optional: a plugin may carry an icon, a banner,
    /// both, or neither.
    pub(super) description: Option<String>,
    pub(super) icon_url: Option<String>,
    pub(super) banner_url: Option<String>,
    pub(super) source: String,
    pub(super) url: Option<String>,
    pub(super) sha256: Option<String>,
    pub(super) enabled: bool,
    /// Whether it's running. One installed but not loaded is summarized
    /// from its row: what it was last accepted with, and no module.
    pub(super) loaded: bool,
    pub(super) auth_type: String,
    pub(super) required_secrets: Vec<SecretDefinition>,
    /// The hooks the operator may implement as scripts.
    pub(super) hooks: Vec<crate::plugin::hooks::HookDefinition>,
    /// The lexicons the plugin installed and still owns. Removing the plugin
    /// asks what to do with each.
    pub(super) lexicons: Vec<String>,
    /// Lexicons the plugin installed and no longer ships. Each stays in use
    /// until the operator keeps or removes it.
    pub(super) dropped_lexicons: Vec<String>,
    /// Every lexicon the plugin ships, and where each stands here.
    pub(super) shipped_lexicons: Vec<ShippedLexicon>,
    /// On an install, the operator's own lexicons updated to the plugin's
    /// copy as `update_lexicons` asked.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub(super) updated_lexicons: Vec<String>,
    /// Those `update_lexicons` asked for that weren't updated, and why.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub(super) not_updated_lexicons: Vec<serde_json::Value>,
    /// What the manifest at the plugin's URL asked beyond the operator's
    /// consent when it loaded, left out until a reload accepts it.
    pub(super) beyond_consent: Vec<String>,
    /// The collections whose record events the plugin's own script hears
    /// before the operator's.
    pub(super) record_scripts: Vec<String>,
    /// Whether all required secrets have been configured
    pub(super) secrets_configured: bool,
    #[serde(serialize_with = "crate::db::serialize_timestamp_opt")]
    pub(super) loaded_at: Option<String>,
    #[serde(default)]
    pub(super) update_available: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) latest_version: Option<String>,
    #[serde(default)]
    pub(super) pending_releases: Vec<crate::plugin::official_registry::ReleaseEntry>,
    /// Whether `latest_version` may be installed. An operator sees a channel
    /// that moved to a version they can't take, rather than no offer at all.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) latest_version_installable: Option<bool>,
    /// The lifecycle state of `latest_version`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) latest_state: Option<String>,
    /// The `latest` channel's version, for a plugin following a prerelease
    /// channel, when it may be installed and is newer than both the installed
    /// version and the followed channel's.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) stable_version: Option<String>,
    /// The registry project the plugin is installed from. `None` for a
    /// plugin installed from a URL or a file and not matched to one.
    pub(super) registry: Option<PluginRegistryStatus>,
    pub(super) plugin_type: String,
    pub(super) namespace: Option<String>,
    /// An interpreter's language, as scripts name it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) language_id: Option<String>,
    /// The file extensions an interpreter runs. Empty for any other plugin.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(super) extensions: Vec<String>,
    #[serde(default)]
    pub(super) dependencies: Vec<crate::plugin::PluginDependency>,
    #[serde(default)]
    pub(super) allowed_hosts: Vec<String>,
    pub(super) capabilities: crate::plugin::capabilities::CapabilityReport,
}

/// Where an installed plugin stands in the registry.
#[derive(Serialize)]
pub(super) struct PluginRegistryStatus {
    /// The publisher's DID and the project name. `None` for a URL install
    /// that could not be matched to a project.
    pub(super) did: Option<String>,
    pub(super) name: Option<String>,
    /// The channel the install follows; `None` when pinned to a version.
    pub(super) channel: Option<String>,
    pub(super) version_uri: Option<String>,
    /// The installed version's lifecycle state, and the publisher's reason
    /// for it. `None` when the catalogue doesn't hold the project.
    pub(super) installed_state: Option<String>,
    pub(super) installed_reason: Option<String>,
    /// The lifecycle state of the version the followed channel points at.
    pub(super) channel_state: Option<String>,
    /// A URL install that no registry project matched.
    pub(super) unresolved: bool,
}

/// GET /admin/plugins query params.
#[derive(Deserialize)]
pub(super) struct ListPluginsQuery {
    #[serde(rename = "type")]
    pub(super) plugin_type: Option<String>,
}

/// DELETE /admin/plugins/{id} query params.
#[derive(Deserialize, Default)]
pub(super) struct RemovePluginQuery {
    #[serde(default)]
    pub(super) force: bool,
    #[serde(default)]
    pub(super) keep_lexicons: Option<String>,
    #[serde(default)]
    pub(super) remove_lexicons: Option<String>,
}

impl RemovePluginQuery {
    pub(super) fn lexicons(&self) -> LexiconDisposalQuery {
        LexiconDisposalQuery {
            keep_lexicons: self.keep_lexicons.clone(),
            remove_lexicons: self.remove_lexicons.clone(),
        }
    }
}

/// A keep-or-remove choice for lexicons a plugin owns, as query params.
#[derive(Deserialize, Default)]
pub(super) struct LexiconDisposalQuery {
    /// Comma-separated ids of lexicons the plugin owns to keep as the
    /// operator's own.
    #[serde(default)]
    pub(super) keep_lexicons: Option<String>,
    /// Comma-separated ids of lexicons the plugin owns to remove, with the
    /// records indexed under them.
    #[serde(default)]
    pub(super) remove_lexicons: Option<String>,
}

#[derive(Serialize)]
pub(super) struct OfficialPluginSummary {
    pub(super) id: String,
    /// The registry account that published the project. With `id`, the
    /// project's identity, which is what an install names.
    pub(super) publisher_did: Option<String>,
    pub(super) name: String,
    pub(super) description: Option<String>,
    pub(super) icon_url: Option<String>,
    pub(super) plugin_type: String,
    /// The version `latest` points at; `None` when it points nowhere.
    pub(super) latest_version: Option<String>,
    pub(super) channels:
        std::collections::BTreeMap<String, crate::plugin::official_registry::ChannelEntry>,
    /// The project's own lifecycle state.
    pub(super) lifecycle_state: String,
    pub(super) official: bool,
    pub(super) banner_url: Option<String>,
    /// Every release the catalogue knows, newest first. A detail page lists
    /// them; `PluginSummary::pending_releases` carries only the newer ones,
    /// which cannot answer "what versions exist".
    pub(super) releases: Vec<crate::plugin::official_registry::ReleaseEntry>,
    /// The publisher's long-form prose, as published. Empty for a
    /// GitHub-sourced entry, which has no profile record behind it.
    pub(super) sections: crate::plugin::official_registry::PluginSections,
    /// The latest version's licence, as an SPDX expression.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) license: Option<String>,
    /// The name a library plugin is required by, from the latest version.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) namespace: Option<String>,
    pub(super) keywords: Vec<String>,
    pub(super) authors: Vec<crate::plugin::official_registry::CatalogueAuthor>,
}

#[derive(Serialize)]
pub(super) struct OfficialPluginsListResponse {
    pub(super) plugins: Vec<OfficialPluginSummary>,
    #[serde(serialize_with = "crate::db::serialize_timestamp_opt")]
    pub(super) last_refreshed_at: Option<String>,
}

#[derive(Deserialize, Default)]
pub(super) struct ReloadPluginBody {
    #[serde(default)]
    pub(super) url: Option<String>,
    /// Move a registry install to its channel's current version, another
    /// channel's, or a pinned version.
    #[serde(default)]
    pub(super) registry: Option<RegistrySelector>,
    /// The digest of the preview the reload was made from.
    #[serde(default)]
    pub(super) preview_digest: Option<crate::plugin::consent::PreviewDigest>,
    #[serde(flatten)]
    pub(super) accepted: crate::plugin::consent::Accepted,
}

/// Which version of a project: a channel to follow or a version to pin. At
/// most one; neither means the channel already followed, or `latest`.
#[derive(Deserialize, Default, Clone, Debug)]
#[serde(deny_unknown_fields)]
pub(super) struct RegistrySelector {
    #[serde(default)]
    pub(super) channel: Option<String>,
    #[serde(default)]
    pub(super) version: Option<String>,
    /// The version the caller previewed. When the selector resolves to
    /// another, the channel moved since, and the request is refused rather
    /// than installing something nobody reviewed.
    #[serde(default)]
    pub(super) expected_version: Option<String>,
}

/// A registry project, and which of its versions.
#[derive(Deserialize, Clone, Debug)]
#[serde(deny_unknown_fields)]
pub(super) struct RegistryProjectRef {
    pub(super) did: String,
    pub(super) name: String,
    #[serde(default)]
    pub(super) channel: Option<String>,
    #[serde(default)]
    pub(super) version: Option<String>,
    /// See [`RegistrySelector::expected_version`].
    #[serde(default)]
    pub(super) expected_version: Option<String>,
}

impl RegistryProjectRef {
    pub(super) fn selector(&self) -> RegistrySelector {
        RegistrySelector {
            channel: self.channel.clone(),
            version: self.version.clone(),
            expected_version: self.expected_version.clone(),
        }
    }
}

/// A plugin is added from a URL or a registry project, never both.
#[derive(Deserialize)]
pub(super) struct AddPluginBody {
    #[serde(default)]
    pub(super) url: Option<String>,
    #[serde(default)]
    pub(super) registry: Option<RegistryProjectRef>,
    pub(super) sha256: Option<String>,
    /// The digest of the preview the install was made from.
    #[serde(default)]
    pub(super) preview_digest: Option<crate::plugin::consent::PreviewDigest>,
    #[serde(flatten)]
    pub(super) accepted: crate::plugin::consent::Accepted,
    /// Operator lexicons to update to the plugin's copy, each one the
    /// preview marked `updatable`.
    #[serde(default)]
    pub(super) update_lexicons: Vec<String>,
}

#[derive(Deserialize)]
pub(super) struct PreviewPluginBody {
    #[serde(default)]
    pub(super) url: Option<String>,
    #[serde(default)]
    pub(super) registry: Option<RegistryProjectRef>,
}

/// The registry version a preview resolved to.
#[derive(Serialize)]
pub(super) struct PreviewRegistry {
    pub(super) did: String,
    pub(super) name: String,
    pub(super) channel: Option<String>,
    pub(super) version: String,
    pub(super) version_uri: String,
    pub(super) state: String,
}

#[derive(Serialize)]
pub(super) struct SecretDefinition {
    pub(super) key: String,
    pub(super) name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) description: Option<String>,
}

#[derive(Serialize)]
pub(super) struct PluginPreviewResponse {
    pub(super) id: String,
    pub(super) name: String,
    pub(super) version: String,
    pub(super) description: Option<String>,
    pub(super) icon_url: Option<String>,
    pub(super) banner_url: Option<String>,
    pub(super) auth_type: String,
    pub(super) required_secrets: Vec<SecretDefinition>,
    pub(super) manifest_url: String,
    pub(super) wasm_url: String,
    pub(super) plugin_type: String,
    pub(super) namespace: Option<String>,
    /// An interpreter's language, as scripts name it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) language_id: Option<String>,
    /// The file extensions an interpreter runs. Empty for any other plugin.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(super) extensions: Vec<String>,
    #[serde(default)]
    pub(super) dependencies: Vec<crate::plugin::PluginDependency>,
    #[serde(default)]
    pub(super) allowed_hosts: Vec<String>,
    pub(super) capabilities: crate::plugin::capabilities::CapabilityReport,
    /// Every lexicon the plugin ships, and what installing it would do here.
    pub(super) lexicons: Vec<ShippedLexicon>,
    /// Every lexicon the plugin declares, as its authority publishes it now.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub(super) network_lexicons: Vec<crate::plugin::network_lexicons::DeclaredLexicon>,
    pub(super) sha256: String,
    /// Sent back with the install or reload, which is refused if any of this changed.
    pub(super) preview_digest: crate::plugin::consent::PreviewDigest,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) registry: Option<PreviewRegistry>,
}

/// A lexicon a plugin ships.
#[derive(Serialize, Debug, Clone, PartialEq, Eq)]
pub(super) struct ShippedLexicon {
    pub(super) id: String,
    /// The main definition's type, such as `record` or `query`.
    pub(super) lexicon_type: Option<String>,
    pub(super) status: ShippedStatus,
    /// A record lexicon that is indexed: one the install adds, or one the
    /// plugin owns that is indexed now.
    pub(super) indexes: bool,
    /// One the install adds that it also backfills from the network. The
    /// backfill runs once, at install, so it's never set on one the plugin
    /// already owns.
    pub(super) backfills: bool,
    /// Who holds it, when the plugin doesn't: for `shared` and
    /// `held_elsewhere`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) held_by: Option<crate::catalog::LexiconHolder>,
    /// For `shared`: how the plugin's copy relates to the one here.
    #[serde(rename = "match", skip_serializing_if = "Option::is_none")]
    pub(super) compatibility: Option<crate::lexicon::compat::Compatibility>,
    /// For `held_elsewhere`: what the plugin's copy changes from the one
    /// here.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub(super) changes: Vec<crate::lexicon::compat::Change>,
    /// For `shared`: the operator's own copy, which the plugin's extends.
    /// Naming it in an install's `update_lexicons` updates it to the
    /// plugin's copy.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub(super) updatable: bool,
}

#[derive(Serialize, Debug, Clone, Copy, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub(super) enum ShippedStatus {
    /// The install adds it, owned by the plugin.
    Adds,
    /// The plugin already owns it, or its uninstall kept it and installing
    /// it again takes it back.
    Owned,
    /// Another source here holds a compatible copy. It keeps it, and the
    /// plugin uses it.
    Shared,
    /// Another source here holds a copy the plugin's can't be used with,
    /// and keeps it.
    HeldElsewhere,
}

#[derive(Serialize)]
pub(super) struct PluginSecretsResponse {
    pub(super) plugin_id: String,
    pub(super) secrets: std::collections::HashMap<String, String>,
}

#[derive(Deserialize)]
pub(super) struct UpdatePluginSecretsBody {
    pub(super) secrets: std::collections::HashMap<String, String>,
}

#[derive(Serialize)]
pub(super) struct PluginAllowedHostsResponse {
    pub(super) hosts: Vec<String>,
}

#[derive(Deserialize)]
pub(super) struct UpdatePluginAllowedHostsBody {
    pub(super) hosts: Vec<String>,
}

#[derive(Serialize)]
pub(super) struct PluginSettingsResponse {
    /// What the manifest declares.
    pub(super) definitions: Vec<crate::plugin::settings::SettingDefinition>,
    /// What the plugin reads: the operator's value, or the default.
    pub(super) values: serde_json::Map<String, serde_json::Value>,
    /// Only what the operator set; a key absent here reads its default.
    pub(super) stored: serde_json::Map<String, serde_json::Value>,
}

#[derive(Deserialize)]
pub(super) struct UpdatePluginSettingsBody {
    /// Every value the operator sets. A key left out, or set to null, reads
    /// its default.
    pub(super) values: serde_json::Map<String, serde_json::Value>,
}

// ---------------------------------------------------------------------------
// Domain types
// ---------------------------------------------------------------------------

#[derive(Serialize)]
pub(super) struct DomainResponse {
    pub(super) id: String,
    pub(super) url: String,
    pub(super) is_primary: bool,
    #[serde(serialize_with = "crate::db::serialize_timestamp")]
    pub(super) created_at: String,
    #[serde(serialize_with = "crate::db::serialize_timestamp")]
    pub(super) updated_at: String,
}

#[derive(Deserialize)]
pub(super) struct CreateDomainBody {
    pub(super) url: String,
}

// ---------------------------------------------------------------------------
// API client types
// ---------------------------------------------------------------------------

#[derive(Deserialize)]
pub(super) struct CreateApiClientBody {
    pub(super) name: String,
    pub(super) client_id_url: String,
    pub(super) client_uri: String,
    pub(super) redirect_uris: Vec<String>,
    #[serde(default = "default_scopes")]
    pub(super) scopes: String,
    /// Whether the client is rate limited at all. Omitted, it is: by its own
    /// capacity and refill rate when both are set, by the instance default
    /// otherwise.
    #[serde(default = "default_rate_limit_enabled")]
    pub(super) rate_limit_enabled: bool,
    pub(super) rate_limit_capacity: Option<i32>,
    pub(super) rate_limit_refill_rate: Option<f64>,
    /// Omitted, one budget for the whole client.
    #[serde(default)]
    pub(super) rate_limit_scope: BudgetScope,
    #[serde(default = "default_client_type")]
    pub(super) client_type: String,
    pub(super) allowed_origins: Option<Vec<String>>,
    /// Whether users must consent before this app reaches the spaces
    /// HappyView holds for them. Omitted, the app is the operator's own.
    #[serde(default)]
    pub(super) require_space_consent: bool,
}

fn default_scopes() -> String {
    "atproto".to_string()
}

fn default_rate_limit_enabled() -> bool {
    true
}

fn default_client_type() -> String {
    "confidential".to_string()
}

#[derive(Deserialize)]
pub(super) struct UpdateApiClientBody {
    pub(super) name: Option<String>,
    pub(super) client_uri: Option<String>,
    pub(super) redirect_uris: Option<Vec<String>>,
    pub(super) scopes: Option<String>,
    #[serde(default, deserialize_with = "double_option")]
    pub(super) allowed_origins: Option<Option<Vec<String>>>,
    pub(super) rate_limit_enabled: Option<bool>,
    #[serde(default, deserialize_with = "double_option")]
    pub(super) rate_limit_capacity: Option<Option<i32>>,
    #[serde(default, deserialize_with = "double_option")]
    pub(super) rate_limit_refill_rate: Option<Option<f64>>,
    pub(super) rate_limit_scope: Option<BudgetScope>,
    pub(super) is_active: Option<bool>,
    pub(super) require_space_consent: Option<bool>,
}

/// A field that may be cleared: absent is `None` (leave it), `null` is
/// `Some(None)` (clear it), and a value is `Some(Some(_))`. A plain
/// `Option<Option<T>>` reads `null` as `None`, so a clear was ignored.
fn double_option<'de, T, D>(deserializer: D) -> Result<Option<Option<T>>, D::Error>
where
    T: Deserialize<'de>,
    D: serde::Deserializer<'de>,
{
    Option::<T>::deserialize(deserializer).map(Some)
}

#[derive(Serialize)]
pub(super) struct ApiClientSummary {
    pub(super) id: String,
    pub(super) client_key: String,
    pub(super) name: String,
    pub(super) client_id_url: String,
    pub(super) client_uri: String,
    pub(super) redirect_uris: Vec<String>,
    pub(super) scopes: String,
    pub(super) client_type: String,
    pub(super) allowed_origins: Option<Vec<String>>,
    /// False: the client has no rate limit. True: it is limited by
    /// `rate_limit_capacity` and `rate_limit_refill_rate` when both are set,
    /// and by the instance default when they are not.
    pub(super) rate_limit_enabled: bool,
    /// The client's rate limit as one of three states: `"default"` (the
    /// instance default), `"custom"` (its own capacity and refill rate) or
    /// `"off"` (no limit).
    pub(super) rate_limit_mode: &'static str,
    pub(super) rate_limit_capacity: Option<i32>,
    pub(super) rate_limit_refill_rate: Option<f64>,
    /// `"client"`: one budget for every call through the client. `"user"`:
    /// each signed-in user calling through it has a budget of that size.
    pub(super) rate_limit_scope: BudgetScope,
    pub(super) is_active: bool,
    pub(super) created_by: String,
    #[serde(serialize_with = "crate::db::serialize_timestamp")]
    pub(super) created_at: String,
    #[serde(serialize_with = "crate::db::serialize_timestamp")]
    pub(super) updated_at: String,
    pub(super) parent_client_id: Option<String>,
    pub(super) owner_did: Option<String>,
    /// Whether users must consent before this app reaches the spaces
    /// HappyView holds for them (`false`: the operator's own app).
    pub(super) require_space_consent: bool,
}

#[derive(Serialize)]
pub(crate) struct CreateApiClientResponse {
    pub(crate) id: String,
    pub(crate) client_key: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) client_secret: Option<String>,
    pub(crate) name: String,
    pub(crate) client_id_url: String,
    pub(crate) client_type: String,
}
