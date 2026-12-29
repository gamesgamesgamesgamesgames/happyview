use crate::plugin::{LoadedPlugin, PluginInfo, PluginManifest, PluginSource, RegistryInstall};
use sha2::{Digest, Sha256};
use std::path::Path;

use crate::plugin::artifacts::ArtifactSources;
use crate::plugin::reference::RegistryRef;
use crate::plugin::registry_source::{
    MAX_MANIFEST_BYTES, MAX_PACKAGE_BYTES, ReadError, read_capped,
};

/// Highest plugin API version this binary understands. Version 2 added
/// `plugin_type`, capabilities, dependencies, and the library/interpreter
/// exports.
pub const MAX_API_VERSION: u32 = 2;
/// Lowest plugin API version this binary accepts, for every plugin type.
/// A version 1 manifest declares no capabilities and is refused at load.
const MIN_API_VERSION: u32 = 2;

/// The namespace `require` serves from the host rather than from a plugin, so
/// a published library can never shadow a built-in module. It lives with the
/// refusal because that refusal is the only thing a release build does with
/// it.
pub const BUILTIN_PREFIX: &str = "internal.";

#[derive(Debug, thiserror::Error)]
pub enum LoadError {
    #[error("Failed to read plugin file: {0}")]
    ReadFile(#[from] std::io::Error),
    #[error("Failed to download plugin: {0}")]
    Download(#[from] reqwest::Error),
    #[error("SHA256 mismatch: expected {expected}, got {actual}")]
    Sha256Mismatch { expected: String, actual: String },
    #[error(
        "{from} served {what} bytes that do not match their CID: expected {expected}, got {actual}"
    )]
    CidMismatch {
        what: &'static str,
        from: &'static str,
        expected: String,
        actual: String,
    },
    #[error("Failed to parse plugin info: {0}")]
    ParseInfo(#[from] serde_json::Error),
    #[error("the plugin's {what} is larger than {limit} bytes")]
    TooLarge { what: &'static str, limit: usize },
    #[error("Plugin API version {0} not supported (max {MAX_API_VERSION})")]
    UnsupportedApiVersion(String),
    #[error(
        "{plugin_type} plugins need an api_version: \"2\" manifest declaring capabilities (got api_version \"{api_version}\"); republish the plugin with a capabilities-declaring manifest"
    )]
    ApiVersionTooOld {
        plugin_type: &'static str,
        api_version: String,
    },
    #[error("Invalid dependency: {0}")]
    InvalidDependency(String),
    #[error("Invalid capabilities: {0}")]
    InvalidCapabilities(String),
    #[error("Invalid settings: {0}")]
    InvalidSettings(String),
    #[error("Invalid hooks: {0}")]
    InvalidHooks(String),
    #[error("Invalid lexicons: {0}")]
    InvalidLexicons(String),
    #[error("Invalid record scripts: {0}")]
    InvalidRecordScripts(String),
    #[error("Missing required secret: {0}")]
    MissingSecret(String),
    #[error(
        "required secret key '{key}' must start with '{expected_prefix}' (the id's derived secret prefix)"
    )]
    InvalidSecretKey {
        key: String,
        expected_prefix: String,
    },
    #[error("WASM validation failed: {0}")]
    WasmValidation(String),
    #[error("Manifest not found at {0}")]
    ManifestNotFound(String),
    #[error("the plugin's module URL is not a URL: {0}")]
    InvalidUrl(String),
    #[error("this plugin uses {0}, which HappyView doesn't enable")]
    DisabledProposal(&'static str),
    #[error("Capability mismatch: {0}")]
    CapabilityMismatch(String),
    #[error("Unknown host import: {0}")]
    UnknownImport(String),
    #[error(
        "this plugin needs a newer HappyView: it calls the host function '{import}', which HappyView {running} doesn't have"
    )]
    NeedsNewerHappyView {
        import: String,
        running: &'static str,
    },
    #[error("namespace '{0}' is reserved for built-in modules")]
    ReservedNamespace(String),
    #[error("interpreter '{id}' has an unusable language_id: {reason}")]
    InvalidLanguageId { id: String, reason: String },
    #[error("interpreter '{id}' declares an unusable supports_libraries: {reason}")]
    InvalidSupportsLibraries { id: String, reason: String },
    #[error("interpreter '{id}' declares an unusable extension: {reason}")]
    InvalidExtensions { id: String, reason: String },
}

/// Preview result with manifest and derived WASM URL
#[derive(Debug, Clone, serde::Serialize)]
pub struct PluginPreview {
    pub manifest: PluginManifest,
    pub manifest_url: String,
    pub wasm_url: String,
    /// The module, when it was already fetched and verified, so loading
    /// installs exactly the bytes that were checked rather than fetching
    /// again.
    #[serde(skip)]
    pub wasm_bytes: Option<Vec<u8>>,
    /// The registry release both artifacts were verified against.
    #[serde(skip)]
    pub registry: Option<RegistryInstall>,
}

/// Fetch a plugin's manifest. `url` is the module (`.wasm`, whose manifest
/// is the `manifest.json` beside it), the manifest itself, or a directory
/// holding `manifest.json`. A URL that is neither a module nor a
/// `manifest.json` is fetched as it is first, so a URL whose response is a
/// manifest (a registry artifact URL, say) is used whatever its path ends
/// in; only when that answers with something else does the directory's
/// `manifest.json` get fetched.
pub async fn fetch_manifest(
    client: &reqwest::Client,
    url: &str,
) -> Result<PluginPreview, LoadError> {
    if url.ends_with(".wasm") {
        let base = url.rsplit_once('/').map(|(b, _)| b).unwrap_or("");
        let manifest_url = format!("{}/manifest.json", base);
        let manifest = fetch_required_manifest(client, &manifest_url).await?;
        let wasm_url = format!("{}/{}", base, manifest.wasm_file);
        return Ok(preview_of(manifest, manifest_url, wasm_url));
    }

    if url.ends_with("manifest.json") {
        let manifest = fetch_required_manifest(client, url).await?;
        let wasm_url = module_url(url, &manifest.wasm_file)?;
        return Ok(preview_of(manifest, url.to_string(), wasm_url));
    }

    if let Some(manifest) = fetch_manifest_if_one(client, url).await? {
        let wasm_url = module_url(url, &manifest.wasm_file)?;
        return Ok(preview_of(manifest, url.to_string(), wasm_url));
    }

    // A directory.
    let base = url.trim_end_matches('/');
    let manifest_url = format!("{}/manifest.json", base);
    let manifest = fetch_required_manifest(client, &manifest_url).await?;
    let wasm_url = format!("{}/{}", base, manifest.wasm_file);
    Ok(preview_of(manifest, manifest_url, wasm_url))
}

fn preview_of(manifest: PluginManifest, manifest_url: String, wasm_url: String) -> PluginPreview {
    PluginPreview {
        manifest,
        manifest_url,
        wasm_url,
        wasm_bytes: None,
        registry: None,
    }
}

/// The manifest at `manifest_url`, which must be one.
async fn fetch_required_manifest(
    client: &reqwest::Client,
    manifest_url: &str,
) -> Result<PluginManifest, LoadError> {
    let response = client
        .get(manifest_url)
        .send()
        .await?
        .error_for_status()
        .map_err(|_| LoadError::ManifestNotFound(manifest_url.to_string()))?;
    Ok(serde_json::from_slice(
        &read_artifact(response, "manifest", MAX_MANIFEST_BYTES).await?,
    )?)
}

/// The manifest `url` answers with, or `None` when it answers with an error
/// status or with something that isn't a manifest. A URL that can't be
/// reached at all is an error: no other URL under it would answer either.
async fn fetch_manifest_if_one(
    client: &reqwest::Client,
    url: &str,
) -> Result<Option<PluginManifest>, LoadError> {
    let response = client.get(url).send().await?;
    if !response.status().is_success() {
        return Ok(None);
    }
    match read_artifact(response, "manifest", MAX_MANIFEST_BYTES).await {
        Ok(bytes) => Ok(serde_json::from_slice(&bytes).ok()),
        Err(LoadError::TooLarge { .. }) => Ok(None),
        Err(e) => Err(e),
    }
}

/// `wasm_file` resolved against the manifest's URL, as a browser resolves a
/// link: a bare name is a sibling of the manifest, and an absolute URL is
/// itself.
fn module_url(manifest_url: &str, wasm_file: &str) -> Result<String, LoadError> {
    reqwest::Url::parse(manifest_url)
        .and_then(|base| base.join(wasm_file))
        .map(String::from)
        .map_err(|e| LoadError::InvalidUrl(format!("{wasm_file} from {manifest_url}: {e}")))
}

