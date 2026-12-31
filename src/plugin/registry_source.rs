//! The plugin catalogue, read from the HappyProto registry.
//!
//! The registry is an AppView over `software.release.*` records: a project,
//! its versions, its channels and its lifecycle statuses, each version
//! carrying an `at.happyproto.plugin.v1` artifact that names its module and
//! manifest by blob CID. Bytes are fetched by CID from the registry's own
//! copy (`getArtifact?cid=`), never from a URL a publisher gave, so whatever
//! is fetched can be checked against the CID that named it.

use std::collections::{BTreeMap, HashMap};

use serde::Deserialize;

use super::official_registry::{
    CatalogueAuthor, CatalogueEntry, ChannelEntry, PluginSections, ReleaseEntry,
};
use super::publisher::Pick;

/// The artifact type a template version carries.
pub const TEMPLATE_ARTIFACT: &str = "at.happyproto.template.v1";

/// How many versions one `listVersions` page asks for: the registry's own
/// ceiling, so a project's whole history is usually one request.
const VERSIONS_PER_PAGE: u32 = 100;

/// The most pages a cursor loop follows. A registry that keeps handing out
/// fresh cursors would otherwise hold a refresh open forever; a few hundred
/// pages is far past any real catalogue or version history.
const MAX_PAGES: usize = 300;

/// The most a registry JSON answer may be. Far past any real listing page or
/// version; a larger one is refused rather than held in memory.
pub const MAX_RESPONSE_BYTES: usize = 8 * 1024 * 1024;

/// The most a plugin's module may be, as the artifact contract sets.
pub const MAX_PACKAGE_BYTES: usize = 16 * 1024 * 1024;

/// The most a plugin's manifest file may be, as the artifact contract sets.
pub const MAX_MANIFEST_BYTES: usize = 1024 * 1024;

/// Why a body wasn't read.
#[derive(Debug, thiserror::Error)]
pub enum ReadError {
    #[error(transparent)]
    Http(#[from] reqwest::Error),
    #[error("the response is larger than {limit} bytes")]
    TooLarge { limit: usize },
}

/// Read a response body of at most `limit` bytes. A declared length past the
/// limit is refused before reading, and an undeclared one as soon as the
/// bytes read pass it, so nothing past the limit is held.
pub async fn read_capped(
    mut response: reqwest::Response,
    limit: usize,
) -> Result<Vec<u8>, ReadError> {
    if response
        .content_length()
        .is_some_and(|declared| declared > limit as u64)
    {
        return Err(ReadError::TooLarge { limit });
    }
    let mut body = Vec::new();
    while let Some(chunk) = response.chunk().await? {
        if body.len() + chunk.len() > limit {
            return Err(ReadError::TooLarge { limit });
        }
        body.extend_from_slice(&chunk);
    }
    Ok(body)
}

/// The channel a project's current version is published on.
pub const LATEST: &str = "latest";

/// The channels a registry offers, so a name outside them can never resolve.
pub const TRACKS: [&str; 3] = [LATEST, "beta", "alpha"];

/// Where to look for projects.
#[derive(Debug, Clone)]
pub struct RegistrySource {
    /// An instance serving `at.happyproto.registry.*`, without a trailing
    /// slash, e.g. `https://api.happyproto.at`.
    pub base_url: String,
    /// How many projects one `searchProjects` page asks for. The registry
    /// clamps it to 1–100.
    pub limit: u32,
}

impl RegistrySource {
    pub fn production() -> Self {
        Self {
            base_url: "https://api.happyproto.at".into(),
            limit: 100,
        }
    }

    fn base(&self) -> &str {
        self.base_url.trim_end_matches('/')
    }

    /// Where the registry serves the bytes a CID names.
    pub fn artifact_url(&self, cid: &str) -> String {
        format!(
            "{}/xrpc/at.happyproto.registry.getArtifact?cid={}",
            self.base(),
            urlencoding::encode(cid)
        )
    }

    /// Every project the registry lists, following its cursors to the end.
    /// A listing still paging at the cap is an error.
    pub async fn search_projects(
        &self,
        client: &reqwest::Client,
    ) -> Result<Vec<ProjectView>, SourceError> {
        #[derive(Deserialize)]
        struct Page {
            #[serde(default)]
            projects: Vec<ProjectView>,
            #[serde(default)]
            cursor: Option<String>,
        }
        let mut projects = Vec::new();
        let mut cursor: Option<String> = None;
        for _ in 0..MAX_PAGES {
            // Retired projects stay listed so an installed plugin whose
            // project was retired can still say so.
            let mut url = format!(
                "{}/xrpc/at.happyproto.registry.searchProjects?includeRetired=true&limit={}",
                self.base(),
                self.limit
            );
            if let Some(c) = &cursor {
                url.push_str(&format!("&cursor={}", urlencoding::encode(c)));
            }
            let page: Page = get(client, "searchProjects", url).await?;
            projects.extend(page.projects);
            match next_cursor(cursor.as_deref(), page.cursor) {
                Some(next) => cursor = Some(next),
                None => return Ok(projects),
            }
        }
        // A short listing would read as the whole catalogue and drop every
        // project past the cap, so it is not returned at all.
        Err(SourceError::Truncated {
            method: "searchProjects",
            pages: MAX_PAGES,
        })
    }

    /// One project, or `None` when the registry knows neither it nor its
    /// publisher.
    pub async fn get_project(
        &self,
        client: &reqwest::Client,
        did: &str,
        name: &str,
    ) -> Result<Option<ProjectView>, SourceError> {
        get_opt(
            client,
            "getProject",
            format!(
                "{}/xrpc/at.happyproto.registry.getProject?actor={}&name={}",
                self.base(),
                urlencoding::encode(did),
                urlencoding::encode(name),
            ),
            &["ProjectNotFound", "ActorNotFound"],
        )
        .await
        .map(|p: Option<ProjectView>| p.filter(ProjectView::is_plugin))
    }

    /// Every version of a project, newest indexed first, following cursors.
    pub async fn list_versions(
        &self,
        client: &reqwest::Client,
        did: &str,
        name: &str,
    ) -> Result<Vec<VersionView>, SourceError> {
        #[derive(Deserialize)]
        struct Page {
            #[serde(default)]
            versions: Vec<VersionView>,
            #[serde(default)]
            cursor: Option<String>,
        }
        let mut versions = Vec::new();
        let mut cursor: Option<String> = None;
        for _ in 0..MAX_PAGES {
            let mut url = format!(
                "{}/xrpc/at.happyproto.registry.listVersions?did={}&name={}&limit={VERSIONS_PER_PAGE}",
                self.base(),
                urlencoding::encode(did),
                urlencoding::encode(name),
            );
            if let Some(c) = &cursor {
                url.push_str(&format!("&cursor={}", urlencoding::encode(c)));
            }
            let page: Page = get(client, "listVersions", url).await?;
            // Only a plugin's versions, whatever a registry answers for this
            // name.
            versions.extend(page.versions.into_iter().filter(VersionView::is_plugin));
            match next_cursor(cursor.as_deref(), page.cursor) {
                Some(next) => cursor = Some(next),
                None => return Ok(versions),
            }
        }
        tracing::warn!(
            pages = MAX_PAGES,
            plugin = name,
            "registry_source: listVersions still had more pages; the version list is cut short"
        );
        Ok(versions)
    }

    /// One version by its version string, or `None` when there is no such
    /// version.
    pub async fn get_version(
        &self,
        client: &reqwest::Client,
        did: &str,
        name: &str,
        version: &str,
    ) -> Result<Option<VersionView>, SourceError> {
        self.version(client, did, name, version)
            .await
            .map(|v| v.filter(VersionView::is_plugin))
    }

    /// The version a channel points at, or `None` when the channel or the
    /// version it names does not exist.
    pub async fn resolve_channel(
        &self,
        client: &reqwest::Client,
        did: &str,
        name: &str,
        channel: &str,
    ) -> Result<Option<VersionView>, SourceError> {
        self.channel(client, did, name, channel)
            .await
            .map(|v| v.filter(VersionView::is_plugin))
    }

    /// The template version `pick` names, or `None` when there is no such
    /// version, or it isn't a template's.
    pub async fn template_version(
        &self,
        client: &reqwest::Client,
        did: &str,
        name: &str,
        pick: &Pick,
    ) -> Result<Option<VersionView>, SourceError> {
        let view = match pick {
            Pick::Version(version) => self.version(client, did, name, version).await?,
            Pick::Channel(channel) => self.channel(client, did, name, channel).await?,
        };
        Ok(view.filter(VersionView::is_template))
    }

