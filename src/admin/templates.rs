//! `/admin/templates`: a template installed into, upgraded in, and removed
//! from the deployed project, from a package URL. Each is one revision of the
//! project with origin `template`; required plugins are installed through
//! the plugin install first, with their own consent.

use std::collections::{BTreeMap, BTreeSet};

use axum::Json;
use axum::extract::{Path, Query, State};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use crate::AppState;
use crate::catalog::LexiconHolder;
use crate::config::project::{
    InstalledTemplate, PROJECT_FILE, ProjectConfig, parse_project_config,
};
use crate::error::AppError;
use crate::event_log::{EventLog, Severity, log_event};
use crate::lexicon::compat;
use crate::plugin::consent::{Accepted, PreviewDigest};
use crate::plugin::publisher::Pick;
use crate::plugin::registry_source::LATEST;
use crate::project::deploy::changes::Changes;
use crate::project::deploy::drift::Files;
use crate::project::deploy::edit::EditError;
use crate::project::deploy::{Problem, template as revision};
use crate::template::imports::RewrittenImports;
use crate::template::manifest::{RequiredKind, Requirement, Variable};
use crate::template::merge::{
    self, Breaking, Conflict, ConflictReason, FileChange, Markers, Occupied, Options, Others, Plan,
    Resolution, Source,
};
use crate::template::package::{self, Package};
use crate::template::{local, registry, store};