/// Fetch a registry release's manifest and module, refusing either unless
/// its bytes hash to the blob CID the release declares. The registry, the
/// publisher's PDS and the local copy are trusted to serve bytes, not to
/// serve the right ones: the CIDs come from the publisher's signed records.
pub async fn fetch_registry_artifacts(
    client: &reqwest::Client,
    sources: &ArtifactSources,
    install: &RegistryInstall,
) -> Result<PluginPreview, LoadError> {
    let mut fetch = VerifiedFetch {
        client,
        sources,
        did: &install.did,
        pds: None,
    };
    let manifest_bytes = fetch
        .get(
            "manifest",
            MAX_MANIFEST_BYTES,
            &install.manifest_url,
            &install.manifest_blob_cid,
        )
        .await?;
    let manifest: PluginManifest = serde_json::from_slice(&manifest_bytes)?;
    let wasm_bytes = fetch
        .get(
            "module",
            MAX_PACKAGE_BYTES,
            &install.package_url,
            &install.package_cid,
        )
        .await?;

    Ok(PluginPreview {
        manifest,
        manifest_url: install.manifest_url.clone(),
        wasm_url: install.package_url.clone(),
        wasm_bytes: Some(wasm_bytes),
        registry: Some(install.clone()),
    })
}

/// Read an artifact's body, refusing one past `limit` bytes.
async fn read_artifact(
    response: reqwest::Response,
    what: &'static str,
    limit: usize,
) -> Result<Vec<u8>, LoadError> {
    match read_capped(response, limit).await {
        Ok(bytes) => Ok(bytes),
        Err(ReadError::Http(e)) => Err(LoadError::from(e)),
        Err(ReadError::TooLarge { limit }) => Err(LoadError::TooLarge { what, limit }),
    }
}

struct VerifiedFetch<'a> {
    client: &'a reqwest::Client,
    sources: &'a ArtifactSources,
    did: &'a str,
    /// The publisher's PDS, once resolved for a first fallback.
    pds: Option<String>,
}

impl VerifiedFetch<'_> {
    /// The bytes `expected_cid` names: the local copy when one is held,
    /// else from `url`, else from the publisher's PDS.
    async fn get(
        &mut self,
        what: &'static str,
        limit: usize,
        url: &str,
        expected_cid: &str,
    ) -> Result<Vec<u8>, LoadError> {
        // Nothing hashes to an empty CID, so there is nothing to check
        // against; refuse before fetching rather than serve unverified bytes.
        if expected_cid.is_empty() {
            return Err(LoadError::CidMismatch {
                what,
                from: "the registry",
                expected: String::new(),
                actual: "no CID to check against".to_string(),
            });
        }
        let cache = self.sources.cache.as_ref();
        if let Some(cache) = cache
            && let Some(bytes) = cache.get(expected_cid).await
        {
            return Ok(bytes);
        }
        let bytes =
            match fetch_verified(self.client, served_by(url), what, limit, url, expected_cid).await
            {
                Ok(bytes) => bytes,
                Err(registry) => {
                    self.publisher_fallback(what, limit, url, expected_cid, registry)
                        .await?
                }
            };
        if let Some(cache) = cache {
            cache.put(expected_cid, &bytes).await;
        }
        Ok(bytes)
    }

    async fn publisher_fallback(
        &mut self,
        what: &'static str,
        limit: usize,
        url: &str,
        expected_cid: &str,
        registry: LoadError,
    ) -> Result<Vec<u8>, LoadError> {
        let Some(plc_url) = &self.sources.plc_url else {
            return Err(registry);
        };
        let pds = match &self.pds {
            Some(pds) => pds.clone(),
            None => {
                match crate::plugin::publisher::resolve_pds(self.client, plc_url, self.did).await {
                    Ok(pds) => self.pds.insert(pds).clone(),
                    Err(e) => {
                        tracing::warn!(did = self.did, error = %e, "could not reach the publisher for a plugin {what} the registry did not serve");
                        return Err(registry);
                    }
                }
            }
        };
        let blob_url = crate::plugin::publisher::blob_url(&pds, self.did, expected_cid);
        if blob_url == url {
            return Err(registry);
        }
        tracing::warn!(did = self.did, cid = expected_cid, error = %registry, "the registry did not serve a plugin {what}; fetching it from the publisher's PDS");
        match fetch_verified(
            self.client,
            "the publisher's PDS",
            what,
            limit,
            &blob_url,
            expected_cid,
        )
        .await
        {
            Ok(bytes) => Ok(bytes),
            Err(publisher @ LoadError::CidMismatch { .. }) => Err(publisher),
            Err(_) if matches!(registry, LoadError::CidMismatch { .. }) => Err(registry),
            Err(publisher) => Err(publisher),
        }
    }
}

fn served_by(url: &str) -> &'static str {
    if url.contains("/xrpc/com.atproto.sync.getBlob?") {
        "the publisher's PDS"
    } else {
        "the registry"
    }
}

async fn fetch_verified(
    client: &reqwest::Client,
    from: &'static str,
    what: &'static str,
    limit: usize,
    url: &str,
    expected_cid: &str,
) -> Result<Vec<u8>, LoadError> {
    let response = client.get(url).send().await?.error_for_status()?;
    let bytes = read_artifact(response, what, limit).await?;
    check_cid(
        what,
        from,
        expected_cid,
        crate::cid_verify::raw_cid(&bytes).map(|cid| cid.to_string()),
    )?;
    Ok(bytes)
}

/// `actual` is `None` when the bytes could not be hashed. That is a
/// mismatch, never a match: treating it as an empty CID would let an empty
/// expected CID pass.
fn check_cid(
    what: &'static str,
    from: &'static str,
    expected: &str,
    actual: Option<String>,
) -> Result<(), LoadError> {
    match actual {
        Some(actual) if actual == expected => Ok(()),
        actual => Err(LoadError::CidMismatch {
            what,
            from,
            expected: expected.to_string(),
            actual: actual.unwrap_or_else(|| "unhashable bytes".to_string()),
        }),
    }
}

/// Load a plugin from a manifest (fetches WASM separately)
pub async fn load_from_manifest(
    client: &reqwest::Client,
    preview: &PluginPreview,
    expected_sha256: Option<&str>,
) -> Result<LoadedPlugin, LoadError> {
    validate_manifest(&preview.manifest)?;

    let wasm_bytes = match &preview.wasm_bytes {
        Some(bytes) => bytes.clone(),
        None => {
            let response = client
                .get(&preview.wasm_url)
                .send()
                .await?
                .error_for_status()?;
            read_artifact(response, "module", MAX_PACKAGE_BYTES).await?
        }
    };

    // Verify SHA256 if provided
    if let Some(expected) = expected_sha256 {
        let mut hasher = Sha256::new();
        hasher.update(&wasm_bytes);
        let actual = hex::encode(hasher.finalize());

        if actual != expected {
            return Err(LoadError::Sha256Mismatch {
                expected: expected.to_string(),
                actual,
            });
        }
    }

    let info: PluginInfo = preview.manifest.clone().into();
    validate_api_version(&info)?;
    validate_capabilities(&preview.manifest, &wasm_bytes)?;
    validate_exports(&preview.manifest, &wasm_bytes)?;

    Ok(LoadedPlugin {
        info,
        source: PluginSource::Url {
            url: preview.wasm_url.clone(),
            sha256: expected_sha256.map(String::from),
            registry: preview.registry.clone().map(Box::new),
        },
        wasm_bytes,
        manifest: Some(preview.manifest.clone()),
    })
}

/// Load a plugin from a local directory (requires manifest.json)
pub async fn load_from_file(path: &Path) -> Result<LoadedPlugin, LoadError> {
    // Load manifest.json
    let manifest_path = path.join("manifest.json");
    let manifest_content = tokio::fs::read_to_string(&manifest_path)
        .await
        .map_err(|_| LoadError::ManifestNotFound(manifest_path.display().to_string()))?;

    let manifest: PluginManifest = serde_json::from_str(&manifest_content)?;

    validate_manifest(&manifest)?;

    // Load WASM file specified in manifest.
    let wasm_path = path.join(&manifest.wasm_file);
    let wasm_bytes = tokio::fs::read(&wasm_path).await?;

    let info: PluginInfo = manifest.clone().into();
    validate_api_version(&info)?;
    validate_capabilities(&manifest, &wasm_bytes)?;
    validate_exports(&manifest, &wasm_bytes)?;

    Ok(LoadedPlugin {
        info,
        source: PluginSource::File {
            path: path.to_path_buf(),
        },
        wasm_bytes,
        manifest: Some(manifest),
    })
}

/// The plugin directories inside `dir`: each immediate subdirectory holding
/// a `manifest.json`, sorted so plugins load in the same order every time.
/// A missing or unreadable `dir` has none.
pub fn plugin_dirs_in(dir: &Path) -> Vec<std::path::PathBuf> {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut dirs: Vec<std::path::PathBuf> = entries
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| path.is_dir() && path.join("manifest.json").exists())
        .collect();
    dirs.sort();
    dirs
}

fn validate_api_version(info: &PluginInfo) -> Result<(), LoadError> {
    // Parse as integer for comparison
    let plugin_version: u32 = info.api_version.parse().unwrap_or(0);

    if plugin_version > MAX_API_VERSION {
        return Err(LoadError::UnsupportedApiVersion(info.api_version.clone()));
    }
    if plugin_version < MIN_API_VERSION {
        return Err(LoadError::ApiVersionTooOld {
            plugin_type: "plugin",
            api_version: info.api_version.clone(),
        });
    }

    Ok(())
}