    async fn version(
        &self,
        client: &reqwest::Client,
        did: &str,
        name: &str,
        version: &str,
    ) -> Result<Option<VersionView>, SourceError> {
        get_opt(
            client,
            "getVersion",
            format!(
                "{}/xrpc/at.happyproto.registry.getVersion?did={}&name={}&version={}",
                self.base(),
                urlencoding::encode(did),
                urlencoding::encode(name),
                urlencoding::encode(version),
            ),
            &["VersionNotFound", "ProjectNotFound"],
        )
        .await
    }

    async fn channel(
        &self,
        client: &reqwest::Client,
        did: &str,
        name: &str,
        channel: &str,
    ) -> Result<Option<VersionView>, SourceError> {
        get_opt(
            client,
            "resolveChannel",
            format!(
                "{}/xrpc/at.happyproto.registry.resolveChannel?did={}&name={}&channel={}",
                self.base(),
                urlencoding::encode(did),
                urlencoding::encode(name),
                urlencoding::encode(channel),
            ),
            &["ChannelNotFound", "VersionNotFound", "ProjectNotFound"],
        )
        .await
    }
}

/// The install a version describes: which project and version it is, and
/// where this registry serves its manifest and module by the CIDs the
/// version names. `channel` is the channel it was resolved through, `None`
/// for a version named outright.
pub fn registry_install_for(
    source: &RegistrySource,
    view: &VersionView,
    channel: Option<String>,
) -> super::RegistryInstall {
    let manifest_blob_cid = view.artifact.manifest.cid().to_owned();
    let package_cid = view.artifact.package.cid().to_owned();
    super::RegistryInstall {
        did: view.did.clone(),
        name: view.name.clone(),
        channel,
        version: view.version.clone(),
        version_uri: Some(view.uri.clone()).filter(|u| !u.is_empty()),
        manifest_cid: Some(view.manifest.cid.clone()).filter(|c| !c.is_empty()),
        manifest_url: source.artifact_url(&manifest_blob_cid),
        manifest_blob_cid,
        package_url: source.artifact_url(&package_cid),
        package_cid,
    }
}

/// The cursor to ask for next, or `None` to stop. A registry that answers
/// the cursor it was given would otherwise be asked for the same page
/// forever.
fn next_cursor(asked: Option<&str>, answered: Option<String>) -> Option<String> {
    answered.filter(|c| !c.is_empty() && Some(c.as_str()) != asked)
}

#[derive(Debug, thiserror::Error)]
pub enum SourceError {
    #[error("registry request failed: {0}")]
    Http(#[from] reqwest::Error),
    #[error("registry returned status {status} for {method}")]
    Status { method: &'static str, status: u16 },
    #[error("registry answered {method} with {name}: {message}")]
    Xrpc {
        method: &'static str,
        name: String,
        message: String,
    },
    #[error("registry was still paging {method} after {pages} pages; the listing is incomplete")]
    Truncated { method: &'static str, pages: usize },
    #[error("registry answered {method} with more than {limit} bytes")]
    TooLarge { method: &'static str, limit: usize },
}

// ---------------------------------------------------------------------------
// The wire shapes. Only the fields a consumer reads; every view carries more.
// Fields default where the registry may omit them, so one sparse record does
// not fail a whole listing.
// ---------------------------------------------------------------------------

/// A `software.release.project`, as the registry describes it.
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProjectView {
    pub uri: String,
    pub did: String,
    #[serde(default)]
    pub handle: Option<String>,
    pub name: String,
    /// `plugin` or `server`. The registry serves only plugins and sends none;
    /// a project that says otherwise is never taken for a plugin.
    #[serde(default)]
    pub kind: Option<String>,
    #[serde(default)]
    pub publication: Publication,
    #[serde(default)]
    pub plugin_type: String,
    #[serde(default)]
    pub channels: BTreeMap<String, ChannelView>,
    #[serde(default)]
    pub banner: Option<ImageView>,
    #[serde(default)]
    pub keywords: Vec<String>,
    #[serde(default)]
    pub authors: Vec<AuthorView>,
    #[serde(default)]
    pub lifecycle: ProjectLifecycle,
    #[serde(default)]
    pub indexed_at: Option<String>,
}

/// A project author. The registry may also send an email, which is not read.
#[derive(Debug, Clone, Deserialize)]
pub struct AuthorView {
    pub name: String,
    #[serde(default)]
    pub url: Option<String>,
}

impl ProjectView {
    /// Whether the project is a plugin. One with no kind is, since the
    /// registry lists only plugins.
    pub fn is_plugin(&self) -> bool {
        self.kind.as_deref().is_none_or(|k| k == "plugin")
    }

    /// Everything a catalogue entry takes from the project listing, as one
    /// string. Two reads with the same fingerprint describe the same project
    /// at the same channel heads, so the versions behind them need not be
    /// read again.
    ///
    /// What it cannot see is inside the version records: a version's
    /// `suspect` flag, a lifecycle change on a version no channel points at,
    /// and a version published but not yet pointed to. Those are why
    /// [`RefreshMode::Full`] exists. Nothing here is a security boundary --
    /// an install re-reads the version from the registry and refuses a
    /// suspect one then -- so a stale flag costs display accuracy, not
    /// safety.
    pub fn fingerprint(&self) -> String {
        let mut out = String::new();
        out.push_str(&self.name);
        out.push('\u{1f}');
        out.push_str(&self.plugin_type);
        out.push('\u{1f}');
        out.push_str(&self.lifecycle.state);
        out.push('\u{1f}');
        out.push_str(self.indexed_at.as_deref().unwrap_or(""));
        out.push('\u{1f}');
        out.push_str(self.publication.name.as_deref().unwrap_or(""));
        out.push('\u{1f}');
        out.push_str(self.publication.description.as_deref().unwrap_or(""));
        out.push('\u{1f}');
        out.push_str(self.publication.icon.as_deref().unwrap_or(""));
        out.push('\u{1f}');
        out.push_str(self.banner.as_ref().map(|b| b.cid.as_str()).unwrap_or(""));
        for keyword in &self.keywords {
            out.push('\u{1d}');
            out.push_str(keyword);
        }
        for author in &self.authors {
            out.push('\u{1c}');
            out.push_str(&author.name);
            out.push('\u{1f}');
            out.push_str(author.url.as_deref().unwrap_or(""));
        }
        // BTreeMap, so the order is the same on every read.
        for (channel, c) in &self.channels {
            out.push('\u{1e}');
            out.push_str(channel);
            out.push('\u{1f}');
            out.push_str(&c.version);
            out.push('\u{1f}');
            out.push_str(&c.uri);
            out.push('\u{1f}');
            out.push_str(&c.cid);
            out.push('\u{1f}');
            out.push_str(&c.state);
            out.push('\u{1f}');
            out.push_str(&c.availability);
        }
        out
    }
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Publication {
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub description: Option<String>,
    /// A CID, served by `getArtifact`.
    #[serde(default)]
    pub icon: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ChannelView {
    pub version: String,
    #[serde(default)]
    pub uri: String,
    #[serde(default)]
    pub cid: String,
    #[serde(default = "active")]
    pub state: String,
    #[serde(default)]
    pub availability: String,
}

#[derive(Debug, Clone, Deserialize)]
pub struct ImageView {
    pub cid: String,
}

#[derive(Debug, Clone, Deserialize)]
pub struct ProjectLifecycle {
    #[serde(default = "active")]
    pub state: String,
}

impl Default for ProjectLifecycle {
    fn default() -> Self {
        Self { state: active() }
    }
}

fn active() -> String {
    "active".into()
}

/// One published version of a project.
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct VersionView {
    pub uri: String,
    #[serde(default)]
    pub cid: String,
    pub did: String,
    pub name: String,
    pub version: String,
    /// `plugin` or `server`; see [`ProjectView::kind`].
    #[serde(default)]
    pub kind: Option<String>,
    /// The `software.release.manifest` record, not the plugin's own manifest
    /// file: that one is `artifact.manifest`.
    #[serde(default)]
    pub manifest: StrongRef,
    #[serde(default)]
    pub artifact: PluginArtifact,
    #[serde(default)]
    pub changelog: Option<Changelog>,
    #[serde(default)]
    pub availability: String,
    #[serde(default)]
    pub suspect: bool,
    #[serde(default)]
    pub lifecycle: VersionLifecycle,
    #[serde(default)]
    pub indexed_at: Option<String>,
}

impl VersionView {
    /// Whether the version is a plugin's, by its kind and its artifact type.
    /// Defence in depth: the registry indexes only plugin projects, and
    /// HappyView's own releases are never in it, but every plugin read drops
    /// anything that isn't a plugin, whatever a registry answers.
    pub fn is_plugin(&self) -> bool {
        self.kind.as_deref().is_none_or(|k| k == "plugin")
            && self
                .artifact
                .kind
                .as_deref()
                .is_none_or(|t| t == "at.happyproto.plugin.v1")
    }

    /// Whether this version may be installed: its lifecycle allows it, the
    /// registry holds its bytes, and it isn't suspect. One the registry has
    /// not copied yet, or has lost at the source, has nothing to fetch. A
    /// suspect one had its records changed after publication, which is what
    /// a compromised publisher account looks like, so it is not offered even
    /// though its bytes still match the CIDs it now names.
    /// Whether the version is a template's: its artifact is an
    /// `at.happyproto.template.v1`, and it claims no other kind.
    pub fn is_template(&self) -> bool {
        self.kind.as_deref().is_none_or(|k| k == "template")
            && self.artifact.kind.as_deref() == Some(TEMPLATE_ARTIFACT)
    }

    pub fn installable(&self) -> bool {
        self.lifecycle.installable && self.availability == "available" && !self.suspect
    }
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct StrongRef {
    #[serde(default)]
    pub uri: String,
    #[serde(default)]
    pub cid: String,
}

/// An `at.happyproto.plugin.v1`, as published. A template's
/// `at.happyproto.template.v1` is read through it for its type and package.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PluginArtifact {
    /// The artifact's `$type`. Anything but `at.happyproto.plugin.v1` is not
    /// a plugin.
    #[serde(default, rename = "$type")]
    pub kind: Option<String>,
    #[serde(default)]
    pub package: BlobRef,
    #[serde(default)]
    pub manifest: BlobRef,
    #[serde(default)]
    pub plugin_type: Option<String>,
    /// An SPDX expression.
    #[serde(default)]
    pub license: Option<String>,
    /// The name a library plugin is required by.
    #[serde(default)]
    pub namespace: Option<String>,
    #[serde(default)]
    pub sections: PluginSections,
    /// Each key is `env:<name>` or a project's at-uri; each value a Cargo
    /// version requirement.
    #[serde(default)]
    pub requires: BTreeMap<String, String>,
}

impl PluginArtifact {
    /// The HappyView releases this version runs on, when it says.
    pub fn happyview_requirement(&self) -> Option<&str> {
        self.requires
            .get(super::compat::HAPPYVIEW)
            .map(String::as_str)
    }
}

/// A blob reference; only its CID is read.
#[derive(Debug, Clone, Default, Deserialize)]
pub struct BlobRef {
    #[serde(default, rename = "ref")]
    pub link: CidLink,
}

impl BlobRef {
    pub fn cid(&self) -> &str {
        &self.link.link
    }
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct CidLink {
    #[serde(default, rename = "$link")]
    pub link: String,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Changelog {
    #[serde(default)]
    pub title: Option<String>,
    #[serde(default)]
    pub markdown: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct VersionLifecycle {
    #[serde(default = "active")]
    pub state: String,
    #[serde(default = "yes")]
    pub installable: bool,
    #[serde(default)]
    pub superseded_by: Option<String>,
    #[serde(default)]
    pub reason: Option<String>,
}

impl Default for VersionLifecycle {
    fn default() -> Self {
        Self {
            state: active(),
            installable: true,
            superseded_by: None,
            reason: None,
        }
    }
}

fn yes() -> bool {
    true
}

/// Whether a lifecycle state still allows an install. A channel carries only
/// its state, not the version's own `installable`, so this is the table both
/// are derived from.
fn state_installable(state: &str) -> bool {
    matches!(state, "active" | "deprecated")
}

// ---------------------------------------------------------------------------
// Requests.
// ---------------------------------------------------------------------------

/// The registry's Lua queries answer `{ error, message }` with 200, so a body
/// carrying a string `error` is an error whatever the status.
async fn get_value(
    client: &reqwest::Client,
    method: &'static str,
    url: String,
) -> Result<Result<serde_json::Value, (String, String)>, SourceError> {
    let response = client.get(&url).send().await?;
    let status = response.status();
    let bytes = match read_capped(response, MAX_RESPONSE_BYTES).await {
        Ok(bytes) => bytes,
        Err(ReadError::Http(e)) => return Err(SourceError::Http(e)),
        Err(ReadError::TooLarge { limit }) => return Err(SourceError::TooLarge { method, limit }),
    };
    let body: Option<serde_json::Value> = serde_json::from_slice(&bytes).ok();
    if let Some(name) = body
        .as_ref()
        .and_then(|b| b.get("error"))
        .and_then(|e| e.as_str())
    {
        let message = body
            .as_ref()
            .and_then(|b| b.get("message"))
            .and_then(|m| m.as_str())
            .unwrap_or_default();
        return Ok(Err((name.to_owned(), message.to_owned())));
    }
    match body {
        Some(value) if status.is_success() => Ok(Ok(value)),
        _ => Err(SourceError::Status {
            method,
            status: status.as_u16(),
        }),
    }
}

fn decode<T: for<'de> Deserialize<'de>>(
    method: &'static str,
    value: serde_json::Value,
) -> Result<T, SourceError> {
    serde_json::from_value(value).map_err(|e| SourceError::Xrpc {
        method,
        name: "Unreadable".into(),
        message: e.to_string(),
    })
}

async fn get<T: for<'de> Deserialize<'de>>(
    client: &reqwest::Client,
    method: &'static str,
    url: String,
) -> Result<T, SourceError> {
    match get_value(client, method, url).await? {
        Ok(value) => decode(method, value),
        Err((name, message)) => Err(SourceError::Xrpc {
            method,
            name,
            message,
        }),
    }
}

/// `get`, with the errors named in `not_found` answered as `None`.
async fn get_opt<T: for<'de> Deserialize<'de>>(
    client: &reqwest::Client,
    method: &'static str,
    url: String,
    not_found: &[&str],
) -> Result<Option<T>, SourceError> {
    match get_value(client, method, url).await? {
        Ok(value) => decode(method, value).map(Some),
        Err((name, _)) if not_found.contains(&name.as_str()) => Ok(None),
        Err((name, message)) => Err(SourceError::Xrpc {
            method,
            name,
            message,
        }),
    }
}

// ---------------------------------------------------------------------------
// Catalogue entries.
// ---------------------------------------------------------------------------

/// Read the catalogue: one entry per project, keyed by project name. A
/// project whose versions cannot be read is left out with a line saying so.
pub async fn fetch_catalogue(
    client: &reqwest::Client,
    source: &RegistrySource,
) -> Result<Vec<CatalogueEntry>, SourceError> {
    let listing = fetch_listing(client, source, RefreshMode::Full, &HashMap::new()).await?;
    Ok(one_per_name(listing.entries))
}

/// Whether a refresh may reuse what the cache already holds.
///
/// A refresh reads `searchProjects` either way; the choice is whether it then
/// reads each project's versions. [`Self::Incremental`] reads them only for a
/// project whose [`ProjectView::fingerprint`] has changed, which in a steady
/// state is none of them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RefreshMode {
    /// Reuse a cached entry whose project fingerprint is unchanged.
    Incremental,
    /// Read every listed project's versions, whatever the fingerprint says.
    Full,
}

/// What a listing read: an entry for each project whose versions could be
/// read, and the (publisher DID, name) of each that couldn't.
#[derive(Debug, Default)]
pub struct Listing {
    pub entries: Vec<CatalogueEntry>,
    pub unreadable: Vec<(String, String)>,
    /// How many entries came from the cache without reading any versions.
    pub reused: usize,
}

/// Every project the registry lists, each publisher's own, including those
/// that share a name. A project whose versions cannot be read is named in
/// `unreadable`, with a line saying so, so a caller can keep what it had.
pub async fn fetch_listing(
    client: &reqwest::Client,
    source: &RegistrySource,
    mode: RefreshMode,
    cached: &HashMap<(String, String), CatalogueEntry>,
) -> Result<Listing, SourceError> {
    let projects = source.search_projects(client).await?;
    let mut listing = Listing::default();
    for project in projects {
        if !project.is_plugin() {
            continue;
        }
        let key = (project.did.clone(), project.name.clone());
        // The whole point of the fingerprint: a project that has not moved
        // costs no `listVersions` call at all, which in a steady state is
        // every project.
        if mode == RefreshMode::Incremental
            && let Some(hit) = cached.get(&key)
            && !hit.fingerprint.is_empty()
            && hit.fingerprint == project.fingerprint()
        {
            listing.reused += 1;
            listing.entries.push(hit.clone());
            continue;
        }
        match entry_for(client, source, project).await {
            Some(entry) => listing.entries.push(entry),
            None => listing.unreadable.push(key),
        }
    }
    Ok(listing)
}

/// Keyed by name, as the catalogue is. Anyone can publish any name, so the
/// official publisher's project wins a collision; otherwise the first listed
/// stays.
pub fn one_per_name(listed: Vec<CatalogueEntry>) -> Vec<CatalogueEntry> {
    let mut entries: Vec<CatalogueEntry> = Vec::new();
    for entry in listed {
        match entries.iter_mut().find(|e| e.id == entry.id) {
            Some(existing) if entry.official && !existing.official => *existing = entry,
            Some(_) => tracing::warn!(
                plugin = %entry.id,
                publisher = ?entry.publisher_did,
                "registry_source: another publisher already holds this name; not listed"
            ),
            None => entries.push(entry),
        }
    }
    entries
}

/// One project, read fresh, for an on-demand check. `None` when the registry
/// does not have it.
pub async fn fetch_project(
    client: &reqwest::Client,
    source: &RegistrySource,
    did: &str,
    name: &str,
) -> Result<Option<CatalogueEntry>, SourceError> {
    let Some(project) = source.get_project(client, did, name).await? else {
        return Ok(None);
    };
    let versions = source
        .list_versions(client, &project.did, &project.name)
        .await?;
    let latest = latest_version_view(client, source, &project, &versions).await;
    Ok(Some(build_entry(source, project, versions, latest)))
}

async fn entry_for(
    client: &reqwest::Client,
    source: &RegistrySource,
    project: ProjectView,
) -> Option<CatalogueEntry> {
    let versions = match source
        .list_versions(client, &project.did, &project.name)
        .await
    {
        Ok(versions) => versions,
        Err(e) => {
            tracing::warn!(
                plugin = %project.name,
                publisher = %project.did,
                error = %e,
                "registry_source: versions unreadable"
            );
            return None;
        }
    };
    let latest = latest_version_view(client, source, &project, &versions).await;
    Some(build_entry(source, project, versions, latest))
}

/// The version the `latest` channel points at. Usually already in the
/// listing; one indexed too long ago to be on its pages is asked for by
/// channel instead.
async fn latest_version_view(
    client: &reqwest::Client,
    source: &RegistrySource,
    project: &ProjectView,
    versions: &[VersionView],
) -> Option<VersionView> {
    let channel = project.channels.get(LATEST)?;
    if let Some(found) = versions
        .iter()
        .find(|v| v.uri == channel.uri || v.version == channel.version)
    {
        return Some(found.clone());
    }
    match source
        .resolve_channel(client, &project.did, &project.name, LATEST)
        .await
    {
        Ok(found) => found,
        Err(e) => {
            tracing::warn!(
                plugin = %project.name,
                publisher = %project.did,
                error = %e,
                "registry_source: latest channel unreadable"
            );
            None
        }
    }
}

fn build_entry(
    source: &RegistrySource,
    project: ProjectView,
    versions: Vec<VersionView>,
    latest: Option<VersionView>,
) -> CatalogueEntry {
    let fingerprint = project.fingerprint();
    // A channel carries its version's state and availability, not whether
    // the registry flagged it suspect; the version itself says that.
    let suspect = |c: &ChannelView| {
        versions
            .iter()
            .chain(latest.iter())
            .find(|v| (!c.uri.is_empty() && v.uri == c.uri) || v.version == c.version)
            .is_some_and(|v| v.suspect)
    };
    let channels = project
        .channels
        .iter()
        .map(|(name, c)| {
            (
                name.clone(),
                ChannelEntry {
                    version: c.version.clone(),
                    state: c.state.clone(),
                    installable: state_installable(&c.state)
                        && c.availability == "available"
                        && !suspect(c),
                    availability: c.availability.clone(),
                },
            )
        })
        .collect();

    let sections = latest
        .as_ref()
        .map(|v| PluginSections {
            changelog: v.changelog.as_ref().and_then(|c| c.markdown.clone()),
            ..v.artifact.sections.clone()
        })
        .unwrap_or_default();

    let releases = versions
        .iter()
        .map(|v| ReleaseEntry {
            version: v.version.clone(),
            name: format!("{}-v{}", project.name, v.version),
            published_at: v.indexed_at.clone(),
            body: v.changelog.as_ref().and_then(|c| c.markdown.clone()),
            state: v.lifecycle.state.clone(),
            reason: v.lifecycle.reason.clone(),
            suspect: v.suspect,
            installable: v.installable(),
            happyview_requirement: v.artifact.happyview_requirement().map(str::to_owned),
            incompatible: super::compat::check_here(v.artifact.happyview_requirement())
                .err()
                .map(|e| e.to_string()),
            availability: v.availability.clone(),
            version_uri: v.uri.clone(),
            manifest_cid: v.manifest.cid.clone(),
            package_cid: v.artifact.package.cid().to_owned(),
            manifest_blob_cid: v.artifact.manifest.cid().to_owned(),
        })
        .collect();

    let cid_url = |cid: &str| (!cid.is_empty()).then(|| source.artifact_url(cid));

    CatalogueEntry {
        official: project.did == super::official_registry::OFFICIAL_PUBLISHER_DID,
        publisher_did: Some(project.did.clone()),
        name: project
            .publication
            .name
            .clone()
            .unwrap_or_else(|| project.name.clone()),
        description: project.publication.description.clone(),
        icon_url: project.publication.icon.as_deref().and_then(cid_url),
        banner_url: project.banner.as_ref().and_then(|b| cid_url(&b.cid)),
        plugin_type: project.plugin_type.clone(),
        latest_version: project.channels.get(LATEST).map(|c| c.version.clone()),
        channels,
        releases,
        sections,
        license: latest.as_ref().and_then(|v| v.artifact.license.clone()),
        namespace: latest.as_ref().and_then(|v| v.artifact.namespace.clone()),
        keywords: project.keywords.clone(),
        authors: project
            .authors
            .iter()
            .map(|a| CatalogueAuthor {
                name: a.name.clone(),
                url: a.url.clone(),
            })
            .collect(),
        lifecycle_state: project.lifecycle.state.clone(),
        fingerprint,
        id: project.name,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    use wiremock::matchers::{method, path, query_param, query_param_is_missing};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    const HP: &str = super::super::official_registry::OFFICIAL_PUBLISHER_DID;
    const STRANGER: &str = "did:plc:someoneelse";

    fn source(server: &MockServer) -> RegistrySource {
        RegistrySource {
            base_url: server.uri(),
            limit: 100,
        }
    }

    fn version_uri(did: &str, name: &str, version: &str) -> String {
        format!("at://{did}/software.release.version/{name}.{version}")
    }

    fn channel(
        did: &str,
        name: &str,
        version: &str,
        state: &str,
        availability: &str,
    ) -> serde_json::Value {
        serde_json::json!({
            "version": version,
            "uri": version_uri(did, name, version),
            "cid": format!("bafyversion{version}"),
            "state": state,
            "availability": availability,
        })
    }

    fn project(did: &str, name: &str, channels: serde_json::Value) -> serde_json::Value {
        serde_json::json!({
            "uri": format!("at://{did}/software.release.project/{name}"),
            "cid": "bafyproject",
            "did": did,
            "name": name,
            "sidecar": { "uri": format!("at://{did}/at.happyproto.registry.project/{name}") },
            "publication": {
                "uri": format!("at://{did}/site.standard.publication/{name}"),
                "cid": "bafypublication",
                "name": format!("{name} plugin"),
                "description": format!("The {name} plugin"),
                "url": "https://example.com",
                "icon": format!("bafkreiicon{name}"),
            },
            "pluginType": "interpreter",
            "keywords": [],
            "authors": [],
            "security": [],
            "channels": channels,
            "banner": { "cid": format!("bafkreibanner{name}"), "width": 1200, "height": 400 },
            "lifecycle": { "state": "active" },
            "indexedAt": "2026-10-01T00:00:00Z",
        })
    }

    fn version(
        did: &str,
        name: &str,
        version: &str,
        state: &str,
        installable: bool,
        availability: &str,
    ) -> serde_json::Value {
        serde_json::json!({
            "uri": version_uri(did, name, version),
            "cid": format!("bafyversion{version}"),
            "did": did,
            "name": name,
            "version": version,
            "manifest": {
                "uri": format!("at://{did}/software.release.manifest/{name}:{version}"),
                "cid": format!("bafymanifestrecord{version}"),
            },
            "artifact": {
                "$type": "at.happyproto.plugin.v1",
                "package": { "$type": "blob", "ref": { "$link": format!("bafkreipackage{version}") }, "mimeType": "application/wasm", "size": 1 },
                "manifest": { "$type": "blob", "ref": { "$link": format!("bafkreimanifest{version}") }, "mimeType": "application/json", "size": 1 },
                "pluginType": "interpreter",
                "apiVersion": "2",
                "capabilities": [],
                "license": "MIT",
                "sections": { "description": format!("# {name} {version}"), "security": "Report privately." },
            },
            "changelog": {
                "uri": format!("at://{did}/site.standard.document/{name}-{version}"),
                "title": version,
                "markdown": format!("- {version} notes"),
                "fetchedAt": "2026-10-02T00:00:00Z",
            },
            "availability": availability,
            "suspect": false,
            "lifecycle": { "state": state, "installable": installable, "events": [] },
            "indexedAt": "2026-10-01T00:00:00Z",
        })
    }

    async fn mount_projects(server: &MockServer, projects: serde_json::Value) {
        Mock::given(method("GET"))
            .and(path("/xrpc/at.happyproto.registry.searchProjects"))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_json(serde_json::json!({ "projects": projects })),
            )
            .mount(server)
            .await;
    }

    async fn mount_versions(
        server: &MockServer,
        did: &str,
        name: &str,
        versions: serde_json::Value,
    ) {
        Mock::given(method("GET"))
            .and(path("/xrpc/at.happyproto.registry.listVersions"))
            .and(query_param("did", did))
            .and(query_param("name", name))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_json(serde_json::json!({ "versions": versions })),
            )
            .mount(server)
            .await;
    }

    /// Something that isn't a plugin, as a misbehaving registry might answer
    /// for a name: a version marked `server`, with an artifact of another
    /// type.
    fn not_a_plugin(v: &str) -> serde_json::Value {
        serde_json::json!({
            "uri": version_uri(HP, "happyview", v),
            "cid": "bafynotaplugin",
            "did": HP,
            "name": "happyview",
            "kind": "server",
            "version": v,
            "artifact": { "$type": "software.release.defs#gitRevision" },
            "availability": "available",
            "suspect": false,
            "lifecycle": { "state": "active", "installable": true, "events": [] },
        })
    }

    /// Install by name, the installed-plugin refresh and the catalogue all
    /// read through these, so none of them can ever take something that
    /// isn't a plugin for one, whatever the registry answers.
    #[tokio::test]
    async fn no_plugin_read_ever_returns_what_is_not_a_plugin() {
        let server = MockServer::start().await;
        for method_name in ["resolveChannel", "getVersion"] {
            Mock::given(method("GET"))
                .and(path(format!("/xrpc/at.happyproto.registry.{method_name}")))
                .respond_with(ResponseTemplate::new(200).set_body_json(not_a_plugin("2.17.4")))
                .mount(&server)
                .await;
        }
        // No kind, but an artifact of another type: still not a plugin.
        let mut unmarked = not_a_plugin("2.17.3");
        unmarked.as_object_mut().unwrap().remove("kind");
        // A kind of server with a plugin artifact: not a plugin either.
        let mut mislabelled = version(HP, "happyview", "2.17.2", "active", true, "available");
        mislabelled["kind"] = "server".into();
        Mock::given(method("GET"))
            .and(path("/xrpc/at.happyproto.registry.listVersions"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "versions": [not_a_plugin("2.17.4"), unmarked, mislabelled],
            })))
            .mount(&server)
            .await;
        let mut server_project = project(HP, "happyview", serde_json::json!({}));
        server_project["kind"] = "server".into();
        Mock::given(method("GET"))
            .and(path("/xrpc/at.happyproto.registry.getProject"))
            .respond_with(ResponseTemplate::new(200).set_body_json(server_project))
            .mount(&server)
            .await;

        let src = source(&server);
        let client = reqwest::Client::new();
        assert!(
            src.resolve_channel(&client, HP, "happyview", "latest")
                .await
                .unwrap()
                .is_none()
        );
        assert!(
            src.get_version(&client, HP, "happyview", "2.17.4")
                .await
                .unwrap()
                .is_none()
        );
        assert!(
            src.list_versions(&client, HP, "happyview")
                .await
                .unwrap()
                .is_empty()
        );
        assert!(
            src.get_project(&client, HP, "happyview")
                .await
                .unwrap()
                .is_none()
        );
    }

    /// A plugin's own reads are untouched: no kind and a plugin artifact is
    /// a plugin.
    #[tokio::test]
    async fn a_plugin_without_a_kind_is_still_a_plugin() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/xrpc/at.happyproto.registry.getVersion"))
            .respond_with(ResponseTemplate::new(200).set_body_json(version(
                HP,
                "lua",
                "1.2.0",
                "active",
                true,
                "available",
            )))
            .mount(&server)
            .await;
        let got = source(&server)
            .get_version(&reqwest::Client::new(), HP, "lua", "1.2.0")
            .await
            .unwrap();
        assert_eq!(got.expect("a plugin").version, "1.2.0");
    }

    #[tokio::test]
    async fn the_catalogue_skips_a_project_that_is_not_a_plugin() {
        let server = MockServer::start().await;
        let mut happyview = project(HP, "happyview", serde_json::json!({}));
        happyview["kind"] = "server".into();
        let lua = project(
            HP,
            "lua",
            serde_json::json!({ "latest": channel(HP, "lua", "1.2.0", "active", "available") }),
        );
        mount_projects(&server, serde_json::json!([happyview, lua])).await;
        mount_versions(
            &server,
            HP,
            "lua",
            serde_json::json!([version(HP, "lua", "1.2.0", "active", true, "available")]),
        )
        .await;
        // Plugin-shaped versions for the server project too, so it is
        // readable: only its kind keeps it out of the catalogue.
        mount_versions(
            &server,
            HP,
            "happyview",
            serde_json::json!([version(
                HP,
                "happyview",
                "2.17.4",
                "active",
                true,
                "available"
            )]),
        )
        .await;
        let listing = fetch_listing(
            &reqwest::Client::new(),
            &source(&server),
            RefreshMode::Full,
            &HashMap::new(),
        )
        .await
        .unwrap();
        assert!(listing.unreadable.is_empty(), "{:?}", listing.unreadable);
        assert_eq!(
            listing
                .entries
                .iter()
                .map(|e| e.id.as_str())
                .collect::<Vec<_>>(),
            ["lua"]
        );
    }

    #[tokio::test]
    async fn the_catalogue_is_built_from_projects_and_their_versions() {
        let server = MockServer::start().await;
        mount_projects(
            &server,
            serde_json::json!([
                project(HP, "lua", serde_json::json!({ "latest": channel(HP, "lua", "1.2.0", "active", "available") })),
                project(STRANGER, "extra", serde_json::json!({ "latest": channel(STRANGER, "extra", "9.0.0", "active", "available") })),
            ]),
        )
        .await;
        mount_versions(
            &server,
            HP,
            "lua",
            serde_json::json!([
                version(HP, "lua", "1.2.0", "active", true, "available"),
                version(HP, "lua", "1.1.0", "active", true, "available"),
            ]),
        )
        .await;
        mount_versions(
            &server,
            STRANGER,
            "extra",
            serde_json::json!([version(
                STRANGER,
                "extra",
                "9.0.0",
                "active",
                true,
                "available"
            )]),
        )
        .await;

        let src = source(&server);
        let mut entries = fetch_catalogue(&reqwest::Client::new(), &src)
            .await
            .unwrap();
        entries.sort_by(|a, b| a.id.cmp(&b.id));
        assert_eq!(
            entries
                .iter()
                .map(|e| (e.id.as_str(), e.official, e.publisher_did.as_deref()))
                .collect::<Vec<_>>(),
            [("extra", false, Some(STRANGER)), ("lua", true, Some(HP))]
        );

        let lua = &entries[1];
        assert_eq!(lua.name, "lua plugin");
        assert_eq!(lua.description.as_deref(), Some("The lua plugin"));
        assert_eq!(lua.icon_url, Some(src.artifact_url("bafkreiiconlua")));
        assert_eq!(lua.banner_url, Some(src.artifact_url("bafkreibannerlua")));
        assert_eq!(lua.plugin_type, "interpreter");
        assert_eq!(lua.latest_version.as_deref(), Some("1.2.0"));
        assert_eq!(lua.lifecycle_state, "active");
        assert_eq!(
            lua.releases
                .iter()
                .map(|r| r.version.as_str())
                .collect::<Vec<_>>(),
            ["1.2.0", "1.1.0"],
            "newest first, as listed"
        );
        assert_eq!(
            lua.sections.description.as_deref(),
            Some("# lua 1.2.0"),
            "sections come from the latest channel's artifact"
        );
        assert_eq!(lua.sections.security.as_deref(), Some("Report privately."));
        assert_eq!(lua.sections.changelog.as_deref(), Some("- 1.2.0 notes"));
        assert_eq!(lua.license.as_deref(), Some("MIT"));
    }

    #[tokio::test]
    async fn the_catalogue_carries_the_registry_page_facts() {
        let server = MockServer::start().await;
        let mut lua = project(
            HP,
            "lua",
            serde_json::json!({ "latest": channel(HP, "lua", "1.2.0", "active", "available") }),
        );
        lua["keywords"] = serde_json::json!(["lua", "interpreter"]);
        lua["authors"] = serde_json::json!([
            { "name": "Ada", "url": "https://example.com/ada", "email": "ada@example.com" },
            { "name": "Grace" },
        ]);
        mount_projects(&server, serde_json::json!([lua])).await;
        let mut latest = version(HP, "lua", "1.2.0", "active", true, "available");
        latest["artifact"]["namespace"] = "lua-tools".into();
        latest["artifact"]["license"] = "MIT OR Apache-2.0".into();
        mount_versions(&server, HP, "lua", serde_json::json!([latest])).await;

        let entries = fetch_catalogue(&reqwest::Client::new(), &source(&server))
            .await
            .unwrap();
        let lua = &entries[0];
        assert_eq!(lua.keywords, ["lua", "interpreter"]);
        assert_eq!(
            lua.authors,
            [
                CatalogueAuthor {
                    name: "Ada".into(),
                    url: Some("https://example.com/ada".into())
                },
                CatalogueAuthor {
                    name: "Grace".into(),
                    url: None
                },
            ]
        );
        assert_eq!(lua.license.as_deref(), Some("MIT OR Apache-2.0"));
        assert_eq!(lua.namespace.as_deref(), Some("lua-tools"));
        assert!(
            !serde_json::to_string(lua)
                .unwrap()
                .contains("ada@example.com"),
            "an author's email is never passed on"
        );
    }

    #[test]
    fn keywords_and_authors_move_the_fingerprint() {
        let base: ProjectView =
            serde_json::from_value(project(HP, "lua", serde_json::json!({}))).unwrap();
        let mut tagged = base.clone();
        tagged.keywords.push("lua".into());
        let mut credited = base.clone();
        credited.authors.push(AuthorView {
            name: "Ada".into(),
            url: None,
        });
        assert_ne!(base.fingerprint(), tagged.fingerprint());
        assert_ne!(base.fingerprint(), credited.fingerprint());
    }

    #[tokio::test]
    async fn channels_carry_their_version_state_and_whether_they_install() {
        let server = MockServer::start().await;
        mount_projects(
            &server,
            serde_json::json!([project(
                HP,
                "lua",
                serde_json::json!({
                    "latest": channel(HP, "lua", "1.2.0", "deprecated", "available"),
                    "beta": channel(HP, "lua", "1.3.0-beta.1", "active", "pending"),
                    "old": channel(HP, "lua", "0.9.0", "retired", "available"),
                })
            )]),
        )
        .await;
        mount_versions(
            &server,
            HP,
            "lua",
            serde_json::json!([version(HP, "lua", "1.2.0", "deprecated", true, "available")]),
        )
        .await;

        let entries = fetch_catalogue(&reqwest::Client::new(), &source(&server))
            .await
            .unwrap();
        let channels = &entries[0].channels;
        assert_eq!(
            channels.keys().map(String::as_str).collect::<Vec<_>>(),
            ["beta", "latest", "old"]
        );
        let latest = &channels["latest"];
        assert_eq!(latest.version, "1.2.0");
        assert_eq!(latest.state, "deprecated");
        assert_eq!(latest.availability, "available");
        assert!(latest.installable, "a deprecated version still installs");
        assert!(
            !channels["beta"].installable,
            "a version the registry has not copied yet has nothing to fetch"
        );
        assert!(
            !channels["old"].installable,
            "a retired version does not install"
        );
    }

    #[tokio::test]
    async fn an_official_project_wins_a_name_collision_and_otherwise_the_first_stays() {
        let server = MockServer::start().await;
        let third = "did:plc:third";
        // The stranger is listed first, so a first-wins rule alone would keep it.
        mount_projects(
            &server,
            serde_json::json!([
                project(STRANGER, "lua", serde_json::json!({})),
                project(HP, "lua", serde_json::json!({})),
                project(STRANGER, "extra", serde_json::json!({})),
                project(third, "extra", serde_json::json!({})),
            ]),
        )
        .await;
        for (did, name) in [
            (STRANGER, "lua"),
            (HP, "lua"),
            (STRANGER, "extra"),
            (third, "extra"),
        ] {
            mount_versions(&server, did, name, serde_json::json!([])).await;
        }

        let mut entries = fetch_catalogue(&reqwest::Client::new(), &source(&server))
            .await
            .unwrap();
        entries.sort_by(|a, b| a.id.cmp(&b.id));
        assert_eq!(
            entries
                .iter()
                .map(|e| (e.id.as_str(), e.publisher_did.as_deref()))
                .collect::<Vec<_>>(),
            [("extra", Some(STRANGER)), ("lua", Some(HP))]
        );
        assert!(entries[1].official);
    }

    #[tokio::test]
    async fn search_follows_cursors_to_the_last_page() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/xrpc/at.happyproto.registry.searchProjects"))
            .and(query_param_is_missing("cursor"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "projects": [project(HP, "lua", serde_json::json!({}))],
                "cursor": "page2",
            })))
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/xrpc/at.happyproto.registry.searchProjects"))
            .and(query_param("cursor", "page2"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "projects": [project(HP, "extra", serde_json::json!({}))],
            })))
            .mount(&server)
            .await;