use super::auth::UserAuth;
use super::permissions::Permission;
use super::plugins::{self, Consent, Install, Installed};
use super::types::{PluginPreviewResponse, RegistryProjectRef};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct PreviewBody {
    #[serde(default)]
    url: Option<String>,
    #[serde(default)]
    sha256: Option<String>,
    #[serde(default)]
    registry: Option<RegistryProjectRef>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct InstallBody {
    #[serde(default)]
    url: Option<String>,
    #[serde(default)]
    sha256: Option<String>,
    #[serde(default)]
    registry: Option<RegistryProjectRef>,
    preview_digest: TemplateDigest,
    /// Consent for each plugin the preview would install, by requirement.
    #[serde(default)]
    plugins: BTreeMap<String, PluginConsent>,
    #[serde(default)]
    variables: BTreeMap<String, String>,
    #[serde(default)]
    backfill: BTreeMap<String, bool>,
    #[serde(default)]
    resolutions: BTreeMap<String, Resolution>,
    /// Confirms an upgrade whose lexicon changes break stored records.
    #[serde(default)]
    accept_breaking: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct PluginConsent {
    preview_digest: PreviewDigest,
    #[serde(flatten)]
    accepted: Accepted,
}

#[derive(Deserialize, Default)]
#[serde(deny_unknown_fields)]
pub(super) struct RemoveQuery {
    #[serde(default)]
    dry_run: bool,
}

#[derive(Deserialize, Default)]
#[serde(deny_unknown_fields)]
pub(super) struct RemoveBody {
    #[serde(default)]
    resolutions: BTreeMap<String, Resolution>,
    /// Keep every file, as detached project files.
    #[serde(default)]
    keep_files: bool,
    /// The template's variables to delete.
    #[serde(default)]
    variables: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(transparent)]
pub(super) struct TemplateDigest(String);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
enum Step {
    Install,
    Upgrade,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
enum PluginStatus {
    Satisfied,
    Install,
    Update,
}

#[derive(Serialize)]
struct PluginPlan {
    kind: RequiredKind,
    name: String,
    did: String,
    requirement: String,
    status: PluginStatus,
    #[serde(skip_serializing_if = "Option::is_none")]
    plugin_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    installed_version: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    preview: Option<PluginPreviewResponse>,
}

#[derive(Serialize)]
struct BreakingChange {
    #[serde(flatten)]
    breaking: Breaking,
    records: i64,
}

#[derive(Serialize)]
struct VariablePlan {
    name: String,
    description: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    default: Option<String>,
    required: bool,
    set: bool,
}

#[derive(Serialize)]
struct BackfillChoice {
    nsid: String,
    default: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    note: Option<String>,
}

#[derive(Serialize, Default)]
struct Build {
    /// Not built yet: the plugins its files need aren't installed.
    deferred: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    changes: Option<Changes>,
    backfills: Vec<String>,
    warnings: Vec<Problem>,
    problems: Vec<Problem>,
}

#[derive(Serialize)]
pub(super) struct TemplatePreview {
    id: String,
    name: String,
    version: String,
    sha256: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    url: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    registry: Option<RegistryVersion>,
    happyview: String,
    step: Step,
    #[serde(skip_serializing_if = "Option::is_none")]
    installed_version: Option<String>,
    plugins: Vec<PluginPlan>,
    files: Vec<FileChange>,
    conflicts: Vec<Conflict>,
    breaking: Vec<BreakingChange>,
    network_lexicons_added: Vec<String>,
    network_lexicons_removed: Vec<String>,
    /// `happyview.toml` settings that keep the operator's value over the
    /// template's.
    settings_kept: Vec<String>,
    /// The template files whose `@/` imports were made relative, since the
    /// project doesn't map `@/`.
    imports_rewritten: Vec<RewrittenImports>,
    /// For an upgrade from another source than the installed one, that
    /// source: its URL, or `<did>/<name>` for a registry install.
    #[serde(skip_serializing_if = "Option::is_none")]
    source_changed_from: Option<String>,
    /// Installed templates whose package couldn't be read, so files shared
    /// with them can't be told apart.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    unreadable_templates: Vec<String>,
    backfill: Vec<BackfillChoice>,
    build: Build,
    variables: Vec<VariablePlan>,
    client_scopes: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    readme: Option<String>,
    preview_digest: TemplateDigest,
}

/// The registry version a package was resolved to.
#[derive(Debug, Clone, Serialize)]
struct RegistryVersion {
    did: String,
    name: String,
    version: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    channel: Option<String>,
    version_uri: String,
    /// The package blob's CID, which the fetched bytes matched.
    cid: String,
}

#[derive(Serialize)]
pub(super) struct InstalledSummary {
    id: String,
    version: String,
    sha256: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    url: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    did: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    channel: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    cid: Option<String>,
    detached: Vec<String>,
}

/// The deployed project's files and `happyview.toml`.
struct Project {
    files: Files,
    config: ProjectConfig,
}

async fn project(state: &AppState) -> Result<Project, AppError> {
    let files = revision::current_files(state).await?;
    let config = config_of(&files)?;
    Ok(Project { files, config })
}

fn config_of(files: &Files) -> Result<ProjectConfig, AppError> {
    match files.get(PROJECT_FILE) {
        None => Ok(ProjectConfig::default()),
        Some(bytes) => parse_project_config(
            &String::from_utf8_lossy(bytes),
            std::path::Path::new(PROJECT_FILE),
        )
        .map_err(|e| AppError::Internal(format!("the deployed happyview.toml can't be read: {e}"))),
    }
}

fn refuse_from_file(state: &AppState) -> Result<(), AppError> {
    match &state.config.project_root {
        Some(root) => Err(EditError::FromFile(root.clone()).into()),
        None => Ok(()),
    }
}

fn describe(problems: &[crate::project::Diagnostic]) -> String {
    problems
        .iter()
        .map(|d| d.to_string())
        .collect::<Vec<_>>()
        .join("; ")
}

async fn fetch(state: &AppState, url: &str, sha256: Option<&str>) -> Result<Package, AppError> {
    let bytes = local::fetch(&state.http, url, sha256)
        .await
        .map_err(AppError::BadRequest)?;
    package::read_archive(&bytes).map_err(|p| {
        AppError::BadRequest(format!("{url} is not a valid template: {}", describe(&p)))
    })
}

/// The installed package `entry` names: stored here, or fetched again.
async fn base(state: &AppState, id: &str, entry: &InstalledTemplate) -> Result<Package, AppError> {
    let stored = store::get(&state.db, state.db_backend, &entry.sha256)
        .await
        .map_err(|e| AppError::Internal(format!("could not read the template package: {e}")))?;
    let package = match (stored, &entry.url, &entry.cid) {
        (Some(bytes), _, _) => package::read_archive(&bytes).map_err(|p| {
            AppError::Internal(format!(
                "the stored package of '{id}' can't be read: {}",
                describe(&p)
            ))
        })?,
        (None, Some(url), _) => fetch(state, url, Some(&entry.sha256)).await?,
        (None, None, Some(cid)) => {
            let bytes = registry::fetch_package(&state.http, plugins::registry_source(state)?, cid)
                .await
                .map_err(|e| {
                    AppError::BadGateway(format!("the installed package of '{id}': {e}"))
                })?;
            package::read_archive(&bytes).map_err(|p| {
                AppError::Internal(format!(
                    "the installed package of '{id}' can't be read: {}",
                    describe(&p)
                ))
            })?
        }
        (None, None, None) => {
            return Err(AppError::Conflict(format!(
                "the installed package of '{id}' ({}) isn't stored here and names no URL or CID to fetch it from",
                entry.sha256
            )));
        }
    };
    if package.id() != id {
        return Err(AppError::Conflict(format!(
            "the installed package of '{id}' is '{}'",
            package.id()
        )));
    }
    Ok(package)
}

async fn others(state: &AppState, config: &ProjectConfig, except: &str) -> Others {
    let mut out = Others::default();
    for (id, entry) in config.templates.iter().filter(|(id, _)| *id != except) {
        match base(state, id, entry).await {
            Ok(package) => out.add(id, entry, &package),
            Err(e) => {
                tracing::warn!(template = %id, error = %e, "could not read an installed template");
                out.add_unreadable(id, entry);
            }
        }
    }
    out
}

/// Lexicon paths the instance holds outside the project (ch. 6.1).
fn occupied_lexicons(
    state: &AppState,
    project: &Files,
    package: &Package,
) -> BTreeMap<String, Occupied> {
    let mut out = BTreeMap::new();
    for (path, bytes) in &package.files {
        if project.contains_key(path) {
            continue;
        }
        let Some(nsid) = package::lexicon_id(path) else {
            continue;
        };
        let theirs: Option<Value> = serde_json::from_slice(bytes).ok();
        let occupied = match state.lexicons.holder(&nsid) {
            Some(LexiconHolder::Manual) => Occupied {
                reason: ConflictReason::ManualLexicon,
                changes: match (state.lexicons.stored_json(&nsid), &theirs) {
                    (Some(ours), Some(theirs)) => compat::changes(&ours, theirs),
                    _ => Vec::new(),
                },
                choices: vec![Resolution::Keep, Resolution::Replace],
            },
            Some(LexiconHolder::Network) => Occupied {
                reason: ConflictReason::NetworkLexicon,
                changes: Vec::new(),
                choices: vec![Resolution::Keep],
            },
            _ => continue,
        };
        out.insert(path.clone(), occupied);
    }
    out
}

/// Refuses a lexicon file the revision writes that an installed plugin
/// relying on the copy served now couldn't use (ch. 6.1).
async fn refuse_breaking_claims(
    state: &AppState,
    before: &Files,
    after: &Files,
) -> Result<(), AppError> {
    for (path, bytes) in after {
        if before.get(path) == Some(bytes) {
            continue;
        }
        let Some(nsid) = package::lexicon_id(path) else {
            continue;
        };
        let Ok(next) = serde_json::from_slice::<Value>(bytes) else {
            continue;
        };
        let claims = crate::plugin::claims::claims(state, &nsid).await?;
        if claims.is_empty() {
            continue;
        }
        let current = state.lexicons.held_document(&nsid);
        let network = state.lexicons.holder(&nsid) == Some(LexiconHolder::Network);
        let broken = crate::plugin::claims::broken_by(
            &claims,
            current.as_ref().map(|c| (c, network)),
            &next,
            false,
        );
        crate::plugin::claims::refuse(&nsid, broken)?;
    }
    Ok(())
}

/// Script paths whose trigger has a dashboard script (ch. 6.3), found by
/// building `candidate`.
async fn occupied_scripts(
    state: &AppState,
    project: &Files,
    package: &Package,
    candidate: &Files,
) -> Result<BTreeMap<String, Occupied>, AppError> {
    let Ok(built) = revision::dry_run(state, candidate).await else {
        return Ok(BTreeMap::new());
    };
    let mut out = BTreeMap::new();
    for (path, trigger) in built.scripts {
        if project.contains_key(&path) || !package.files.contains_key(&path) {
            continue;
        }
        let manual = state
            .scripts
            .get_manual(&trigger)
            .await
            .map_err(|e| AppError::Internal(format!("could not read scripts: {e}")))?;
        if manual.is_some() {
            out.insert(
                path,
                Occupied {
                    reason: ConflictReason::ManualScript,
                    changes: Vec::new(),
                    choices: vec![Resolution::Keep, Resolution::Replace],
                },
            );
        }
    }
    Ok(out)
}

fn merge_error(e: merge::MergeError) -> AppError {
    match e {
        merge::MergeError::BadResolution { .. } => AppError::BadRequest(e.to_string()),
        merge::MergeError::ProjectToml(_) => AppError::Internal(e.to_string()),
        _ => AppError::Conflict(e.to_string()),
    }
}

/// Everything an install or upgrade would do, worked out against the
/// deployed project as it is now.
struct Planned {
    package: Package,
    source: Source,
    registry: Option<RegistryVersion>,
    step: Step,
    installed: Option<InstalledTemplate>,
    base: Option<Package>,
    others: Others,
    occupied: BTreeMap<String, Occupied>,
    plan: Plan,
    plugins: Vec<PluginPlan>,
}

fn source(url: &str) -> Source {
    Source {
        url: Some(url.to_string()),
        ..Source::default()
    }
}

/// Where a package comes from: a URL, or a registry project.
pub(super) enum Origin<'a> {
    Url {
        url: &'a str,
        sha256: Option<&'a str>,
    },
    Registry(&'a RegistryProjectRef),
}

fn origin<'a>(
    url: &'a Option<String>,
    sha256: &'a Option<String>,
    registry: &'a Option<RegistryProjectRef>,
) -> Result<Origin<'a>, AppError> {
    match (url, registry) {
        (Some(url), None) => Ok(Origin::Url {
            url,
            sha256: sha256.as_deref(),
        }),
        (None, Some(_)) if sha256.is_some() => Err(AppError::BadRequest(
            "a registry template is checked by its CID; send sha256 only with url".into(),
        )),
        (None, Some(project)) => Ok(Origin::Registry(project)),
        _ => Err(AppError::BadRequest(
            "name a template by its url or by its registry project, one of the two".into(),
        )),
    }
}

/// Where an installed template or a package came from, as one string: its
/// URL, or `<did>/<name>` for a registry install.
fn described(url: Option<&str>, did: Option<&str>, name: Option<&str>) -> Option<String> {
    match (url, did, name) {
        (Some(url), _, _) => Some(url.to_string()),
        (None, Some(did), Some(name)) => Some(format!("{did}/{name}")),
        _ => None,
    }
}

/// A package, and where it came from.
struct Fetched {
    package: Package,
    source: Source,
    registry: Option<RegistryVersion>,
}

async fn fetch_origin(state: &AppState, origin: &Origin<'_>) -> Result<Fetched, AppError> {
    match origin {
        Origin::Url { url, sha256 } => Ok(Fetched {
            package: fetch(state, url, *sha256).await?,
            source: source(url),
            registry: None,
        }),
        Origin::Registry(project) => fetch_registry(state, project).await,
    }
}

/// The template version `project` names, its package fetched from the
/// registry and checked against the CID the version names. A version that
/// may not be installed is refused, as is a package for another template or
/// version.
async fn fetch_registry(
    state: &AppState,
    project: &RegistryProjectRef,
) -> Result<Fetched, AppError> {
    let selector = project.selector();
    plugins::check_selector(&selector)?;
    let source = plugins::registry_source(state)?;
    let (did, name) = (&project.did, &project.name);
    let pick = match &selector.version {
        Some(version) => Pick::Version(version.clone()),
        None => Pick::Channel(selector.channel.as_deref().unwrap_or(LATEST).to_string()),
    };
    let view = source
        .template_version(&state.http, did, name, &pick)
        .await
        .map_err(|e| AppError::BadGateway(e.to_string()))?
        .ok_or_else(|| {
            AppError::NotFound(match &pick {
                Pick::Version(version) => {
                    format!("{did} has published no version {version} of the template {name}")
                }
                Pick::Channel(channel) => {
                    format!("{did} has published no template {name} on the {channel} channel")
                }
            })
        })?;
    if &view.did != did || &view.name != name {
        return Err(AppError::BadGateway(format!(
            "the registry answered for {}'s {} when asked for {did}'s {name}",
            view.did, view.name
        )));
    }
    if let Some(expected) = &selector.expected_version
        && expected != &view.version
    {
        return Err(AppError::Conflict(format!(
            "{name} resolved to {} where {expected} was previewed; the channel moved, so \
             preview it again",
            view.version
        )));
    }
    if let Some(why) = plugins::not_installable_because(&view) {
        return Err(AppError::BadRequest(why));
    }
    let cid = view.artifact.package.cid().to_owned();
    let bytes = registry::fetch_package(&state.http, source, &cid)
        .await
        .map_err(|e| AppError::BadGateway(format!("{name} {}: {e}", view.version)))?;
    let package = package::read_archive(&bytes).map_err(|p| {
        AppError::BadRequest(format!(
            "{name} {} is not a valid template: {}",
            view.version,
            describe(&p)
        ))
    })?;
    if package.id() != name {
        return Err(AppError::BadRequest(format!(
            "{name} {}'s package is the template '{}', not '{name}'",
            view.version,
            package.id()
        )));
    }
    let packaged = package.manifest.template.version.to_string();
    if packaged != view.version {
        return Err(AppError::BadRequest(format!(
            "{name} {}'s package says it is version {packaged}",
            view.version
        )));
    }
    let channel = pick.channel();
    Ok(Fetched {
        package,
        source: Source {
            did: Some(view.did.clone()),
            name: Some(view.name.clone()),
            channel: channel.clone(),
            cid: Some(cid.clone()),
            url: None,
        },
        registry: Some(RegistryVersion {
            did: view.did,
            name: view.name,
            version: view.version,
            channel,
            version_uri: view.uri,
            cid,
        }),
    })
}

fn run_merge(
    project: &Files,
    planned_package: &Package,
    base: Option<&Package>,
    source: &Source,
    others: &Others,
    resolutions: &BTreeMap<String, Resolution>,
    occupied: &BTreeMap<String, Occupied>,
) -> Result<Plan, merge::MergeError> {
    let opts = Options {
        resolutions,
        markers: Markers::Refuse,
        occupied,
    };
    match base {
        None => merge::add(project, planned_package, source, others, &opts),
        Some(base) => merge::upgrade(project, base, planned_package, source, others, &opts),
    }
}

async fn plan(
    state: &AppState,
    project: &Project,
    fetched: Fetched,
    resolutions: &BTreeMap<String, Resolution>,
    may_backfill: bool,
) -> Result<Planned, AppError> {
    let Fetched {
        package,
        source,
        registry,
    } = fetched;
    crate::plugin::compat::check_here(Some(&package.manifest.template.happyview.to_string()))
        .map_err(|e| AppError::BadRequest(format!("this template {e}")))?;
    let id = package.id().to_string();
    let installed = project.config.templates.get(&id).cloned();
    let base = match &installed {
        Some(entry) => Some(base(state, &id, entry).await?),
        None => None,
    };
    let others = others(state, &project.config, &id).await;
    let mut occupied = occupied_lexicons(state, &project.files, &package);
    let mut plan = run_merge(
        &project.files,
        &package,
        base.as_ref(),
        &source,
        &others,
        resolutions,
        &occupied,
    )
    .map_err(merge_error)?;
    let scripts = occupied_scripts(state, &project.files, &package, &plan.files).await?;
    if !scripts.is_empty() {
        occupied.extend(scripts);
        plan = run_merge(
            &project.files,
            &package,
            base.as_ref(),
            &source,
            &others,
            resolutions,
            &occupied,
        )
        .map_err(merge_error)?;
    }
    refuse_breaking_claims(state, &project.files, &plan.files).await?;
    let plugins = plugin_plans(state, &package, may_backfill).await?;
    Ok(Planned {
        step: if base.is_some() {
            Step::Upgrade
        } else {
            Step::Install
        },
        package,
        source,
        registry,
        installed,
        base,
        others,
        occupied,
        plan,
        plugins,
    })
}

/// Each `[requires]` entry against the installed plugins (ch. 6.4).
async fn plugin_plans(
    state: &AppState,
    package: &Package,
    may_backfill: bool,
) -> Result<Vec<PluginPlan>, AppError> {
    let rows = plugins::installed_rows(state).await?;
    let mut out = Vec::new();
    for (kind, name, req) in package.manifest.requires.all() {
        let found = rows.iter().find(|(id, row)| {
            let from = row.registry_did.as_deref().or(row.publisher_did.as_deref());
            from == Some(req.did.as_str())
                && (row.registry_name.as_deref() == Some(name.as_str()) || *id == name)
        });
        let entry = |status, plugin_id: Option<String>, installed_version, preview| PluginPlan {
            kind,
            name: name.clone(),
            did: req.did.clone(),
            requirement: req.version.to_string(),
            status,
            plugin_id,
            installed_version,
            preview,
        };
        if let Some((id, _)) = found
            && let Some(loaded) = state.plugin_registry.get(id).await
        {
            let version = loaded.info.version.clone();
            let meets = semver::Version::parse(&version)
                .is_ok_and(|v| crate::plugin::compat::meets(&req.version, &v));
            let status = if meets {
                PluginStatus::Satisfied
            } else {
                PluginStatus::Update
            };
            out.push(entry(status, Some(id.clone()), Some(version), None));
            continue;
        }
        let preview = registry_preview(state, kind, name, req, may_backfill).await?;
        if let Some(loaded) = state.plugin_registry.get(&preview.id).await
            && rows
                .get(&preview.id)
                .and_then(|r| r.publisher_did.as_deref())
                .is_some_and(|did| did != req.did)
        {
            return Err(AppError::Conflict(format!(
                "'{}' {} is installed from another publisher, and this template needs it from {}",
                preview.id, loaded.info.version, req.did
            )));
        }
        out.push(entry(
            PluginStatus::Install,
            Some(preview.id.clone()),
            None,
            Some(preview),
        ));
    }
    Ok(out)
}

fn registry_ref(name: &str, req: &Requirement, version: Option<&str>) -> RegistryProjectRef {
    RegistryProjectRef {
        did: req.did.clone(),
        name: name.to_string(),
        channel: None,
        version: version.map(String::from),
        expected_version: version.map(String::from),
    }
}

async fn registry_preview(
    state: &AppState,
    kind: RequiredKind,
    name: &str,
    req: &Requirement,
    may_backfill: bool,
) -> Result<PluginPreviewResponse, AppError> {
    let reference = registry_ref(name, req, None);
    let preview = plugins::preview_of(state, plugins::Origin::Registry(&reference), may_backfill)
        .await
        .map_err(|e| {
            AppError::BadGateway(format!(
                "this template needs the plugin '{name}' from {}: {e}",
                req.did
            ))
        })?;
    let wanted = match kind {
        RequiredKind::Interpreter => "interpreter",
        RequiredKind::Library => "library",
    };
    if preview.plugin_type != wanted {
        return Err(AppError::BadRequest(format!(
            "this template needs '{name}' as an {wanted}, and it is a {}",
            preview.plugin_type
        )));
    }
    let meets = semver::Version::parse(&preview.version)
        .is_ok_and(|v| crate::plugin::compat::meets(&req.version, &v));
    if !meets {
        return Err(AppError::Conflict(format!(
            "this template needs '{name}' {}, and the newest release on its latest channel is {}",
            req.version, preview.version
        )));
    }
    Ok(preview)
}

fn backfill_choices(package: &Package) -> Vec<BackfillChoice> {
    let config = &package.fragment_config;
    let mut nsids: BTreeSet<String> = package.bundled_lexicons();
    nsids.extend(config.network_lexicons.include.iter().cloned());
    nsids
        .into_iter()
        .filter(|nsid| {
            package.manifest.backfill.contains_key(nsid)
                || config
                    .lexicons
                    .get(nsid)
                    .is_some_and(|l| l.backfill.is_some())
        })
        .map(|nsid| BackfillChoice {
            default: config
                .lexicons
                .get(&nsid)
                .and_then(|l| l.backfill)
                .unwrap_or(false),
            note: package.manifest.backfill.get(&nsid).map(|b| b.note.clone()),
            nsid,
        })
        .collect()
}

async fn variable_plans(
    state: &AppState,
    package: &Package,
) -> Result<Vec<VariablePlan>, AppError> {
    let mut out = Vec::new();
    for (name, v) in &package.manifest.variables {
        out.push(VariablePlan {
            name: name.clone(),
            description: v.description.clone(),
            default: v.default.clone(),
            required: v.required,
            set: super::script_variables::is_set(state, name).await?,
        });
    }
    Ok(out)
}

async fn breaking(state: &AppState, plan: &Plan) -> Vec<BreakingChange> {
    let mut out = Vec::new();
    for b in &plan.breaking {
        let records = state.records.count_collection(&b.nsid).await.unwrap_or(0);
        out.push(BreakingChange {
            breaking: b.clone(),
            records,
        });
    }
    out
}

fn digest(preview: &TemplatePreview) -> TemplateDigest {
    let mut value = serde_json::to_value(preview).unwrap_or_default();
    if let Some(map) = value.as_object_mut() {
        map.remove("preview_digest");
    }
    TemplateDigest(hex::encode(Sha256::digest(value.to_string().as_bytes())))
}

async fn preview_for(
    state: &AppState,
    project: &Project,
    origin: &Origin<'_>,
    resolutions: &BTreeMap<String, Resolution>,
    may_backfill: bool,
) -> Result<(Planned, TemplatePreview), AppError> {
    let fetched = fetch_origin(state, origin).await?;
    let planned = plan(state, project, fetched, resolutions, may_backfill).await?;
    let build = if planned
        .plugins
        .iter()
        .any(|p| p.status != PluginStatus::Satisfied)
    {
        Build {
            deferred: true,
            ..Build::default()
        }
    } else {
        match revision::dry_run(state, &planned.plan.files).await {
            Ok(built) => Build {
                deferred: false,
                changes: Some(built.changes),
                backfills: built.backfills,
                warnings: built.warnings,
                problems: Vec::new(),
            },
            Err(found) => Build {
                problems: crate::project::deploy::problems(&found),
                ..Build::default()
            },
        }
    };
    let package = &planned.package;
    let mut preview = TemplatePreview {
        id: package.id().to_string(),
        name: package.manifest.template.name.clone(),
        version: package.manifest.template.version.to_string(),
        sha256: package.sha256.clone(),
        url: planned.source.url.clone(),
        registry: planned.registry.clone(),
        happyview: package.manifest.template.happyview.to_string(),
        step: planned.step,
        installed_version: planned.installed.as_ref().map(|e| e.version.clone()),
        plugins: Vec::new(),
        files: planned.plan.changes.clone(),
        conflicts: planned.plan.conflicts.clone(),
        breaking: breaking(state, &planned.plan).await,
        network_lexicons_added: planned.plan.network_added.clone(),
        network_lexicons_removed: planned.plan.network_removed.clone(),
        settings_kept: planned.plan.settings_kept.clone(),
        imports_rewritten: planned.plan.rewritten.clone(),
        source_changed_from: planned
            .installed
            .as_ref()
            .and_then(|e| described(e.url.as_deref(), e.did.as_deref(), e.name.as_deref()))
            .filter(|installed| {
                let source = &planned.source;
                Some(installed)
                    != described(
                        source.url.as_deref(),
                        source.did.as_deref(),
                        source.name.as_deref(),
                    )
                    .as_ref()
            }),
        unreadable_templates: planned.others.unreadable.iter().cloned().collect(),
        backfill: backfill_choices(package),
        build,
        variables: variable_plans(state, package).await?,
        client_scopes: package.manifest.clients.scopes.clone(),
        readme: package.readme.clone(),
        preview_digest: TemplateDigest(String::new()),
    };
    let (planned, plugins) = take_plugins(planned);
    preview.plugins = plugins;
    preview.preview_digest = digest(&preview);
    Ok((planned, preview))
}

fn take_plugins(mut planned: Planned) -> (Planned, Vec<PluginPlan>) {
    let plugins = std::mem::take(&mut planned.plugins);
    (planned, plugins)
}

/// GET /admin/templates
pub(super) async fn list(
    State(state): State<AppState>,
    auth: UserAuth,
) -> Result<Json<Vec<InstalledSummary>>, AppError> {
    auth.require(Permission::ProjectDeploy).await?;
    let project = project(&state).await?;
    Ok(Json(
        project
            .config
            .templates
            .into_iter()
            .map(|(id, e)| InstalledSummary {
                id,
                version: e.version,
                sha256: e.sha256,
                url: e.url,
                did: e.did,
                name: e.name,
                channel: e.channel,
                cid: e.cid,
                detached: e.detached,
            })
            .collect(),
    ))
}

/// POST /admin/templates/preview
pub(super) async fn preview(
    State(state): State<AppState>,
    auth: UserAuth,
    Json(body): Json<PreviewBody>,
) -> Result<Json<TemplatePreview>, AppError> {
    auth.require(Permission::ProjectDeploy).await?;
    refuse_from_file(&state)?;
    let origin = origin(&body.url, &body.sha256, &body.registry)?;
    let project = project(&state).await?;
    let (_, preview) = preview_for(
        &state,
        &project,
        &origin,
        &BTreeMap::new(),
        auth.has(Permission::BackfillCreate),
    )
    .await?;
    Ok(Json(preview))
}

fn check_variables(
    declared: &BTreeMap<String, Variable>,
    plans: &[VariablePlan],
    given: &BTreeMap<String, String>,
) -> Result<(), AppError> {
    if let Some(name) = given.keys().find(|n| !declared.contains_key(*n)) {
        return Err(AppError::BadRequest(format!(
            "this template declares no variable '{name}'"
        )));
    }
    let missing: Vec<&str> = plans
        .iter()
        .filter(|v| v.required && !v.set && v.default.is_none() && !given.contains_key(&v.name))
        .map(|v| v.name.as_str())
        .collect();
    if !missing.is_empty() {
        return Err(AppError::BadRequest(format!(
            "set the template's required variables: {}",
            missing.join(", ")
        )));
    }
    Ok(())
}

fn check_backfill(package: &Package, chosen: &BTreeMap<String, bool>) -> Result<(), AppError> {
    let mut known = package.bundled_lexicons();
    known.extend(
        package
            .fragment_config
            .network_lexicons
            .include
            .iter()
            .cloned(),
    );
    match chosen.keys().find(|n| !known.contains(*n)) {
        Some(nsid) => Err(AppError::BadRequest(format!(
            "this template neither bundles nor declares '{nsid}', so it has no backfill to choose"
        ))),
        None => Ok(()),
    }
}

/// A plugin the template needs, as `[interpreters]` or `[libraries]` names
/// it: by language or namespace.
struct NamedPlugin {
    kind: RequiredKind,
    key: String,
    did: String,
    name: String,
    version: String,
}

/// The revision's files: the merge redone against `files`, the backfill
/// choices, and the plugins named.
fn revised(
    files: &Files,
    planned: &Planned,
    resolutions: &BTreeMap<String, Resolution>,
    backfill: &BTreeMap<String, bool>,
    plugins: &[NamedPlugin],
) -> Result<(Files, Plan), EditError> {
    let mut plan = run_merge(
        files,
        &planned.package,
        planned.base.as_ref(),
        &planned.source,
        &planned.others,
        resolutions,
        &planned.occupied,
    )
    .map_err(|e| EditError::Refused(e.to_string()))?;
    if !plan.is_clean() {
        return Err(EditError::Refused(format!(
            "the project changed since the preview; preview the template again ({})",
            plan.conflicts
                .iter()
                .map(|c| format!("{}: {}", c.path, c.why()))
                .collect::<Vec<_>>()
                .join("; ")
        )));
    }
    let mut out = std::mem::take(&mut plan.files);
    for (nsid, on) in backfill {
        merge::set_backfill(&mut out, nsid, *on).map_err(|e| EditError::Internal(e.to_string()))?;
    }
    for p in plugins {
        let table = match p.kind {
            RequiredKind::Interpreter => "interpreters",
            RequiredKind::Library => "libraries",
        };
        merge::name_plugin(&mut out, table, &p.key, &p.did, &p.name, &p.version)
            .map_err(|e| EditError::Internal(e.to_string()))?;
    }
    Ok((out, plan))
}

/// Who an install is for: a signed-in user, whose permissions and consent
/// it checks, or the operator, through `HAPPYVIEW_DEFAULT_TEMPLATES`. The
/// operator's configuration is consent to the template, and to the plugins
/// it installs only when `plugins` names them: the `(did, name)` of each
/// registry reference in `HAPPYVIEW_DEFAULT_PLUGINS`.
pub(super) enum Installer<'a> {
    User(&'a UserAuth),
    Operator { plugins: &'a [(String, String)] },
}

/// Who the revision and the backfills an operator install starts name.
pub(super) const OPERATOR: &str = "HAPPYVIEW_DEFAULT_TEMPLATES";

impl Installer<'_> {
    async fn require(&self, permission: Permission) -> Result<(), AppError> {
        match self {
            Installer::User(auth) => auth.require(permission).await,
            Installer::Operator { .. } => Ok(()),
        }
    }

    fn has(&self, permission: Permission) -> bool {
        match self {
            Installer::User(auth) => auth.has(permission),
            Installer::Operator { .. } => true,
        }
    }

    fn user_did(&self) -> Option<&str> {
        match self {
            Installer::User(auth) => Some(&auth.did),
            Installer::Operator { .. } => None,
        }
    }

    fn by(&self) -> &str {
        self.user_did().unwrap_or(OPERATOR)
    }
}

/// What to install, and the choices made in its preview. An operator
/// install makes none: it has no digest, consents, variables, backfill
/// choices, or resolutions.
pub(super) struct InstallRequest<'a> {
    pub(super) origin: Origin<'a>,
    pub(super) preview_digest: Option<&'a TemplateDigest>,
    pub(super) plugins: &'a BTreeMap<String, PluginConsent>,
    pub(super) variables: &'a BTreeMap<String, String>,
    pub(super) backfill: &'a BTreeMap<String, bool>,
    pub(super) resolutions: &'a BTreeMap<String, Resolution>,
    pub(super) accept_breaking: bool,
    /// Leave a template already installed under the same id alone, rather
    /// than upgrading it.
    pub(super) if_absent: bool,
}