/// A plugin that lists record scripts must export their handler.
pub fn validate_exports(manifest: &PluginManifest, wasm_bytes: &[u8]) -> Result<(), LoadError> {
    if manifest.record_scripts.is_empty()
        || crate::plugin::records::exports_handler(wasm_bytes).map_err(LoadError::WasmValidation)?
    {
        return Ok(());
    }
    Err(LoadError::InvalidRecordScripts(format!(
        "plugin '{}' lists record_scripts but exports no {}",
        manifest.id,
        crate::plugin::records::EXPORT
    )))
}

/// Every plugin must declare every capability its imports need.
pub fn validate_capabilities(
    manifest: &PluginManifest,
    wasm_bytes: &[u8],
) -> Result<(), LoadError> {
    use crate::plugin::capabilities::{ImportError, analyze_imports, check_declared};
    if let Some(proposal) = crate::plugin::runtime::disabled_proposal(wasm_bytes) {
        return Err(LoadError::DisabledProposal(proposal));
    }
    let requirements = analyze_imports(wasm_bytes).map_err(|e| match e {
        ImportError::UnknownHostFunction(import) => LoadError::NeedsNewerHappyView {
            import,
            running: crate::version::version(),
        },
        ImportError::Refused(message) => LoadError::UnknownImport(message),
    })?;
    check_declared(&manifest.capabilities, &requirements).map_err(|missing| {
        let names: Vec<String> = missing
            .iter()
            .map(|r| {
                format!(
                    "{} (needs {})",
                    r.import,
                    r.any_of
                        .iter()
                        .map(|c| c.as_str())
                        .collect::<Vec<_>>()
                        .join(" or ")
                )
            })
            .collect();
        LoadError::CapabilityMismatch(format!(
            "plugin '{}' imports {} but does not declare the capability",
            manifest.id,
            names.join(", ")
        ))
    })
}

/// A bare hostname, optionally prefixed `*.` for subdomains. No scheme, path,
/// port or whitespace; at least one label after the wildcard.
pub fn is_valid_host_pattern(pattern: &str) -> bool {
    let host = pattern.strip_prefix("*.").unwrap_or(pattern);
    !host.is_empty()
        && host.len() <= 253
        && host.split('.').all(|label| {
            !label.is_empty()
                && label.len() <= 63
                && label.chars().all(|c| c.is_ascii_alphanumeric() || c == '-')
                && !label.starts_with('-')
                && !label.ends_with('-')
        })
}

/// The shape a `language_id` may take: lowercase alphanumerics, `-` and `_`,
/// starting with a letter. Conservative on purpose — the value is stored in
/// `scripts.script_type` and shown as an editor mode, so it has to survive a
/// column, a URL and a Monaco language name unchanged, and a leading digit is
/// an identifier in too few of those places to be worth allowing.
pub fn is_valid_language_id(id: &str) -> bool {
    let mut chars = id.chars();
    chars.next().is_some_and(|first| first.is_ascii_lowercase())
        && chars.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-' || c == '_')
}

/// The shape a project file extension may take: 1-16 lowercase ASCII letters
/// or digits, with no dot. A file is matched on the text after its last dot,
/// so anything else is a claim no file name can meet. `json` is refused
/// because a project's lexicons are `.json` files.
pub fn is_valid_extension(extension: &str) -> bool {
    (1..=16).contains(&extension.len())
        && extension
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit())
        && extension != "json"
}

/// An interpreter's own manifest rules. It bridges whatever is installed
/// through the API surface, so it names a language and the libraries it can
/// reach, and never a dependency it would not call by name.
fn validate_interpreter(manifest: &PluginManifest) -> Result<(), LoadError> {
    use crate::plugin::ANY_LIBRARY;

    let id = manifest.id.clone();
    let Some(language_id) = manifest.language_id.as_deref() else {
        return Err(LoadError::InvalidLanguageId {
            id,
            reason: "the field is required and names the script_type this interpreter serves"
                .into(),
        });
    };
    if !is_valid_language_id(language_id) {
        return Err(LoadError::InvalidLanguageId {
            id,
            reason: format!(
                "'{language_id}' must be lowercase alphanumerics, '-' or '_', starting with a letter"
            ),
        });
    }

    let wildcard = manifest
        .supports_libraries
        .iter()
        .any(|entry| entry == ANY_LIBRARY);
    if wildcard && manifest.supports_libraries.len() > 1 {
        return Err(LoadError::InvalidSupportsLibraries {
            id,
            reason: format!(
                "'{ANY_LIBRARY}' already covers every library; listing ids beside it contradicts it"
            ),
        });
    }
    if manifest
        .supports_libraries
        .iter()
        .any(|entry| entry.is_empty())
    {
        return Err(LoadError::InvalidSupportsLibraries {
            id,
            reason: format!("an entry must be '{ANY_LIBRARY}' or a plugin id, never empty"),
        });
    }

    let extensions = crate::plugin::types::effective_extensions(manifest);
    for (i, extension) in extensions.iter().enumerate() {
        if !is_valid_extension(extension) {
            return Err(LoadError::InvalidExtensions {
                id,
                reason: format!(
                    "'{extension}' must be 1-16 lowercase letters or digits with no dot, and not 'json', which names lexicons"
                ),
            });
        }
        if extensions[..i].contains(extension) {
            return Err(LoadError::InvalidExtensions {
                id,
                reason: format!("extension '{extension}' is listed twice"),
            });
        }
    }
    Ok(())
}

/// Structural checks that do not need the WASM bytes.
pub fn validate_manifest(manifest: &PluginManifest) -> Result<(), LoadError> {
    use crate::plugin::PluginType;
    use crate::plugin::capabilities::PluginCapability;

    let api_version: u32 = manifest.api_version.parse().unwrap_or(0);
    if api_version > MAX_API_VERSION {
        return Err(LoadError::UnsupportedApiVersion(
            manifest.api_version.clone(),
        ));
    }
    if api_version < MIN_API_VERSION {
        return Err(LoadError::ApiVersionTooOld {
            plugin_type: manifest.plugin_type.as_str(),
            api_version: manifest.api_version.clone(),
        });
    }
    if manifest.plugin_type == PluginType::Library {
        let namespace = manifest.namespace.as_deref().unwrap_or(&manifest.id);
        if namespace.starts_with(BUILTIN_PREFIX) {
            return Err(LoadError::ReservedNamespace(namespace.to_string()));
        }
    }
    if manifest.plugin_type == PluginType::Interpreter {
        validate_interpreter(manifest)?;
    }
    crate::plugin::settings::validate_definitions(&manifest.settings)
        .map_err(LoadError::InvalidSettings)?;
    crate::plugin::hooks::validate_definitions(&manifest.hooks).map_err(LoadError::InvalidHooks)?;
    crate::plugin::lexicons::validate(manifest).map_err(LoadError::InvalidLexicons)?;
    crate::plugin::records::validate(manifest, &Default::default())
        .map_err(|e| LoadError::InvalidRecordScripts(e.to_string()))?;
    // Neither an auth plugin nor an interpreter calls another plugin by name,
    // so a dependency edge would pin one it never reaches.
    if matches!(
        manifest.plugin_type,
        PluginType::Auth | PluginType::Interpreter
    ) && !manifest.dependencies.is_empty()
    {
        return Err(LoadError::InvalidDependency(format!(
            "{} plugin '{}' cannot declare dependencies",
            manifest.plugin_type.as_str(),
            manifest.id
        )));
    }
    for dep in &manifest.dependencies {
        if dep.id == manifest.id {
            return Err(LoadError::InvalidDependency(format!(
                "plugin '{}' cannot depend on itself",
                manifest.id
            )));
        }
        if semver::VersionReq::parse(&dep.version).is_err() {
            return Err(LoadError::InvalidDependency(format!(
                "plugin '{}' declares an invalid version requirement '{}' for '{}'",
                manifest.id, dep.version, dep.id
            )));
        }
    }

    let restricted = manifest
        .capabilities
        .contains(&PluginCapability::NetworkRequest);
    let defined = manifest
        .capabilities
        .contains(&PluginCapability::NetworkRequestDefined);
    let unrestricted = manifest
        .capabilities
        .contains(&PluginCapability::NetworkRequestUnrestricted);
    if [restricted, defined, unrestricted]
        .into_iter()
        .filter(|&declared| declared)
        .count()
        > 1
    {
        return Err(LoadError::InvalidCapabilities(
            "network:request, network:request:defined and network:request:unrestricted are mutually exclusive; declare at most one".into(),
        ));
    }
    if restricted && manifest.allowed_hosts.is_empty() {
        return Err(LoadError::InvalidCapabilities(
            "network:request requires a non-empty allowed_hosts; use network:request:unrestricted to reach any host".into(),
        ));
    }
    if unrestricted && !manifest.allowed_hosts.is_empty() {
        return Err(LoadError::InvalidCapabilities(
            "network:request:unrestricted already grants every host; allowed_hosts must be empty"
                .into(),
        ));
    }
    if defined && !manifest.allowed_hosts.is_empty() {
        return Err(LoadError::InvalidCapabilities(
            "network:request:defined takes its hosts from the plugin's settings, not the manifest; allowed_hosts must be empty".into(),
        ));
    }
    for host in &manifest.allowed_hosts {
        if !is_valid_host_pattern(host) {
            return Err(LoadError::InvalidCapabilities(format!(
                "'{host}' is not a valid allowed_hosts entry (bare hostname, optionally prefixed '*.')"
            )));
        }
    }

    let expected_prefix = crate::plugin::secrets::secret_env_prefix(&manifest.id);
    for secret in &manifest.required_secrets {
        if !secret.key.starts_with(&expected_prefix) {
            return Err(LoadError::InvalidSecretKey {
                key: secret.key.clone(),
                expected_prefix,
            });
        }
    }

    Ok(())
}