        let projects = source(&server)
            .search_projects(&reqwest::Client::new())
            .await
            .unwrap();
        assert_eq!(
            projects.iter().map(|p| p.name.as_str()).collect::<Vec<_>>(),
            ["lua", "extra"]
        );
    }

    /// Retired projects are asked for and kept, with their state on the
    /// entry, so an installed plugin whose project was retired can say so.
    #[tokio::test]
    async fn the_catalogue_asks_for_retired_projects_and_keeps_them() {
        let server = MockServer::start().await;
        let mut retired = project(HP, "old", serde_json::json!({}));
        retired["lifecycle"] = serde_json::json!({ "state": "retired" });
        Mock::given(method("GET"))
            .and(path("/xrpc/at.happyproto.registry.searchProjects"))
            .and(query_param("includeRetired", "true"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "projects": [retired]
            })))
            .expect(1)
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/xrpc/at.happyproto.registry.listVersions"))
            .respond_with(
                ResponseTemplate::new(200).set_body_json(serde_json::json!({ "versions": [] })),
            )
            .mount(&server)
            .await;

        let entries = fetch_catalogue(&reqwest::Client::new(), &source(&server))
            .await
            .unwrap();
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].lifecycle_state, "retired");
        server.verify().await;
    }

    /// A registry that keeps answering fresh cursors cannot hold a refresh
    /// open: paging stops at the cap, and the listing is an error rather
    /// than a short catalogue passed off as the whole one.
    #[tokio::test]
    async fn a_registry_that_never_stops_paging_is_cut_off() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        let server = MockServer::start().await;
        let calls = std::sync::Arc::new(AtomicUsize::new(0));
        let counter = calls.clone();
        Mock::given(method("GET"))
            .and(path("/xrpc/at.happyproto.registry.searchProjects"))
            .respond_with(move |_: &wiremock::Request| {
                let n = counter.fetch_add(1, Ordering::SeqCst);
                ResponseTemplate::new(200).set_body_json(serde_json::json!({
                    "projects": [],
                    "cursor": format!("page{n}"),
                }))
            })
            .mount(&server)
            .await;

        let err = source(&server)
            .search_projects(&reqwest::Client::new())
            .await
            .unwrap_err();
        assert!(
            matches!(
                err,
                SourceError::Truncated {
                    method: "searchProjects",
                    pages: MAX_PAGES
                }
            ),
            "{err:?}"
        );
        assert_eq!(calls.load(Ordering::SeqCst), MAX_PAGES);
    }

    #[tokio::test]
    async fn a_200_carrying_an_error_is_an_error() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/xrpc/at.happyproto.registry.searchProjects"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "error": "NotConfigured", "message": "no identity"
            })))
            .mount(&server)
            .await;
        let err = fetch_catalogue(&reqwest::Client::new(), &source(&server))
            .await
            .unwrap_err();
        assert!(err.to_string().contains("NotConfigured"), "{err}");
    }

    #[tokio::test]
    async fn a_missing_project_version_or_channel_is_none() {
        let server = MockServer::start().await;
        for (xrpc, error) in [
            ("getProject", "ProjectNotFound"),
            ("getVersion", "VersionNotFound"),
            ("resolveChannel", "ChannelNotFound"),
        ] {
            Mock::given(method("GET"))
                .and(path(format!("/xrpc/at.happyproto.registry.{xrpc}")))
                .respond_with(ResponseTemplate::new(400).set_body_json(serde_json::json!({
                    "error": error, "message": "not here"
                })))
                .mount(&server)
                .await;
        }
        let client = reqwest::Client::new();
        let src = source(&server);
        assert!(
            src.get_project(&client, HP, "gone")
                .await
                .unwrap()
                .is_none()
        );
        assert!(
            fetch_project(&client, &src, HP, "gone")
                .await
                .unwrap()
                .is_none()
        );
        assert!(
            src.get_version(&client, HP, "lua", "9.9.9")
                .await
                .unwrap()
                .is_none()
        );
        assert!(
            src.resolve_channel(&client, HP, "lua", "nightly")
                .await
                .unwrap()
                .is_none()
        );
    }

    #[tokio::test]
    async fn fetch_project_reads_one_project_and_its_latest_version() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/xrpc/at.happyproto.registry.getProject"))
            .and(query_param("actor", HP))
            .and(query_param("name", "lua"))
            .respond_with(ResponseTemplate::new(200).set_body_json(project(
                HP,
                "lua",
                serde_json::json!({ "latest": channel(HP, "lua", "1.0.0", "active", "available") }),
            )))
            .mount(&server)
            .await;
        // The listing's first page does not reach the latest version, so it
        // is asked for by channel.
        mount_versions(
            &server,
            HP,
            "lua",
            serde_json::json!([version(
                HP,
                "lua",
                "2.0.0-beta.1",
                "active",
                true,
                "available"
            )]),
        )
        .await;
        Mock::given(method("GET"))
            .and(path("/xrpc/at.happyproto.registry.resolveChannel"))
            .and(query_param("channel", "latest"))
            .respond_with(ResponseTemplate::new(200).set_body_json(version(
                HP,
                "lua",
                "1.0.0",
                "active",
                true,
                "available",
            )))
            .expect(1)
            .mount(&server)
            .await;

        let lua = fetch_project(&reqwest::Client::new(), &source(&server), HP, "lua")
            .await
            .unwrap()
            .unwrap();
        assert!(lua.official);
        assert_eq!(lua.latest_version.as_deref(), Some("1.0.0"));
        assert_eq!(lua.sections.description.as_deref(), Some("# lua 1.0.0"));
        server.verify().await;
    }

    #[tokio::test]
    async fn release_entries_carry_lifecycle_availability_and_cids() {
        let server = MockServer::start().await;
        mount_projects(
            &server,
            serde_json::json!([project(
                HP,
                "lua",
                serde_json::json!({ "latest": channel(HP, "lua", "1.2.0", "active", "available") })
            )]),
        )
        .await;
        mount_versions(
            &server,
            HP,
            "lua",
            serde_json::json!([
                version(HP, "lua", "1.3.0", "active", true, "pending"),
                version(HP, "lua", "1.2.0", "active", true, "available"),
                version(HP, "lua", "1.1.0", "deprecated", true, "available"),
                version(HP, "lua", "1.0.0", "retired", false, "available"),
                version(HP, "lua", "0.9.0", "active", true, "deletedAtSource"),
            ]),
        )
        .await;

        let entries = fetch_catalogue(&reqwest::Client::new(), &source(&server))
            .await
            .unwrap();
        let releases = &entries[0].releases;
        assert_eq!(
            releases
                .iter()
                .map(|r| (
                    r.version.as_str(),
                    r.state.as_str(),
                    r.availability.as_str(),
                    r.installable
                ))
                .collect::<Vec<_>>(),
            [
                ("1.3.0", "active", "pending", false),
                ("1.2.0", "active", "available", true),
                ("1.1.0", "deprecated", "available", true),
                ("1.0.0", "retired", "available", false),
                ("0.9.0", "active", "deletedAtSource", false),
            ],
            "every version is listed; only one the registry holds and the lifecycle allows installs"
        );
        let r = &releases[1];
        assert_eq!(r.version_uri, version_uri(HP, "lua", "1.2.0"));
        assert_eq!(r.manifest_cid, "bafymanifestrecord1.2.0");
        assert_eq!(r.package_cid, "bafkreipackage1.2.0");
        assert_eq!(r.manifest_blob_cid, "bafkreimanifest1.2.0");
        assert_eq!(r.published_at.as_deref(), Some("2026-10-01T00:00:00Z"));
        assert_eq!(r.body.as_deref(), Some("- 1.2.0 notes"));
    }

    #[test]
    fn an_artifact_carries_its_happyview_requirement() {
        let artifact: PluginArtifact = serde_json::from_value(serde_json::json!({
            "$type": "at.happyproto.plugin.v1",
            "requires": { "env:happyview": ">=3.0.0-beta.51" },
        }))
        .unwrap();
        assert_eq!(artifact.happyview_requirement(), Some(">=3.0.0-beta.51"));

        let bare: PluginArtifact =
            serde_json::from_value(serde_json::json!({ "$type": "at.happyproto.plugin.v1" }))
                .unwrap();
        assert_eq!(bare.happyview_requirement(), None);
    }

    #[test]
    fn an_artifact_url_names_the_cid_on_the_registry() {
        let src = RegistrySource {
            base_url: "https://reg.example/".into(),
            limit: 100,
        };
        assert_eq!(
            src.artifact_url("bafkreiabc"),
            "https://reg.example/xrpc/at.happyproto.registry.getArtifact?cid=bafkreiabc"
        );
    }

    /// A suspect version is never installable, whatever its lifecycle says:
    /// its records changed after it was published.
    #[test]
    fn a_suspect_version_is_not_installable() {
        let mut value = version(HP, "lua", "1.2.0", "active", true, "available");
        let view: VersionView = serde_json::from_value(value.clone()).unwrap();
        assert!(view.installable());
        value["suspect"] = serde_json::json!(true);
        let view: VersionView = serde_json::from_value(value).unwrap();
        assert!(!view.installable());
    }

    /// A channel pointing at a suspect version may not be installed, even
    /// though the channel itself carries no suspect flag.
    #[tokio::test]
    async fn a_channel_on_a_suspect_version_is_not_installable() {
        let server = MockServer::start().await;
        mount_projects(
            &server,
            serde_json::json!([project(
                HP,
                "lua",
                serde_json::json!({
                    "latest": channel(HP, "lua", "1.2.0", "active", "available"),
                    "beta": channel(HP, "lua", "1.3.0-beta.1", "active", "available"),
                })
            )]),
        )
        .await;
        let mut suspect = version(HP, "lua", "1.2.0", "active", true, "available");
        suspect["suspect"] = serde_json::json!(true);
        mount_versions(
            &server,
            HP,
            "lua",
            serde_json::json!([
                version(HP, "lua", "1.3.0-beta.1", "active", true, "available"),
                suspect,
            ]),
        )
        .await;
        let entries = fetch_catalogue(&reqwest::Client::new(), &source(&server))
            .await
            .unwrap();
        assert!(!entries[0].channels["latest"].installable);
        assert!(entries[0].channels["beta"].installable);
    }

    /// A JSON answer past the cap is refused, not read into memory.
    #[tokio::test]
    async fn an_oversized_registry_answer_is_refused() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/xrpc/at.happyproto.registry.searchProjects"))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_raw(vec![b' '; MAX_RESPONSE_BYTES + 1], "application/json"),
            )
            .mount(&server)
            .await;
        let err = fetch_catalogue(&reqwest::Client::new(), &source(&server))
            .await
            .unwrap_err();
        assert!(
            matches!(
                err,
                SourceError::TooLarge {
                    method: "searchProjects",
                    limit: MAX_RESPONSE_BYTES
                }
            ),
            "{err:?}"
        );
    }

    /// A body with no declared length is cut off once it passes the cap.
    #[tokio::test]
    async fn a_body_without_a_length_is_refused_past_the_cap() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut request = [0u8; 1024];
            let _ = socket.read(&mut request).await;
            let _ = socket
                .write_all(b"HTTP/1.1 200 OK\r\nconnection: close\r\n\r\n")
                .await;
            let chunk = vec![b'x'; 64 * 1024];
            // Far past the cap; the reader stops long before the end.
            for _ in 0..64 {
                if socket.write_all(&chunk).await.is_err() {
                    return;
                }
            }
        });
        let response = reqwest::get(format!("http://{addr}/")).await.unwrap();
        assert!(response.content_length().is_none());
        let err = read_capped(response, 256 * 1024).await.unwrap_err();
        assert!(
            matches!(err, ReadError::TooLarge { limit } if limit == 256 * 1024),
            "{err:?}"
        );
    }

    /// An install names the version and the CIDs it is fetched by, served
    /// from this registry.
    #[test]
    fn a_version_describes_its_install() {
        let src = RegistrySource {
            base_url: "https://reg.example".into(),
            limit: 100,
        };
        let view: VersionView =
            serde_json::from_value(version(HP, "lua", "1.2.0", "active", true, "available"))
                .unwrap();
        let install = registry_install_for(&src, &view, Some("beta".into()));
        assert_eq!(install.did, HP);
        assert_eq!(install.name, "lua");
        assert_eq!(install.channel.as_deref(), Some("beta"));
        assert_eq!(install.version, "1.2.0");
        assert_eq!(
            install.version_uri.as_deref(),
            Some(version_uri(HP, "lua", "1.2.0").as_str())
        );
        assert_eq!(
            install.manifest_cid.as_deref(),
            Some("bafymanifestrecord1.2.0")
        );
        assert_eq!(install.package_cid, "bafkreipackage1.2.0");
        assert_eq!(install.package_url, src.artifact_url("bafkreipackage1.2.0"));
        assert_eq!(install.manifest_blob_cid, "bafkreimanifest1.2.0");
        assert_eq!(
            install.manifest_url,
            src.artifact_url("bafkreimanifest1.2.0")
        );
    }

    #[test]
    fn a_repeated_or_empty_cursor_ends_paging() {
        assert_eq!(next_cursor(None, Some("a".into())).as_deref(), Some("a"));
        assert_eq!(next_cursor(Some("a"), Some("a".into())), None);
        assert_eq!(next_cursor(Some("a"), Some(String::new())), None);
        assert_eq!(next_cursor(Some("a"), None), None);
    }

    /// How many times the listing asked a project for its versions. The
    /// whole point of the fingerprint is that this stops growing.
    async fn list_versions_calls(server: &MockServer) -> usize {
        server
            .received_requests()
            .await
            .unwrap_or_default()
            .iter()
            .filter(|r| r.url.path() == "/xrpc/at.happyproto.registry.listVersions")
            .count()
    }

    /// The cache a refresh would hold after `listing`, keyed as
    /// [`fetch_listing`] reads it.
    fn cache_of(listing: &Listing) -> HashMap<(String, String), CatalogueEntry> {
        listing
            .entries
            .iter()
            .filter_map(|e| {
                e.publisher_did
                    .clone()
                    .map(|did| ((did, e.id.clone()), e.clone()))
            })
            .collect()
    }

    async fn mount_lua(server: &MockServer, version_number: &str) {
        mount_projects(
            server,
            serde_json::json!([project(
                HP,
                "lua",
                serde_json::json!({ "latest": channel(HP, "lua", version_number, "active", "available") })
            )]),
        )
        .await;
        mount_versions(
            server,
            HP,
            "lua",
            serde_json::json!([version(
                HP,
                "lua",
                version_number,
                "active",
                true,
                "available"
            )]),
        )
        .await;
    }

    /// An incremental pass over a project that has not moved reads no
    /// versions at all, and keeps the entry it already had.
    #[tokio::test]
    async fn an_unchanged_project_reads_no_versions_on_the_next_pass() {
        let server = MockServer::start().await;
        mount_lua(&server, "1.2.0").await;
        let src = source(&server);
        let client = reqwest::Client::new();

        let first = fetch_listing(&client, &src, RefreshMode::Full, &HashMap::new())
            .await
            .unwrap();
        assert_eq!(first.entries.len(), 1);
        assert_eq!(first.reused, 0, "nothing to reuse on a cold cache");
        let reads = list_versions_calls(&server).await;
        assert!(reads >= 1, "the first pass has to read the versions");

        let second = fetch_listing(&client, &src, RefreshMode::Incremental, &cache_of(&first))
            .await
            .unwrap();
        assert_eq!(second.reused, 1);
        assert_eq!(
            list_versions_calls(&server).await,
            reads,
            "an unchanged project must not be read again"
        );
        assert_eq!(second.entries[0].latest_version.as_deref(), Some("1.2.0"));
        assert_eq!(
            second.entries[0].releases.len(),
            first.entries[0].releases.len(),
            "the reused entry keeps its release list"
        );
    }

    /// A channel pointed somewhere new changes the fingerprint, so that
    /// project is read again and the entry follows it.
    #[tokio::test]
    async fn a_moved_channel_is_read_again() {
        let server = MockServer::start().await;
        mount_lua(&server, "1.2.0").await;
        let src = source(&server);
        let client = reqwest::Client::new();

        let first = fetch_listing(&client, &src, RefreshMode::Full, &HashMap::new())
            .await
            .unwrap();
        let cached = cache_of(&first);

        server.reset().await;
        mount_lua(&server, "1.3.0").await;

        let second = fetch_listing(&client, &src, RefreshMode::Incremental, &cached)
            .await
            .unwrap();
        assert_eq!(second.reused, 0, "a moved channel is not a cache hit");
        assert_eq!(
            list_versions_calls(&server).await,
            1,
            "the moved project is read once"
        );
        assert_eq!(second.entries[0].latest_version.as_deref(), Some("1.3.0"));
    }

    /// The periodic full pass exists to see what a project listing cannot
    /// show, so it reads versions even when nothing in the listing moved.
    #[tokio::test]
    async fn a_full_pass_reads_versions_even_when_nothing_moved() {
        let server = MockServer::start().await;
        mount_lua(&server, "1.2.0").await;
        let src = source(&server);
        let client = reqwest::Client::new();

        let first = fetch_listing(&client, &src, RefreshMode::Full, &HashMap::new())
            .await
            .unwrap();
        let reads = list_versions_calls(&server).await;

        let second = fetch_listing(&client, &src, RefreshMode::Full, &cache_of(&first))
            .await
            .unwrap();
        assert_eq!(second.reused, 0);
        assert!(
            list_versions_calls(&server).await > reads,
            "a full pass reads the versions whatever the cache holds"
        );
    }

    /// The fingerprint is the cache's own bookkeeping and must not reach the
    /// catalogue's wire shape.
    #[tokio::test]
    async fn the_fingerprint_is_not_serialised() {
        let server = MockServer::start().await;
        mount_lua(&server, "1.2.0").await;
        let listing = fetch_listing(
            &reqwest::Client::new(),
            &source(&server),
            RefreshMode::Full,
            &HashMap::new(),
        )
        .await
        .unwrap();
        let entry = &listing.entries[0];
        assert!(
            !entry.fingerprint.is_empty(),
            "the entry should carry a fingerprint internally"
        );
        let json = serde_json::to_value(entry).unwrap();
        assert!(
            json.get("fingerprint").is_none(),
            "fingerprint leaked into the catalogue response"
        );
    }
}