pub(super) enum InstallOutcome {
    Installed(Value),
    AlreadyInstalled(String),
}

/// The variables `preview` reports unset, not given, and with a default,
/// each with its default.
fn unset_defaults<'a>(
    preview: &'a TemplatePreview,
    given: &BTreeMap<String, String>,
) -> Vec<(&'a String, &'a String)> {
    preview
        .variables
        .iter()
        .filter(|v| !v.set && !given.contains_key(&v.name))
        .filter_map(|v| v.default.as_ref().map(|d| (&v.name, d)))
        .collect()
}

/// Store each of `variables`, returning the names that failed.
async fn write_variables(state: &AppState, variables: &[(&String, &String)]) -> Vec<String> {
    let mut unset = Vec::new();
    for (name, value) in variables {
        if super::script_variables::put(state, name, value)
            .await
            .is_err()
        {
            unset.push((*name).clone());
        }
    }
    unset
}

/// POST /admin/templates: install, or upgrade when installed.
pub(super) async fn install(
    State(state): State<AppState>,
    auth: UserAuth,
    Json(body): Json<InstallBody>,
) -> Result<Json<Value>, AppError> {
    auth.require(Permission::ProjectDeploy).await?;
    let request = InstallRequest {
        origin: origin(&body.url, &body.sha256, &body.registry)?,
        preview_digest: Some(&body.preview_digest),
        plugins: &body.plugins,
        variables: &body.variables,
        backfill: &body.backfill,
        resolutions: &body.resolutions,
        accept_breaking: body.accept_breaking,
        if_absent: false,
    };
    match install_as(&state, Installer::User(&auth), request).await? {
        InstallOutcome::Installed(response) => Ok(Json(response)),
        InstallOutcome::AlreadyInstalled(id) => Err(AppError::Internal(format!(
            "'{id}' is installed, and the install left it alone"
        ))),
    }
}