/// Validate that all required secrets are present
pub fn validate_secrets(
    info: &PluginInfo,
    available_secrets: &std::collections::HashMap<String, String>,
) -> Result<(), LoadError> {
    for secret in &info.required_secrets {
        if !available_secrets.contains_key(secret) {
            return Err(LoadError::MissingSecret(secret.clone()));
        }
    }
    Ok(())
}

/// One `PLUGIN_URLS` entry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BootPlugin {
    Url {
        id: String,
        url: String,
        sha256: Option<String>,
    },
    Registry {
        id: String,
        reference: RegistryRef,
    },
}

impl BootPlugin {
    pub fn id(&self) -> &str {
        match self {
            BootPlugin::Url { id, .. } | BootPlugin::Registry { id, .. } => id,
        }
    }
}

/// Parse `PLUGIN_URLS`, a comma-separated list of `id|url|sha256:hash`,
/// `id|<registry reference>`, or a bare registry reference (see
/// [`RegistryRef`]), whose id is its project name. An entry that can't be
/// used is an error naming it.
///
/// These plugins are loaded from the environment at every boot, so the
/// operator's list wins over anything the owner changed. Plugins an instance
/// should start with and then leave to its owner are
/// `HAPPYVIEW_DEFAULT_PLUGINS` (`admin::default_plugins`), installed once.
pub fn parse_plugin_urls(env_value: &str) -> Vec<Result<BootPlugin, String>> {
    env_value
        .split(',')
        .map(str::trim)
        .filter(|entry| !entry.is_empty())
        .filter_map(|entry| {
            let parts: Vec<&str> = entry.split('|').collect();
            let (id, source, sha256) = match parts.as_slice() {
                [source] => (None, *source, None),
                [id, source, rest @ ..] => (
                    Some(id.to_string()),
                    *source,
                    rest.first().and_then(|s| s.strip_prefix("sha256:").map(String::from)),
                ),
                [] => return None,
            };
            match (RegistryRef::parse(source), id) {
                (Some(Err(e)), _) => Some(Err(e)),
                (Some(Ok(_)), _) if sha256.is_some() => Some(Err(format!(
                    "'{entry}': a registry plugin is checked against the CIDs its version names, not a sha256"
                ))),
                (Some(Ok(reference)), id) => Some(Ok(BootPlugin::Registry {
                    id: id.unwrap_or_else(|| reference.name.clone()),
                    reference,
                })),
                (None, Some(id)) => Some(Ok(BootPlugin::Url {
                    id,
                    url: source.to_string(),
                    sha256,
                })),
                (None, None) => None,
            }
        })
        .collect()
}