/// Install or upgrade the template `request` names, for `installer`.
pub(super) async fn install_as(
    state: &AppState,
    installer: Installer<'_>,
    request: InstallRequest<'_>,
) -> Result<InstallOutcome, AppError> {
    refuse_from_file(state)?;
    let may_backfill = installer.has(Permission::BackfillCreate);
    let project = project(state).await?;
    let (planned, preview) = preview_for(
        state,
        &project,
        &request.origin,
        &BTreeMap::new(),
        may_backfill,
    )
    .await?;
    if request.if_absent && preview.step == Step::Upgrade {
        // An install cut short after its revision may not have written its
        // variables' defaults; writing them now finishes it.
        let unset = write_variables(state, &unset_defaults(&preview, request.variables)).await;
        if !unset.is_empty() {
            return Err(AppError::Internal(format!(
                "'{}' is installed, and its variables {} could not be set to their defaults",
                preview.id,
                unset.join(", ")
            )));
        }
        return Ok(InstallOutcome::AlreadyInstalled(preview.id));
    }
    if let Some(digest) = request.preview_digest
        && &preview.preview_digest != digest
    {
        return Err(AppError::Conflict(
            "the template, the plugins it needs, or the project changed since the preview; preview it again".into(),
        ));
    }
    let package = &planned.package;
    if !package.bundled_lexicons().is_empty()
        || !package.fragment_config.network_lexicons.include.is_empty()
    {
        installer.require(Permission::LexiconsCreate).await?;
    }
    let installing: Vec<&PluginPlan> = preview
        .plugins
        .iter()
        .filter(|p| p.status == PluginStatus::Install)
        .collect();
    if !installing.is_empty() {
        installer.require(Permission::PluginsCreate).await?;
    }
    if let Some(p) = preview
        .plugins
        .iter()
        .find(|p| p.status == PluginStatus::Update)
    {
        return Err(AppError::Conflict(format!(
            "this template needs '{}' {}, and {} is installed; update it on the Plugins page first",
            p.name,
            p.requirement,
            p.installed_version.as_deref().unwrap_or_default()
        )));
    }
    if let Installer::Operator { plugins } = installer {
        let unnamed: Vec<String> = installing
            .iter()
            .filter(|p| {
                !plugins
                    .iter()
                    .any(|(did, name)| *did == p.did && *name == p.name)
            })
            .map(|p| format!("'{}' from {}", p.name, p.did))
            .collect();
        if !unnamed.is_empty() {
            return Err(AppError::Conflict(format!(
                "this template would install {}, which HAPPYVIEW_DEFAULT_PLUGINS doesn't name; name them there to consent to them",
                unnamed.join(", ")
            )));
        }
    }
    if request.backfill.values().any(|on| *on) {
        installer.require(Permission::BackfillCreate).await?;
    }
    check_backfill(package, request.backfill)?;
    match installer {
        Installer::User(_) => check_variables(
            &package.manifest.variables,
            &preview.variables,
            request.variables,
        )?,
        Installer::Operator { .. } => {
            let needed: Vec<&str> = preview
                .variables
                .iter()
                .filter(|v| v.required && !v.set && v.default.is_none())
                .map(|v| v.name.as_str())
                .collect();
            if !needed.is_empty() {
                tracing::warn!(template = %preview.id, variables = %needed.join(", "), "a default template needs variables set before its scripts run");
            }
        }
    }
    let defaults = unset_defaults(&preview, request.variables);
    if !request.variables.is_empty() || !defaults.is_empty() {
        installer.require(Permission::ScriptVariablesCreate).await?;
    }
    if !request.accept_breaking && preview.breaking.iter().any(|b| b.records > 0) {
        return Err(AppError::Conflict(format!(
            "this upgrade changes {} incompatibly, and records stored under it may no longer validate; confirm with accept_breaking",
            preview
                .breaking
                .iter()
                .filter(|b| b.records > 0)
                .map(|b| format!("{} ({} records)", b.breaking.nsid, b.records))
                .collect::<Vec<_>>()
                .join(", ")
        )));
    }
    let unsettled: Vec<&Conflict> = preview
        .conflicts
        .iter()
        .filter(|c| !request.resolutions.contains_key(&c.path))
        .collect();
    if !unsettled.is_empty() {
        return Err(AppError::Conflict(format!(
            "settle each conflict in resolutions: {}",
            unsettled
                .iter()
                .map(|c| format!("{} ({})", c.path, c.why()))
                .collect::<Vec<_>>()
                .join("; ")
        )));
    }

    let settled = run_merge(
        &project.files,
        package,
        planned.base.as_ref(),
        &planned.source,
        &planned.others,
        request.resolutions,
        &planned.occupied,
    )
    .map_err(merge_error)?;
    refuse_breaking_claims(state, &project.files, &settled.files).await?;

    let mut added_plugins: Vec<String> = Vec::new();
    for p in &installing {
        let (preview_digest, consent) = match installer {
            Installer::User(_) => {
                let consent = request.plugins.get(&p.name).ok_or_else(|| {
                    AppError::BadRequest(format!(
                        "accept the capabilities of '{}' in plugins.{}",
                        p.name, p.name
                    ))
                })?;
                (
                    Some(&consent.preview_digest),
                    Consent::Accepted(&consent.accepted),
                )
            }
            Installer::Operator { .. } => {
                if let Some(plugin) = &p.preview {
                    tracing::info!(
                        template = %preview.id,
                        plugin = %p.name,
                        publisher = %p.did,
                        version = %plugin.version,
                        capabilities = %serde_json::to_string(&plugin.capabilities.declared).unwrap_or_default(),
                        "HAPPYVIEW_DEFAULT_PLUGINS consents to a plugin a default template installs"
                    );
                }
                (None, Consent::Operator)
            }
        };
        let version = p.preview.as_ref().map(|v| v.version.clone());
        let reference = registry_ref(
            &p.name,
            &Requirement {
                did: p.did.clone(),
                version: semver::VersionReq::STAR,
            },
            version.as_deref(),
        );
        let result = plugins::install(
            state,
            Install {
                origin: plugins::Origin::Registry(&reference),
                sha256: None,
                preview_digest,
                consent,
                update_lexicons: &[],
                actor_did: installer.user_did(),
                if_absent: matches!(installer, Installer::Operator { .. }),
                backfill_as: may_backfill.then_some(installer.by()),
                may_track_network: installer.has(Permission::LexiconsCreate),
            },
        )
        .await;
        match result {
            Ok(Installed::Added(summary)) => added_plugins.push(summary.id.clone()),
            Ok(Installed::AlreadyInstalled(id)) => added_plugins.push(id),
            Err(e) => {
                let kept = if added_plugins.is_empty() {
                    String::new()
                } else {
                    format!(
                        "; the plugins installed before it stay: {}",
                        added_plugins.join(", ")
                    )
                };
                return Err(AppError::Conflict(format!(
                    "installing the plugin '{}' failed, so the template wasn't installed ({e}){kept}",
                    p.name
                )));
            }
        }
    }

    let mut planned = planned;
    if !installing.is_empty() {
        let scripts =
            occupied_scripts(state, &project.files, &planned.package, &planned.plan.files).await?;
        let new: Vec<&String> = scripts
            .keys()
            .filter(|p| !planned.occupied.contains_key(*p) && !request.resolutions.contains_key(*p))
            .collect();
        if !new.is_empty() {
            return Err(AppError::Conflict(format!(
                "with its plugins installed, the template's files {} answer in place of dashboard scripts; preview it again to choose (the plugins stay installed)",
                new.iter()
                    .map(|p| p.as_str())
                    .collect::<Vec<_>>()
                    .join(", ")
            )));
        }
        planned.occupied.extend(scripts);
        refuse_breaking_claims(state, &project.files, &settled.files)
            .await
            .map_err(|e| naming_installed(e, &added_plugins))?;
    }

    let mut named: Vec<NamedPlugin> = Vec::new();
    for p in &preview.plugins {
        let Some(id) = &p.plugin_id else { continue };
        let Some(loaded) = state.plugin_registry.get(id).await else {
            continue;
        };
        let key = match p.kind {
            RequiredKind::Interpreter => loaded.language_id(),
            RequiredKind::Library => loaded.namespace(),
        };
        named.push(NamedPlugin {
            kind: p.kind,
            key: key.unwrap_or(id).to_string(),
            did: p.did.clone(),
            name: p.name.clone(),
            version: loaded.info.version.clone(),
        });
    }

    store::put(
        &state.db,
        state.db_backend,
        &planned.package.sha256,
        &planned.package.archive,
    )
    .await
    .map_err(|e| AppError::Internal(format!("could not store the template package: {e}")))?;

    let id = planned.package.id().to_string();
    let result = revision::revise(state, &id, installer.by(), may_backfill, |files| {
        revised(
            files,
            &planned,
            request.resolutions,
            request.backfill,
            &named,
        )
    })
    .await
    .map_err(|e| naming_installed(e.into(), &added_plugins))?;

    let given: Vec<(&String, &String)> = request.variables.iter().collect();
    let mut unset = write_variables(state, &given).await;
    unset.extend(write_variables(state, &defaults).await);

    prune(state).await;
    let step = preview.step;
    log_event(
        &state.db,
        EventLog {
            event_type: match step {
                Step::Install => "template.installed",
                Step::Upgrade => "template.upgraded",
            }
            .to_string(),
            severity: Severity::Info,
            actor_did: installer.user_did().map(String::from),
            subject: Some(id.clone()),
            detail: json!({
                "version": preview.version,
                "sha256": preview.sha256,
                "url": preview.url,
                "registry": preview.registry,
                "plugins": added_plugins,
                "by": installer.by(),
            }),
        },
        state.db_backend,
    )
    .await;

    Ok(InstallOutcome::Installed(json!({
        "id": id,
        "version": preview.version,
        "step": step,
        "sha256": result.sha256,
        "files": result.outcome.changes,
        "network_lexicons_added": result.outcome.network_added,
        "network_lexicons_removed": result.outcome.network_removed,
        "changes": result.changes,
        "backfills": result.backfills,
        "warnings": result.warnings,
        "installed_plugins": added_plugins,
        "unset_variables": unset,
    })))
}