/// A fixture directory whose module is built, or `None` having named the build
/// that produces it. Every fixture's `target/` is gitignored, so an absent
/// artefact is a step nobody ran, and panicking on one reports it as a
/// regression in the code under test instead.
#[cfg(test)]
pub(crate) fn built_fixture(name: &str, target: &str) -> Option<std::path::PathBuf> {
    let dir = Path::new(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures")).join(name);
    if dir
        .join(format!("target/{target}/release/{name}.wasm"))
        .exists()
    {
        return Some(dir);
    }
    crate::test_support::unavailable(&format!(
        "{name} fixture not built. Run: cargo build \
         --manifest-path tests/fixtures/{name}/Cargo.toml --target {target} --release"
    ));
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_parse_plugin_urls() {
        let input =
            "steam|https://example.com/steam.wasm|sha256:abc123,gog|https://example.com/gog.wasm";
        let result = parse_plugin_urls(input);

        assert_eq!(
            result,
            vec![
                Ok(BootPlugin::Url {
                    id: "steam".into(),
                    url: "https://example.com/steam.wasm".into(),
                    sha256: Some("abc123".into()),
                }),
                Ok(BootPlugin::Url {
                    id: "gog".into(),
                    url: "https://example.com/gog.wasm".into(),
                    sha256: None,
                }),
            ]
        );
    }

    #[test]
    fn plugin_urls_take_registry_references() {
        let result = parse_plugin_urls(
            "did:plc:abc/lua@1.0.0, http|at://did:plc:abc/software.release.version/http:2.0.0",
        );
        let reference = |name: &str, version: &str| RegistryRef {
            actor: "did:plc:abc".into(),
            name: name.into(),
            pick: crate::plugin::publisher::Pick::Version(version.into()),
        };
        assert_eq!(
            result,
            vec![
                Ok(BootPlugin::Registry {
                    id: "lua".into(),
                    reference: reference("lua", "1.0.0"),
                }),
                Ok(BootPlugin::Registry {
                    id: "http".into(),
                    reference: reference("http", "2.0.0"),
                }),
            ]
        );
    }

    #[test]
    fn a_registry_reference_with_a_sha256_or_a_bad_shape_is_an_error() {
        let result = parse_plugin_urls("lua|did:plc:abc/lua@1.0.0|sha256:abc,did:plc:abc/lua");
        assert_eq!(result.len(), 2);
        assert!(result.iter().all(Result::is_err), "{result:?}");
    }

    #[test]
    fn a_bare_url_without_an_id_is_dropped() {
        assert!(parse_plugin_urls("https://example.com/p.wasm").is_empty());
    }

    #[test]
    fn test_validate_api_version() {
        let info = PluginInfo {
            id: "test".into(),
            name: "Test".into(),
            version: "1.0.0".into(),
            api_version: "2".into(),
            icon_url: None,
            required_secrets: vec![],
            auth_type: "oauth2".into(),
            config_schema: None,
        };

        assert!(validate_api_version(&info).is_ok());

        let old_info = PluginInfo {
            api_version: "1".into(),
            ..info.clone()
        };
        assert!(matches!(
            validate_api_version(&old_info),
            Err(LoadError::ApiVersionTooOld { .. })
        ));

        let future_info = PluginInfo {
            api_version: "99".into(),
            ..info
        };

        assert!(matches!(
            validate_api_version(&future_info),
            Err(LoadError::UnsupportedApiVersion(_))
        ));
    }

    fn manifest(json: &str) -> PluginManifest {
        serde_json::from_str(json).unwrap()
    }

    #[test]
    fn validate_manifest_accepts_api_version_2_library() {
        let m = manifest(
            r#"{"id":"http","name":"HTTP","version":"1.0.0","api_version":"2","plugin_type":"library",
                "capabilities":["network:request:unrestricted"]}"#,
        );
        assert!(validate_manifest(&m).is_ok());
    }

    #[test]
    fn validate_manifest_checks_declared_settings() {
        let m = manifest(
            r#"{"id":"x","name":"X","version":"1.0.0","api_version":"2","plugin_type":"library",
                "settings":[{"key":"mode","name":"Mode","type":"enum","options":[]}]}"#,
        );
        let err = validate_manifest(&m).unwrap_err();
        assert!(matches!(err, LoadError::InvalidSettings(_)), "{err}");
    }

    #[test]
    fn validate_manifest_rejects_library_on_api_version_1() {
        let m = manifest(
            r#"{"id":"http","name":"HTTP","version":"1.0.0","api_version":"1","plugin_type":"library"}"#,
        );
        assert!(matches!(
            validate_manifest(&m),
            Err(LoadError::ApiVersionTooOld { .. })
        ));
    }

    #[test]
    fn validate_manifest_rejects_future_api_version() {
        let m = manifest(r#"{"id":"x","name":"X","version":"1.0.0","api_version":"3"}"#);
        assert!(matches!(
            validate_manifest(&m),
            Err(LoadError::UnsupportedApiVersion(_))
        ));
    }

    #[test]
    fn validate_manifest_rejects_bad_dependency_requirement() {
        let m = manifest(
            r#"{"id":"record","name":"R","version":"1.0.0","api_version":"2","plugin_type":"library",
                "dependencies":[{"id":"db","version":"not a range"}]}"#,
        );
        let err = validate_manifest(&m).unwrap_err();
        assert!(matches!(err, LoadError::InvalidDependency(_)), "{err}");
        assert!(err.to_string().contains("db"));
    }

    #[test]
    fn validate_manifest_rejects_self_dependency() {
        let m = manifest(
            r#"{"id":"db","name":"DB","version":"1.0.0","api_version":"2","plugin_type":"library",
                "dependencies":[{"id":"db"}]}"#,
        );
        assert!(matches!(
            validate_manifest(&m),
            Err(LoadError::InvalidDependency(_))
        ));
    }

    #[test]
    fn validate_manifest_rejects_dependencies_on_auth_plugins() {
        let m = manifest(
            r#"{"id":"steam","name":"S","version":"1.0.0","api_version":"2",
                "dependencies":[{"id":"http"}]}"#,
        );
        assert!(matches!(
            validate_manifest(&m),
            Err(LoadError::InvalidDependency(_))
        ));
    }

    #[test]
    fn validate_manifest_rejects_api_version_1_for_auth_plugins() {
        let m = manifest(r#"{"id":"steam","name":"Steam","version":"1.0.0","api_version":"1"}"#);
        let err = validate_manifest(&m).unwrap_err();
        assert!(matches!(err, LoadError::ApiVersionTooOld { .. }), "{err}");
        let msg = err.to_string();
        assert!(msg.contains("api_version: \"2\""), "{msg}");
        assert!(msg.contains("capabilities"), "{msg}");
    }

    #[test]
    fn validate_manifest_network_request_needs_hosts() {
        let m = manifest(
            r#"{"id":"x","name":"X","version":"1.0.0","api_version":"2","plugin_type":"library",
                "capabilities":["network:request"]}"#,
        );
        let err = validate_manifest(&m).unwrap_err();
        assert!(matches!(err, LoadError::InvalidCapabilities(_)), "{err}");
        assert!(err.to_string().contains("allowed_hosts"));
    }

    #[test]
    fn validate_manifest_unrestricted_network_forbids_hosts() {
        let m = manifest(
            r#"{"id":"x","name":"X","version":"1.0.0","api_version":"2","plugin_type":"library",
                "capabilities":["network:request:unrestricted"],"allowed_hosts":["a.example"]}"#,
        );
        assert!(matches!(
            validate_manifest(&m),
            Err(LoadError::InvalidCapabilities(_))
        ));
    }

    #[test]
    fn validate_manifest_defined_network_forbids_manifest_hosts() {
        let m = manifest(
            r#"{"id":"x","name":"X","version":"1.0.0","api_version":"2","plugin_type":"library",
                "capabilities":["network:request:defined"],"allowed_hosts":["a.example"]}"#,
        );
        let err = validate_manifest(&m).unwrap_err();
        assert!(matches!(err, LoadError::InvalidCapabilities(_)), "{err}");
        assert!(err.to_string().contains("allowed_hosts"));
    }

    #[test]
    fn validate_manifest_defined_with_network_request_refused() {
        let m = manifest(
            r#"{"id":"x","name":"X","version":"1.0.0","api_version":"2","plugin_type":"library",
                "capabilities":["network:request:defined","network:request"],"allowed_hosts":["a.example"]}"#,
        );
        assert!(matches!(
            validate_manifest(&m),
            Err(LoadError::InvalidCapabilities(_))
        ));
    }

    #[test]
    fn validate_manifest_defined_with_unrestricted_refused() {
        let m = manifest(
            r#"{"id":"x","name":"X","version":"1.0.0","api_version":"2","plugin_type":"library",
                "capabilities":["network:request:defined","network:request:unrestricted"]}"#,
        );
        assert!(matches!(
            validate_manifest(&m),
            Err(LoadError::InvalidCapabilities(_))
        ));
    }

    #[test]
    fn validate_manifest_defined_with_empty_hosts_loads() {
        let m = manifest(
            r#"{"id":"x","name":"X","version":"1.0.0","api_version":"2","plugin_type":"library",
                "capabilities":["network:request:defined"]}"#,
        );
        assert!(validate_manifest(&m).is_ok());
    }

    #[test]
    fn validate_manifest_rejects_bad_host_patterns() {
        for bad in ["https://a.example", "a.example/path", "a b", "*", "*.", ""] {
            let m = manifest(&format!(
                r#"{{"id":"x","name":"X","version":"1.0.0","api_version":"2","plugin_type":"library",
                    "capabilities":["network:request"],"allowed_hosts":["{bad}"]}}"#
            ));
            assert!(
                matches!(
                    validate_manifest(&m),
                    Err(LoadError::InvalidCapabilities(_))
                ),
                "{bad}"
            );
        }
    }

    #[test]
    fn validate_manifest_accepts_a_secret_key_under_the_plugin_s_prefix() {
        let m = manifest(
            r#"{"id":"auth-steam","name":"Steam","version":"1.0.0","api_version":"2",
                "required_secrets":[{"key":"PLUGIN_AUTH_STEAM_API_KEY","name":"API key"}]}"#,
        );
        assert!(validate_manifest(&m).is_ok());
    }

    #[test]
    fn validate_manifest_rejects_a_secret_key_outside_the_plugin_s_prefix() {
        let m = manifest(
            r#"{"id":"auth-steam","name":"Steam","version":"1.0.0","api_version":"2",
                "required_secrets":[{"key":"PLUGIN_STEAM_API_KEY","name":"API key"}]}"#,
        );
        let err = validate_manifest(&m).unwrap_err();
        assert!(matches!(err, LoadError::InvalidSecretKey { .. }), "{err}");
        let msg = err.to_string();
        assert!(msg.contains("PLUGIN_STEAM_API_KEY"), "{msg}");
        assert!(msg.contains("PLUGIN_AUTH_STEAM_"), "{msg}");
    }

    /// Smallest module importing `host_kv_get` from `env`.
    fn module_importing_kv_get() -> Vec<u8> {
        wat::parse_str(
            r#"(module (import "env" "host_kv_get" (func)) (memory (export "memory") 1))"#,
        )
        .unwrap()
    }

    #[test]
    fn validate_capabilities_rejects_undeclared_import() {
        let m = manifest(
            r#"{"id":"x","name":"X","version":"1.0.0","api_version":"2","plugin_type":"library",
                "capabilities":[]}"#,
        );
        let err = validate_capabilities(&m, &module_importing_kv_get()).unwrap_err();
        assert!(matches!(err, LoadError::CapabilityMismatch(_)), "{err}");
        assert!(err.to_string().contains("host_kv_get"), "{err}");
    }

    #[test]
    fn a_plugin_using_gc_is_refused_at_load_naming_the_proposal() {
        let m = manifest(
            r#"{"id":"x","name":"X","version":"1.0.0","api_version":"2","plugin_type":"library",
                "capabilities":[]}"#,
        );
        let gc =
            wat::parse_str(r#"(module (type (struct (field i32))) (memory (export "memory") 1))"#)
                .unwrap();
        let err = validate_capabilities(&m, &gc).unwrap_err();
        assert!(matches!(err, LoadError::DisabledProposal(_)), "{err}");
        assert_eq!(
            err.to_string(),
            "this plugin uses WebAssembly GC, which HappyView doesn't enable"
        );
    }

    #[test]
    fn validate_capabilities_accepts_declared_import() {
        let m = manifest(
            r#"{"id":"x","name":"X","version":"1.0.0","api_version":"2","plugin_type":"library",
                "capabilities":["kv:read"]}"#,
        );
        assert!(validate_capabilities(&m, &module_importing_kv_get()).is_ok());
    }

    /// The two concurrent-call imports reach nothing `host_call_library` does
    /// not, so they sit behind the same capability and no other.
    #[test]
    fn validate_capabilities_gates_the_concurrent_call_imports_on_library_call() {
        let wasm = wat::parse_str(
            r#"(module
                (import "env" "host_call_library_start" (func (param i32 i32 i32 i32 i32 i32) (result i32)))
                (import "env" "host_call_library_wait_any" (func (param i32 i32) (result i64)))
                (memory (export "memory") 1))"#,
        )
        .unwrap();
        let undeclared = manifest(
            r#"{"id":"x","name":"X","version":"1.0.0","api_version":"2","plugin_type":"library",
                "capabilities":[]}"#,
        );
        let err = validate_capabilities(&undeclared, &wasm).unwrap_err();
        assert!(matches!(err, LoadError::CapabilityMismatch(_)), "{err}");
        assert!(err.to_string().contains("library:call"), "{err}");

        let declared = manifest(
            r#"{"id":"x","name":"X","version":"1.0.0","api_version":"2","plugin_type":"library",
                "capabilities":["library:call"]}"#,
        );
        assert!(validate_capabilities(&declared, &wasm).is_ok());
    }

    fn module_importing_wasi(name: &str) -> Vec<u8> {
        wat::parse_str(format!(
            r#"(module (import "wasi_snapshot_preview1" "{name}" (func)) (memory (export "memory") 1))"#
        ))
        .unwrap()
    }

    /// A preview-1 import is cross-checked against the manifest exactly as
    /// an `env` import is: refused undeclared, with the import and the
    /// capability named, and accepted once declared.
    #[test]
    fn validate_capabilities_gates_each_wasi_import_on_its_capability() {
        for (import, capability) in [
            ("clock_time_get", "wasi:clock"),
            ("clock_res_get", "wasi:clock"),
            ("random_get", "wasi:random"),
            ("fd_write", "wasi:stdio"),
        ] {
            let wasm = module_importing_wasi(import);
            let undeclared = manifest(
                r#"{"id":"x","name":"X","version":"1.0.0","api_version":"2","plugin_type":"library",
                    "capabilities":[]}"#,
            );
            let err = validate_capabilities(&undeclared, &wasm).unwrap_err();
            assert!(
                matches!(err, LoadError::CapabilityMismatch(_)),
                "{import}: {err}"
            );
            assert!(err.to_string().contains(import), "{err}");
            assert!(err.to_string().contains(capability), "{err}");

            let declared = manifest(&format!(
                r#"{{"id":"x","name":"X","version":"1.0.0","api_version":"2","plugin_type":"library",
                    "capabilities":["{capability}"]}}"#
            ));
            assert!(validate_capabilities(&declared, &wasm).is_ok(), "{import}");
        }
    }

    #[test]
    fn validate_capabilities_names_a_host_function_this_happyview_lacks() {
        let m = manifest(
            r#"{"id":"x","name":"X","version":"1.0.0","api_version":"2","plugin_type":"library",
                "capabilities":[]}"#,
        );
        let wasm = wat::parse_str(
            r#"(module (import "env" "host_from_the_future" (func)) (memory (export "memory") 1))"#,
        )
        .unwrap();
        let err = validate_capabilities(&m, &wasm).unwrap_err();
        assert!(
            matches!(&err, LoadError::NeedsNewerHappyView { import, .. } if import == "host_from_the_future"),
            "{err}"
        );
        assert!(err.to_string().contains("needs a newer HappyView"), "{err}");
    }

    /// A lifecycle import needs no capability; a filesystem import is
    /// refused whatever the manifest declares.
    #[test]
    fn validate_capabilities_frees_lifecycle_and_refuses_filesystem_wasi_imports() {
        let bare = manifest(
            r#"{"id":"x","name":"X","version":"1.0.0","api_version":"2","plugin_type":"library",
                "capabilities":[]}"#,
        );
        assert!(validate_capabilities(&bare, &module_importing_wasi("proc_exit")).is_ok());

        let everything = manifest(
            r#"{"id":"x","name":"X","version":"1.0.0","api_version":"2","plugin_type":"library",
                "capabilities":["wasi:clock","wasi:random","wasi:stdio","script:host"]}"#,
        );
        let err =
            validate_capabilities(&everything, &module_importing_wasi("path_open")).unwrap_err();
        assert!(matches!(err, LoadError::UnknownImport(_)), "{err}");
        assert!(err.to_string().contains("path_open"), "{err}");
    }

    /// The `wasi_forbidden` fixture links `path_open` and declares every
    /// preview-1 capability there is; the loader still refuses it, naming
    /// the import.
    #[tokio::test]
    async fn wasi_forbidden_fixture_is_refused_by_name() {
        let Some(dir) = built_fixture("wasi_forbidden", "wasm32-wasip1") else {
            return;
        };
        let Err(err) = load_from_file(&dir).await else {
            panic!("a filesystem import was accepted");
        };
        assert!(matches!(err, LoadError::UnknownImport(_)), "{err}");
        assert!(err.to_string().contains("path_open"), "{err}");
    }

    #[tokio::test]
    async fn wasi_probe_fixture_loads_with_its_three_capabilities() {
        let Some(dir) = built_fixture("wasi_probe", "wasm32-wasip1") else {
            return;
        };
        let plugin = load_from_file(&dir).await.expect("the probe should load");
        assert_eq!(plugin.info.id, "wasi_probe");
    }

    #[test]
    fn internal_namespace_is_reserved() {
        let manifest: PluginManifest = serde_json::from_value(serde_json::json!({
            "id": "acme-time", "name": "Time", "version": "1.0.0", "api_version": "2",
            "plugin_type": "library", "namespace": "internal.time", "capabilities": [],
        }))
        .unwrap();
        let err = validate_manifest(&manifest).unwrap_err();
        assert!(
            matches!(err, LoadError::ReservedNamespace(ref ns) if ns == "internal.time"),
            "{err}"
        );
        assert!(err.to_string().contains("reserved for built-in modules"));
    }

    fn interpreter_manifest(extra: &str) -> PluginManifest {
        manifest(&format!(
            r#"{{"id":"lua","name":"Lua","version":"1.0.0","api_version":"2",
                "plugin_type":"interpreter","capabilities":["script:host"]{extra}}}"#
        ))
    }

    #[test]
    fn validate_manifest_accepts_an_interpreter_naming_its_language() {
        let m = interpreter_manifest(r#","language_id":"lua54""#);
        assert!(validate_manifest(&m).is_ok());
        assert_eq!(m.supports_libraries, vec!["*".to_string()]);
    }

    #[test]
    fn validate_manifest_refuses_an_interpreter_without_a_language_id() {
        let err = validate_manifest(&interpreter_manifest("")).unwrap_err();
        assert!(matches!(err, LoadError::InvalidLanguageId { .. }), "{err}");
        assert!(err.to_string().contains("language_id"), "{err}");
    }

    /// The value reaches a stored column, a URL and an editor mode, so
    /// anything but the conservative shape is refused rather than escaped.
    #[test]
    fn validate_manifest_refuses_a_language_id_outside_the_allowed_shape() {
        for bad in ["Lua", "5lua", "lua.5", "lua 5", "lua/5", "", "-lua", "_lua"] {
            let m = interpreter_manifest(&format!(r#","language_id":"{bad}""#));
            let err = validate_manifest(&m).unwrap_err();
            assert!(
                matches!(err, LoadError::InvalidLanguageId { .. }),
                "{bad}: {err}"
            );
        }
        for good in ["lua", "lua54", "lua-5", "lua_5", "l"] {
            let m = interpreter_manifest(&format!(r#","language_id":"{good}""#));
            assert!(validate_manifest(&m).is_ok(), "{good}");
        }
    }

    /// `*` already covers everything, so naming ids beside it says two
    /// different things at once rather than widening the list.
    #[test]
    fn validate_manifest_refuses_a_wildcard_mixed_with_named_libraries() {
        let m = interpreter_manifest(
            r#","language_id":"lua","supports_libraries":["*","happyview-db"]"#,
        );
        let err = validate_manifest(&m).unwrap_err();
        assert!(
            matches!(err, LoadError::InvalidSupportsLibraries { .. }),
            "{err}"
        );
        assert!(err.to_string().contains("supports_libraries"), "{err}");

        let named =
            interpreter_manifest(r#","language_id":"lua","supports_libraries":["happyview-db"]"#);
        assert!(validate_manifest(&named).is_ok());
        let only_wildcard =
            interpreter_manifest(r#","language_id":"lua","supports_libraries":["*"]"#);
        assert!(validate_manifest(&only_wildcard).is_ok());
    }

    #[test]
    fn validate_manifest_refuses_an_empty_supports_libraries_entry() {
        let m = interpreter_manifest(r#","language_id":"lua","supports_libraries":[""]"#);
        assert!(matches!(
            validate_manifest(&m),
            Err(LoadError::InvalidSupportsLibraries { .. })
        ));
    }

    #[test]
    fn validate_manifest_accepts_an_interpreter_claiming_extensions() {
        let m = interpreter_manifest(r#","language_id":"ts","extensions":["ts","mts"]"#);
        assert!(validate_manifest(&m).is_ok());
    }

    /// A project names its lexicons `.json`, and an extension is matched
    /// against a file name exactly, so anything but the conservative shape
    /// would be a claim no file could meet or one that steals lexicons.
    #[test]
    fn validate_manifest_refuses_an_extension_outside_the_allowed_shape() {
        for bad in [
            r#"[".lua"]"#,
            r#"["Lua"]"#,
            r#"[""]"#,
            r#"["json"]"#,
            r#"["lua","lua"]"#,
            r#"["a-b"]"#,
        ] {
            let m = interpreter_manifest(&format!(r#","language_id":"lua","extensions":{bad}"#));
            let err = validate_manifest(&m).unwrap_err();
            assert!(
                matches!(err, LoadError::InvalidExtensions { .. }),
                "{bad}: {err}"
            );
            assert!(err.to_string().contains("extension"), "{bad}: {err}");
        }
    }

    /// A manifest written before `extensions` existed still claims the one
    /// extension it named, and the same shape rules apply to it.
    #[test]
    fn an_interpreter_without_extensions_claims_its_file_extension() {
        let loaded = |m: PluginManifest| LoadedPlugin {
            info: m.clone().into(),
            source: PluginSource::File { path: "x".into() },
            wasm_bytes: vec![],
            manifest: Some(m),
        };
        let legacy = interpreter_manifest(r#","language_id":"lua","file_extension":"lua""#);
        assert!(validate_manifest(&legacy).is_ok());
        assert_eq!(loaded(legacy).extensions(), vec!["lua"]);

        let both = interpreter_manifest(
            r#","language_id":"lua","file_extension":"lua","extensions":["lua","luau"]"#,
        );
        assert_eq!(loaded(both).extensions(), vec!["lua", "luau"]);

        let bad_legacy = interpreter_manifest(r#","language_id":"lua","file_extension":".lua""#);
        assert!(matches!(
            validate_manifest(&bad_legacy),
            Err(LoadError::InvalidExtensions { .. })
        ));

        let library = manifest(
            r#"{"id":"http","name":"HTTP","version":"1.0.0","api_version":"2",
                "plugin_type":"library","capabilities":[],"extensions":["lua"]}"#,
        );
        assert!(loaded(library).extensions().is_empty());
    }

    #[tokio::test]
    async fn interpreter_echo_fixture_claims_its_extension() {
        let Some(dir) = built_fixture("interpreter_echo", "wasm32-unknown-unknown") else {
            return;
        };
        let plugin = load_from_file(&dir).await.expect("the echo should load");
        assert_eq!(plugin.extensions(), vec!["echo"]);
    }

    #[test]
    fn validate_manifest_rejects_dependencies_on_interpreters() {
        let m = interpreter_manifest(r#","language_id":"lua","dependencies":[{"id":"http"}]"#);
        let err = validate_manifest(&m).unwrap_err();
        assert!(matches!(err, LoadError::InvalidDependency(_)), "{err}");
        assert!(err.to_string().contains("interpreter"), "{err}");
    }

    /// The interpreter arm is the only thing that changed: a library and an
    /// auth manifest are still accepted with no `language_id` at all.
    #[test]
    fn validate_manifest_leaves_library_and_auth_manifests_alone() {
        let library = manifest(
            r#"{"id":"http","name":"HTTP","version":"1.0.0","api_version":"2",
                "plugin_type":"library","capabilities":[]}"#,
        );
        assert!(validate_manifest(&library).is_ok());
        assert!(library.language_id.is_none());

        let auth = manifest(r#"{"id":"steam","name":"Steam","version":"1.0.0","api_version":"2"}"#);
        assert!(validate_manifest(&auth).is_ok());
    }

    #[tokio::test]
    async fn interpreter_echo_fixture_loads_with_its_language_id() {
        let Some(dir) = built_fixture("interpreter_echo", "wasm32-unknown-unknown") else {
            return;
        };
        let plugin = load_from_file(&dir).await.expect("the echo should load");
        assert_eq!(plugin.language_id(), Some("echo"));
        assert_eq!(plugin.supports_libraries(), ["*".to_string()]);
    }

    /// A library's manifest carries the defaulted wildcard, because serde
    /// cannot see `plugin_type`; the accessor is what refuses to read it as a
    /// declaration.
    #[test]
    fn only_an_interpreter_reports_the_libraries_it_supports() {
        let loaded = |m: PluginManifest| LoadedPlugin {
            info: m.clone().into(),
            source: PluginSource::File { path: "x".into() },
            wasm_bytes: vec![],
            manifest: Some(m),
        };

        let interpreter = interpreter_manifest(r#","language_id":"lua""#);
        assert_eq!(interpreter.supports_libraries, vec!["*".to_string()]);
        assert_eq!(loaded(interpreter).supports_libraries(), ["*".to_string()]);

        let library = manifest(
            r#"{"id":"http","name":"HTTP","version":"1.0.0","api_version":"2",
                "plugin_type":"library","capabilities":[]}"#,
        );
        assert_eq!(library.supports_libraries, vec!["*".to_string()]);
        assert!(loaded(library).supports_libraries().is_empty());
    }

    #[test]
    fn internal_prefix_without_dot_is_allowed() {
        let manifest: PluginManifest = serde_json::from_value(serde_json::json!({
            "id": "internals", "name": "I", "version": "1.0.0", "api_version": "2",
            "plugin_type": "library", "namespace": "internals", "capabilities": [],
        }))
        .unwrap();
        assert!(validate_manifest(&manifest).is_ok());
    }
}

/// A registry serving one release by CID, for tests of installs from it.
#[cfg(test)]
pub(crate) mod registry_fixture {
    use crate::plugin::RegistryInstall;
    use wiremock::matchers::{method, path, query_param};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    pub const GET_ARTIFACT: &str = "/xrpc/at.happyproto.registry.getArtifact";

    pub fn manifest_bytes(id: &str) -> Vec<u8> {
        serde_json::to_vec(&serde_json::json!({
            "id": id, "name": id, "version": "1.2.0", "api_version": "2",
            "plugin_type": "library", "capabilities": [],
        }))
        .unwrap()
    }

    pub fn wasm_bytes() -> Vec<u8> {
        wat::parse_str("(module)").unwrap()
    }

    pub fn cid_of(bytes: &[u8]) -> String {
        crate::cid_verify::raw_cid(bytes).unwrap().to_string()
    }

    /// Serve `bytes` as the artifact `cid` names.
    pub async fn serve(server: &MockServer, cid: &str, bytes: Vec<u8>) {
        Mock::given(method("GET"))
            .and(path(GET_ARTIFACT))
            .and(query_param("cid", cid))
            .respond_with(ResponseTemplate::new(200).set_body_bytes(bytes))
            .mount(server)
            .await;
    }

    /// The install a registry would describe for `id` at 1.2.0, its CIDs
    /// those of the fixture's own manifest and module. Nothing is served.
    pub fn install_for(server: &MockServer, id: &str) -> RegistryInstall {
        let source = crate::plugin::registry_source::RegistrySource {
            base_url: server.uri(),
            limit: 100,
        };
        let manifest_blob_cid = cid_of(&manifest_bytes(id));
        let package_cid = cid_of(&wasm_bytes());
        RegistryInstall {
            did: "did:plc:publisher".into(),
            name: id.into(),
            channel: Some("latest".into()),
            version: "1.2.0".into(),
            version_uri: Some(format!(
                "at://did:plc:publisher/software.release.version/{id}.1.2.0"
            )),
            manifest_cid: Some("bafyreimanifestrecord".into()),
            manifest_url: source.artifact_url(&manifest_blob_cid),
            manifest_blob_cid,
            package_url: source.artifact_url(&package_cid),
            package_cid,
        }
    }

    /// `install_for`, with both artifacts served as their CIDs name them.
    pub async fn serve_release(server: &MockServer, id: &str) -> RegistryInstall {
        let install = install_for(server, id);
        serve(server, &install.manifest_blob_cid, manifest_bytes(id)).await;
        serve(server, &install.package_cid, wasm_bytes()).await;
        install
    }
}

#[cfg(test)]
mod registry_tests {
    use super::registry_fixture::*;
    use super::*;
    use wiremock::MockServer;

    /// An artifact past the contract's size is refused before it is hashed:
    /// 1 MiB for a manifest, 16 MiB for a module.
    #[tokio::test]
    async fn an_oversized_artifact_is_refused() {
        let server = MockServer::start().await;
        let install = install_for(&server, "p");
        serve(
            &server,
            &install.manifest_blob_cid,
            vec![b' '; MAX_MANIFEST_BYTES + 1],
        )
        .await;
        let err = fetch_registry_artifacts(
            &reqwest::Client::new(),
            &ArtifactSources::default(),
            &install,
        )
        .await
        .unwrap_err();
        assert!(
            matches!(err, LoadError::TooLarge { what: "manifest", limit } if limit == MAX_MANIFEST_BYTES),
            "{err:?}"
        );

        let server = MockServer::start().await;
        let install = install_for(&server, "p");
        serve(&server, &install.manifest_blob_cid, manifest_bytes("p")).await;
        serve(
            &server,
            &install.package_cid,
            vec![0; MAX_PACKAGE_BYTES + 1],
        )
        .await;
        let err = fetch_registry_artifacts(
            &reqwest::Client::new(),
            &ArtifactSources::default(),
            &install,
        )
        .await
        .unwrap_err();
        assert!(
            matches!(err, LoadError::TooLarge { what: "module", limit } if limit == MAX_PACKAGE_BYTES),
            "{err:?}"
        );
    }

    #[tokio::test]
    async fn registry_artifacts_whose_bytes_match_their_cids_load() {
        let server = MockServer::start().await;
        let install = serve_release(&server, "p").await;

        let preview = fetch_registry_artifacts(
            &reqwest::Client::new(),
            &ArtifactSources::default(),
            &install,
        )
        .await
        .unwrap();
        assert_eq!(preview.manifest.id, "p");
        assert_eq!(preview.manifest_url, install.manifest_url);
        assert_eq!(preview.wasm_url, install.package_url);
        assert_eq!(preview.wasm_bytes.as_deref(), Some(&wasm_bytes()[..]));

        // Loading takes the bytes already verified rather than fetching
        // again, and records where they came from.
        let plugin = load_from_manifest(&reqwest::Client::new(), &preview, None)
            .await
            .unwrap();
        assert_eq!(plugin.wasm_bytes, wasm_bytes());
        match &plugin.source {
            PluginSource::Url { url, registry, .. } => {
                assert_eq!(url, &install.package_url);
                assert_eq!(registry.as_deref(), Some(&install));
            }
            other => panic!("expected a url source, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn manifest_bytes_that_do_not_match_their_cid_are_refused_naming_both() {
        let server = MockServer::start().await;
        let install = install_for(&server, "p");
        let tampered = manifest_bytes("q");
        serve(&server, &install.manifest_blob_cid, tampered.clone()).await;
        serve(&server, &install.package_cid, wasm_bytes()).await;

        let err = fetch_registry_artifacts(
            &reqwest::Client::new(),
            &ArtifactSources::default(),
            &install,
        )
        .await
        .unwrap_err();
        let actual = cid_of(&tampered);
        match &err {
            LoadError::CidMismatch {
                what,
                expected,
                actual: got,
                ..
            } => {
                assert_eq!(*what, "manifest");
                assert_eq!(expected, &install.manifest_blob_cid);
                assert_eq!(got, &actual);
            }
            other => panic!("expected a cid mismatch, got {other:?}"),
        }
        let message = err.to_string();
        assert!(message.contains(&install.manifest_blob_cid), "{message}");
        assert!(message.contains(&actual), "{message}");
    }

    #[tokio::test]
    async fn module_bytes_that_do_not_match_their_cid_are_refused_naming_both() {
        let server = MockServer::start().await;
        let install = install_for(&server, "p");
        let tampered = wat::parse_str(r#"(module (func (export "x")))"#).unwrap();
        serve(&server, &install.manifest_blob_cid, manifest_bytes("p")).await;
        serve(&server, &install.package_cid, tampered.clone()).await;

        let err = fetch_registry_artifacts(
            &reqwest::Client::new(),
            &ArtifactSources::default(),
            &install,
        )
        .await
        .unwrap_err();
        let actual = cid_of(&tampered);
        assert!(
            matches!(
                &err,
                LoadError::CidMismatch { what: "module", from: "the registry", expected, actual: got }
                    if expected == &install.package_cid && got == &actual
            ),
            "{err:?}"
        );
        let message = err.to_string();
        assert!(message.contains(&install.package_cid), "{message}");
        assert!(message.contains(&actual), "{message}");
    }

    #[test]
    fn bytes_that_cannot_be_hashed_never_match_a_cid() {
        for expected in ["", "bafkreianything"] {
            let err = check_cid("module", "the registry", expected, None).unwrap_err();
            assert!(
                matches!(&err, LoadError::CidMismatch { what: "module", .. }),
                "{err:?}"
            );
        }
        assert!(check_cid("module", "the registry", "bafy", Some("bafy".into())).is_ok());
    }

    #[tokio::test]
    async fn an_empty_expected_cid_is_refused_without_fetching() {
        let server = MockServer::start().await;
        // Nothing is mounted, and the manifest is fetched first, so its CID
        // is the one emptied.
        let mut install = install_for(&server, "p");
        install.manifest_blob_cid = String::new();

        let err = fetch_registry_artifacts(
            &reqwest::Client::new(),
            &ArtifactSources::default(),
            &install,
        )
        .await
        .unwrap_err();
        assert!(
            matches!(&err, LoadError::CidMismatch { what: "manifest", expected, .. } if expected.is_empty()),
            "{err:?}"
        );
        assert!(
            server.received_requests().await.unwrap().is_empty(),
            "the registry should not have been asked for the artifact"
        );
    }

    mod fallback {
        use super::super::registry_fixture::*;
        use super::super::*;
        use crate::plugin::artifacts::{ArtifactCache, DEFAULT_CACHE_MAX_BYTES};
        use crate::plugin::publisher::fixture as publisher;
        use wiremock::MockServer;

        fn sources(plc: &MockServer, cache: Option<ArtifactCache>) -> ArtifactSources {
            ArtifactSources {
                plc_url: Some(plc.uri()),
                cache,
            }
        }

        /// The fixture's install, published by the publisher fixture's DID.
        fn install(registry: &MockServer) -> RegistryInstall {
            RegistryInstall {
                did: publisher::DID.into(),
                ..install_for(registry, "p")
            }
        }

        async fn publish_blobs(pds: &MockServer, install: &RegistryInstall) {
            publisher::blob(pds, &install.manifest_blob_cid, manifest_bytes("p")).await;
            publisher::blob(pds, &install.package_cid, wasm_bytes()).await;
        }

        #[tokio::test]
        async fn a_registry_that_is_down_falls_back_to_the_publishers_pds() {
            let registry = MockServer::start().await;
            let pds = publisher::start().await;
            let install = install(&registry);
            publish_blobs(&pds, &install).await;

            let preview =
                fetch_registry_artifacts(&reqwest::Client::new(), &sources(&pds, None), &install)
                    .await
                    .unwrap();
            assert_eq!(preview.manifest.id, "p");
            assert_eq!(preview.wasm_bytes.as_deref(), Some(&wasm_bytes()[..]));
            // The install still names the registry, which may be back next time.
            assert_eq!(preview.wasm_url, install.package_url);
        }

        #[tokio::test]
        async fn bytes_from_the_pds_that_do_not_match_their_cid_are_refused() {
            let registry = MockServer::start().await;
            let pds = publisher::start().await;
            let install = install(&registry);
            publisher::blob(&pds, &install.manifest_blob_cid, manifest_bytes("q")).await;

            let err =
                fetch_registry_artifacts(&reqwest::Client::new(), &sources(&pds, None), &install)
                    .await
                    .unwrap_err();
            assert!(
                matches!(
                    &err,
                    LoadError::CidMismatch {
                        what: "manifest",
                        from: "the publisher's PDS",
                        ..
                    }
                ),
                "{err:?}"
            );
        }

        #[tokio::test]
        async fn a_mismatch_from_both_sources_is_refused() {
            let registry = MockServer::start().await;
            let pds = publisher::start().await;
            let install = install(&registry);
            serve(&registry, &install.manifest_blob_cid, manifest_bytes("q")).await;
            publisher::blob(&pds, &install.manifest_blob_cid, manifest_bytes("r")).await;

            let err =
                fetch_registry_artifacts(&reqwest::Client::new(), &sources(&pds, None), &install)
                    .await
                    .unwrap_err();
            assert!(
                matches!(
                    &err,
                    LoadError::CidMismatch {
                        what: "manifest",
                        ..
                    }
                ),
                "{err:?}"
            );
        }

        #[tokio::test]
        async fn a_registry_mismatch_with_the_pds_unreachable_is_reported_as_the_mismatch() {
            let registry = MockServer::start().await;
            let pds = publisher::start().await;
            let install = install(&registry);
            serve(&registry, &install.manifest_blob_cid, manifest_bytes("q")).await;

            let err =
                fetch_registry_artifacts(&reqwest::Client::new(), &sources(&pds, None), &install)
                    .await
                    .unwrap_err();
            assert!(
                matches!(
                    &err,
                    LoadError::CidMismatch {
                        from: "the registry",
                        ..
                    }
                ),
                "{err:?}"
            );
        }

        #[tokio::test]
        async fn bytes_the_registry_mismatched_are_taken_from_the_pds() {
            let registry = MockServer::start().await;
            let pds = publisher::start().await;
            let install = install(&registry);
            serve(&registry, &install.manifest_blob_cid, manifest_bytes("q")).await;
            serve(&registry, &install.package_cid, wasm_bytes()).await;
            publisher::blob(&pds, &install.manifest_blob_cid, manifest_bytes("p")).await;

            let preview =
                fetch_registry_artifacts(&reqwest::Client::new(), &sources(&pds, None), &install)
                    .await
                    .unwrap();
            assert_eq!(preview.manifest.id, "p");
        }

        #[tokio::test]
        async fn a_cached_release_loads_without_the_network() {
            let dir = tempfile::tempdir().unwrap();
            let cache = || {
                Some(ArtifactCache::new(
                    dir.path().to_path_buf(),
                    DEFAULT_CACHE_MAX_BYTES,
                ))
            };
            let registry = MockServer::start().await;
            let pds = publisher::start().await;
            let install = install(&registry);
            serve(&registry, &install.manifest_blob_cid, manifest_bytes("p")).await;
            serve(&registry, &install.package_cid, wasm_bytes()).await;
            fetch_registry_artifacts(&reqwest::Client::new(), &sources(&pds, cache()), &install)
                .await
                .unwrap();

            let offline = MockServer::start().await;
            let install = RegistryInstall {
                did: publisher::DID.into(),
                ..install_for(&offline, "p")
            };
            let preview = fetch_registry_artifacts(
                &reqwest::Client::new(),
                &sources(&offline, cache()),
                &install,
            )
            .await
            .unwrap();
            assert_eq!(preview.wasm_bytes.as_deref(), Some(&wasm_bytes()[..]));
            assert!(
                offline.received_requests().await.unwrap().is_empty(),
                "a cache hit should not touch the network"
            );
        }

        #[tokio::test]
        async fn without_a_fallback_the_registry_error_stands() {
            let registry = MockServer::start().await;
            let install = install(&registry);
            let err = fetch_registry_artifacts(
                &reqwest::Client::new(),
                &ArtifactSources::default(),
                &install,
            )
            .await
            .unwrap_err();
            assert!(matches!(err, LoadError::Download(_)), "{err:?}");
        }
    }

    #[tokio::test]
    async fn a_registry_that_cannot_serve_an_artifact_fails_the_fetch() {
        let server = MockServer::start().await;
        let install = install_for(&server, "p");
        serve(&server, &install.manifest_blob_cid, manifest_bytes("p")).await;

        let err = fetch_registry_artifacts(
            &reqwest::Client::new(),
            &ArtifactSources::default(),
            &install,
        )
        .await
        .unwrap_err();
        assert!(matches!(err, LoadError::Download(_)), "{err:?}");
    }
}