/// `e`, saying which plugins this request installed, which stay.
fn naming_installed(e: AppError, installed: &[String]) -> AppError {
    if installed.is_empty() {
        return e;
    }
    let note = format!(
        "; the plugins this request installed stay: {}",
        installed.join(", ")
    );
    match e {
        AppError::InvalidProject { message, problems } => AppError::InvalidProject {
            message: message + &note,
            problems,
        },
        AppError::LexiconClaimed { message, claims } => AppError::LexiconClaimed {
            message: message + &note,
            claims,
        },
        AppError::Conflict(message) => AppError::Conflict(message + &note),
        AppError::Forbidden(message) => AppError::Forbidden(message + &note),
        other => other,
    }
}

/// Drop stored packages no installed template names.
async fn prune(state: &AppState) {
    let Ok(project) = project(state).await else {
        return;
    };
    let keep: Vec<String> = project
        .config
        .templates
        .values()
        .map(|e| e.sha256.clone())
        .collect();
    let before = (chrono::Utc::now() - chrono::Duration::hours(1)).to_rfc3339();
    if let Err(e) = store::prune(&state.db, state.db_backend, &keep, &before).await {
        tracing::warn!(error = %e, "could not prune stored template packages");
    }
}

/// DELETE /admin/templates/{id}
pub(super) async fn remove(
    State(state): State<AppState>,
    auth: UserAuth,
    Path(id): Path<String>,
    Query(query): Query<RemoveQuery>,
    body: Option<Json<RemoveBody>>,
) -> Result<Json<Value>, AppError> {
    auth.require(Permission::ProjectDeploy).await?;
    refuse_from_file(&state)?;
    let body = body.map(|Json(b)| b).unwrap_or_default();
    let project = project(&state).await?;
    let entry = project
        .config
        .templates
        .get(&id)
        .cloned()
        .ok_or_else(|| AppError::NotFound(format!("no template '{id}' is installed")))?;
    let base = base(&state, &id, &entry).await?;
    let others = others(&state, &project.config, &id).await;
    let no_occupied = BTreeMap::new();
    let make_plan = |files: &Files| {
        merge::remove(
            files,
            &base,
            &others,
            body.keep_files,
            &Options {
                resolutions: &body.resolutions,
                markers: Markers::Refuse,
                occupied: &no_occupied,
            },
        )
    };
    let plan = make_plan(&project.files).map_err(merge_error)?;
    let required_elsewhere: BTreeSet<(String, String)> = {
        let mut set = BTreeSet::new();
        for (other, e) in project.config.templates.iter().filter(|(o, _)| **o != id) {
            if let Ok(p) = self::base(&state, other, e).await {
                set.extend(
                    p.manifest
                        .requires
                        .all()
                        .map(|(_, n, r)| (r.did.clone(), n.clone())),
                );
            }
        }
        set
    };
    let removable_plugins: Vec<&String> = base
        .manifest
        .requires
        .all()
        .filter(|(_, n, r)| !required_elsewhere.contains(&(r.did.clone(), (*n).clone())))
        .map(|(_, n, _)| n)
        .collect();
    if let Some(name) = body
        .variables
        .iter()
        .find(|n| !base.manifest.variables.contains_key(*n))
    {
        return Err(AppError::BadRequest(format!(
            "'{id}' declares no variable '{name}'"
        )));
    }
    if query.dry_run || !plan.is_clean() {
        if !query.dry_run {
            return Err(AppError::Conflict(format!(
                "settle each conflict in resolutions: {}",
                plan.conflicts
                    .iter()
                    .map(|c| format!("{} ({})", c.path, c.why()))
                    .collect::<Vec<_>>()
                    .join("; ")
            )));
        }
        return Ok(Json(json!({
            "id": id,
            "dry_run": true,
            "files": plan.changes,
            "conflicts": plan.conflicts,
            "network_lexicons_removed": plan.network_removed,
            "unreadable_templates": others.unreadable,
            "removable_plugins": removable_plugins,
            "variables": base.manifest.variables.keys().collect::<Vec<_>>(),
        })));
    }
    if plan
        .changes
        .iter()
        .any(|c| package::lexicon_id(&c.path).is_some())
    {
        auth.require(Permission::LexiconsCreate).await?;
    }
    if !body.variables.is_empty() {
        auth.require(Permission::ScriptVariablesDelete).await?;
    }
    let result = revision::revise(
        &state,
        &id,
        &auth.did,
        auth.has(Permission::BackfillCreate),
        |files| {
            let plan = make_plan(files).map_err(|e| EditError::Refused(e.to_string()))?;
            if !plan.is_clean() {
                return Err(EditError::Refused(
                    "the project changed since the preview; preview the removal again".into(),
                ));
            }
            Ok((plan.files.clone(), plan))
        },
    )
    .await?;
    for name in &body.variables {
        super::script_variables::unset(&state, name).await?;
    }
    prune(&state).await;
    log_event(
        &state.db,
        EventLog {
            event_type: "template.removed".to_string(),
            severity: Severity::Info,
            actor_did: Some(auth.did.clone()),
            subject: Some(id.clone()),
            detail: json!({ "version": entry.version, "keep_files": body.keep_files }),
        },
        state.db_backend,
    )
    .await;
    Ok(Json(json!({
        "id": id,
        "dry_run": false,
        "sha256": result.sha256,
        "files": result.outcome.changes,
        "network_lexicons_removed": result.outcome.network_removed,
        "changes": result.changes,
        "warnings": result.warnings,
        "unreadable_templates": others.unreadable,
        "removable_plugins": removable_plugins,
    })))
}
