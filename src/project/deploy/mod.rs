//! A project deployed through the admin API rather than read from
//! `HAPPYVIEW_PROJECT`: unpacked, built by the same loader, stored in the
//! database and installed as one snapshot.
//!
//! A deployed project is unpacked into a directory of its own and served
//! from there exactly as a `HAPPYVIEW_PROJECT` would be, so the interpreter
//! watcher rebuilds it like any other. The database copy is the durable one:
//! every boot unpacks it again, so no volume is needed to keep it.

pub mod bundle;
pub mod changes;
pub mod drift;
pub mod edit;
pub mod store;
pub mod template;

use std::path::{Path, PathBuf};
use std::sync::Mutex;

use bytes::Bytes;
use serde::Serialize;
use sha2::{Digest, Sha256};

use crate::AppState;
use crate::config::Config;
use crate::config::project::{PROJECT_FILE, ProjectConfig, load_project_config};
use crate::project::boot::{self, Installed};
use crate::project::{BuildOptions, BuildReport, Diagnostic, build_snapshot, install};

use changes::Changes;
use drift::{Drifted, Files, PluginDrift};
use store::{Deployment, NewDeployment, Origin, SaveError};

/// How a deployed project's directory is named, which is also how one is
/// told apart from a `HAPPYVIEW_PROJECT` root when it is replaced.
const DIR_PREFIX: &str = "happyview-deploy-";

/// What the last boot could not build of the stored project. Empty once a
/// deploy succeeds. Process-wide because a boot is.
static BOOT_PROBLEMS: Mutex<Vec<Diagnostic>> = Mutex::new(Vec::new());

/// The hash of the stored bundle this process serves. Another process on
/// the same database may have stored a newer one since.
static SERVED: Mutex<Option<String>> = Mutex::new(None);

fn served_sha() -> Option<String> {
    SERVED.lock().unwrap().clone()
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Problem {
    pub path: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub line: Option<u32>,
    pub message: String,
}

impl From<&Diagnostic> for Problem {
    fn from(d: &Diagnostic) -> Self {
        Self {
            path: crate::catalog::path_string(&d.path),
            line: d.line,
            message: d.message.clone(),
        }
    }
}

pub fn problems(diagnostics: &[Diagnostic]) -> Vec<Problem> {
    diagnostics.iter().map(Problem::from).collect()
}

#[derive(Debug, Serialize)]
pub struct DeployReport {
    pub sha256: String,
    pub dry_run: bool,
    /// When the bundle now being served was deployed; `None` on a dry run.
    #[serde(serialize_with = "crate::db::serialize_timestamp_opt")]
    pub deployed_at: Option<String>,
    pub changes: Changes,
    /// Backfills started, or on a dry run, the ones that would start.
    pub backfills: Vec<String>,
    pub warnings: Vec<Problem>,
    /// Dashboard edits since the last deploy that this bundle does not
    /// carry. A deploy that is not forced is refused while any remain.
    pub drift: Vec<Drifted>,
    /// Interpreters and libraries installed at other versions than the last
    /// deploy recorded. Reported, never refused here: the deploying client
    /// changes plugins before it sends the project, so only it can tell.
    pub plugin_drift: Vec<PluginDrift>,
}

#[derive(Debug)]
pub enum DeployError {
    /// The instance serves `HAPPYVIEW_PROJECT`, which a deploy cannot replace.
    FromFile(PathBuf),
    TooLarge,
    /// `If-Match` named a deployment other than the current one, which is
    /// carried here (`None` when nothing is deployed). Also answered when
    /// another deploy or edit landed while this one was being stored.
    PreconditionFailed(Option<String>),
    /// The dashboard edited the project since the last deploy, and this
    /// bundle would undo those edits.
    Drift(Vec<Drifted>),
    /// Another deploy or edit landed while this one was being stored.
    Raced,
    /// Nothing was applied.
    Invalid(Vec<Diagnostic>),
    Internal(String),
}

pub struct DeployRequest<'a> {
    pub bundle: Bytes,
    pub dry_run: bool,
    pub if_match: Option<&'a str>,
    pub deployed_by: &'a str,
    /// Deploy over any dashboard edits the bundle does not carry.
    pub force: bool,
}

fn internal(what: &str) -> impl FnOnce(sqlx::Error) -> DeployError + '_ {
    move |e| DeployError::Internal(format!("could not read {what}: {e}"))
}

/// A bundle unpacked and built, not yet served.
struct Staged {
    dir: tempfile::TempDir,
    report: BuildReport,
    config: ProjectConfig,
    changes: Changes,
    warnings: Vec<Diagnostic>,
}

async fn stage(state: &AppState, archive: Bytes) -> Result<Staged, DeployError> {
    let dir = unpack(archive).await?;
    let report = build_snapshot(state, dir.path(), BuildOptions::default())
        .await
        .map_err(DeployError::Invalid)?;
    // The build has just read it, so it parses.
    let config = load_project_config(dir.path())
        .ok()
        .flatten()
        .unwrap_or_default();
    let previous = state.project.load_full();
    let previous_config = previous
        .root
        .as_deref()
        .filter(|root| is_deploy_dir(root))
        .and_then(|root| load_project_config(root).ok().flatten());
    let changes = changes::between(
        &previous,
        previous_config.as_ref(),
        &report.snapshot,
        &config,
    );
    let mut warnings = report.warnings.clone();
    warnings.extend(ignored_sections(&config, &state.config));
    Ok(Staged {
        dir,
        report,
        config,
        changes,
        warnings,
    })
}

/// What a served bundle answers with once it is installed.
struct Served {
    backfills: Vec<String>,
    warnings: Vec<Diagnostic>,
}

/// Install a staged bundle that has been stored. The caller holds the
/// install turn and passes it in so it is released at the right moment.
async fn serve(
    state: &AppState,
    staged: Staged,
    sha256: &str,
    turn: tokio::sync::MutexGuard<'static, ()>,
) -> Served {
    let previous = state.project.load_full();
    let Staged {
        dir,
        report,
        config,
        changes,
        mut warnings,
    } = staged;
    let root = dir.keep();
    install(state, report.snapshot).await;
    *SERVED.lock().unwrap() = Some(sha256.to_string());
    // Under the lock: an interpreter rebuild that read the old root before
    // this deploy took it would otherwise build that directory and install
    // the old project over this one. Gone, it fails and changes nothing.
    retire(previous.root.as_deref(), &root);
    drop(turn);
    BOOT_PROBLEMS.lock().unwrap().clear();

    apply_declarations(state, &config).await;
    // A deployed lexicon is publishable, so an auto-publish rule may now
    // cover one nothing has published yet.
    crate::lexicon_publishing::spawn_reconcile(state);
    if !changes.labelers.added.is_empty() {
        let _ = state.labeler_subscriptions_tx.send(());
    }
    let backfills = boot::start_declared_backfills(state).await;
    warnings.extend(boot::shadow_warnings(state).await);
    Served {
        backfills,
        warnings,
    }
}

/// The files of a stored row, or none when it is gone or unreadable. A
/// drift check that cannot read one compares against nothing, which only
/// ever reports more.
async fn stored_files(state: &AppState, row: &Deployment) -> Result<Files, DeployError> {
    let archive = store::archive(&state.db, state.db_backend, row.id)
        .await
        .map_err(internal("a deployed project"))?;
    Ok(archive
        .and_then(|a| bundle::files(&a).ok())
        .unwrap_or_default())
}

/// The dashboard edits since the base that `uploaded` does not carry.
async fn drift_against(
    state: &AppState,
    current: &Deployment,
    uploaded: &Files,
) -> Result<Vec<Drifted>, DeployError> {
    if current.edited.is_empty() {
        return Ok(Vec::new());
    }
    let base_files = match store::base(&state.db, state.db_backend)
        .await
        .map_err(internal("the last deploy"))?
    {
        Some(base) => stored_files(state, &base).await?,
        None => Files::new(),
    };
    let current_files = stored_files(state, current).await?;
    Ok(drift::classify(
        &current.edited,
        &base_files,
        &current_files,
        uploaded,
    ))
}

/// The plugins installed now against the ones the base recorded.
pub async fn plugin_drift(state: &AppState) -> Result<Vec<PluginDrift>, sqlx::Error> {
    let Some(base) = store::base(&state.db, state.db_backend).await? else {
        return Ok(Vec::new());
    };
    let Some(deployed) = base.plugins else {
        return Ok(Vec::new());
    };
    let installed = drift::installed_plugins(&state.plugin_registry).await;
    Ok(drift::plugin_drift(&deployed, &installed))
}

/// Validate `request.bundle` with the boot loader and, unless it is a dry
/// run, store it and serve it. Any problem leaves the served project as it
/// was.
pub async fn deploy(
    state: &AppState,
    request: DeployRequest<'_>,
) -> Result<DeployReport, DeployError> {
    if let Some(root) = &state.config.project_root {
        return Err(DeployError::FromFile(root.clone()));
    }
    if request.bundle.len() > bundle::MAX_COMPRESSED_BYTES {
        return Err(DeployError::TooLarge);
    }
    let sha256 = hex::encode(Sha256::digest(&request.bundle));

    let turn = boot::install_turn().await;
    let current = store::current(&state.db, state.db_backend)
        .await
        .map_err(internal("the deployed project"))?;
    if let Some(expected) = request.if_match.map(etag_value) {
        let current_sha = current.as_ref().map(|d| d.sha256.as_str());
        if current_sha != Some(expected) {
            return Err(DeployError::PreconditionFailed(current.map(|d| d.sha256)));
        }
    }
    let staged = stage(state, request.bundle.clone()).await?;

    let drift = match &current {
        Some(current) => {
            let uploaded = bundle::files_under(staged.dir.path()).map_err(|e| {
                DeployError::Internal(format!("could not read the unpacked project: {e}"))
            })?;
            drift_against(state, current, &uploaded).await?
        }
        None => Vec::new(),
    };
    let plugin_drift = plugin_drift(state)
        .await
        .map_err(internal("the last deploy"))?;

    if request.dry_run {
        let backfills = boot::declared_backfills(state, &staged.report.snapshot).await;
        return Ok(DeployReport {
            sha256,
            dry_run: true,
            deployed_at: None,
            changes: staged.changes,
            backfills,
            warnings: problems(&staged.warnings),
            drift,
            plugin_drift,
        });
    }
    if !drift.is_empty() && !request.force {
        return Err(DeployError::Drift(drift));
    }

    let installed = drift::installed_plugins(&state.plugin_registry).await;
    // Unchanged bytes are already stored; only the install is repeated, so a
    // redeploy still recovers an instance whose boot build failed.
    let deployed_at = match current.as_ref() {
        Some(same) if same.sha256 == sha256 && same.origin == Origin::Hpy => {
            store::set_plugins(&state.db, state.db_backend, same.id, &installed)
                .await
                .map_err(|e| DeployError::Internal(format!("could not store the project: {e}")))?;
            same.deployed_at.clone()
        }
        _ => store::save(
            &state.db,
            state.db_backend,
            NewDeployment {
                sha256: &sha256,
                bundle: &request.bundle,
                deployed_by: request.deployed_by,
                origin: Origin::Hpy,
                edited: &[],
                plugins: Some(&installed),
                parent: current.as_ref().map(|d| d.id),
            },
        )
        .await
        .map_err(|e| match e {
            SaveError::Raced => DeployError::Raced,
            SaveError::Db(e) => DeployError::Internal(format!("could not store the project: {e}")),
        })?,
    };
    let changes = staged.changes.clone();
    let served = serve(state, staged, &sha256, turn).await;
    Ok(DeployReport {
        sha256,
        dry_run: false,
        deployed_at: Some(deployed_at),
        changes,
        backfills: served.backfills,
        warnings: problems(&served.warnings),
        drift,
        plugin_drift,
    })
}

/// Serve the stored project at boot, when `HAPPYVIEW_PROJECT` names none.
/// A build that fails here does not stop the instance, which would leave
/// nothing to deploy a fix to: the problems are kept for `GET` to report and
/// the instance serves no project.
pub async fn serve_stored(state: &AppState) -> Option<Installed> {
    if state.config.project_root.is_some() {
        return None;
    }
    let (deployment, archive) = match store::current_bundle(&state.db, state.db_backend).await {
        Ok(Some(found)) => found,
        Ok(None) => return None,
        Err(e) => {
            tracing::error!(error = %e, "could not read the deployed project; serving none");
            return None;
        }
    };
    let staged = match unpack(Bytes::from(archive)).await {
        Ok(staged) => staged,
        Err(DeployError::Invalid(found)) => return failed_boot(&deployment.sha256, found),
        Err(e) => {
            let found = vec![Diagnostic::error("", format!("{e:?}"))];
            return failed_boot(&deployment.sha256, found);
        }
    };
    match boot::build_and_install(state, staged.path()).await {
        Ok(installed) => {
            let root = staged.keep();
            *SERVED.lock().unwrap() = Some(deployment.sha256.clone());
            tracing::info!(
                sha256 = %deployment.sha256,
                root = %root.display(),
                "serving the deployed project"
            );
            if let Ok(Some(config)) = load_project_config(&root) {
                apply_declarations(state, &config).await;
            }
            Some(installed)
        }
        Err(found) => failed_boot(&deployment.sha256, found),
    }
}

fn failed_boot(sha256: &str, found: Vec<Diagnostic>) -> Option<Installed> {
    for d in &found {
        tracing::error!("{d}");
    }
    tracing::error!(
        sha256,
        "the deployed project did not build, so none is being served; deploy a fixed one"
    );
    *BOOT_PROBLEMS.lock().unwrap() = found;
    None
}

/// Whether the project being served came from a deploy, so the dashboard
/// can change it. One read from disk (`HAPPYVIEW_PROJECT`) is changed by
/// editing its files.
pub fn serves_deployed_project(state: &AppState) -> bool {
    state.config.project_root.is_none()
        && state
            .project
            .load()
            .root
            .as_deref()
            .is_some_and(is_deploy_dir)
}

/// The deployed project's `happyview.toml`, when one is served.
pub fn deployed_config(state: &AppState) -> Option<ProjectConfig> {
    let snapshot = state.project.load();
    snapshot
        .root
        .as_deref()
        .filter(|root| is_deploy_dir(root))
        .and_then(|root| load_project_config(root).ok().flatten())
}

/// The NSIDs only the boot file declares can't be deleted from the
/// dashboard: that file is on disk and restores them at the next boot. The
/// deployed project's are taken out of its `happyview.toml` instead.
pub fn boot_file_declares_network_lexicon(state: &AppState, nsid: &str) -> bool {
    state.config.declares_network_lexicon(nsid)
}

/// Who last edited each project resource since the last deploy, by kind and
/// id: what the dashboard marks as changed there.
pub async fn edited_marks(
    state: &AppState,
) -> std::collections::BTreeMap<(drift::Kind, String), EditedMark> {
    let mut out = std::collections::BTreeMap::new();
    let Ok(Some(current)) = store::current(&state.db, state.db_backend).await else {
        return out;
    };
    for e in current.edited {
        let mark = EditedMark {
            at: e.at.clone(),
            by: e.by.clone(),
        };
        out.entry((e.kind, e.id))
            .and_modify(|m: &mut EditedMark| {
                if mark.at > m.at {
                    *m = mark.clone();
                }
            })
            .or_insert(mark);
    }
    out
}

/// When and by whom a project resource was last edited in the dashboard.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct EditedMark {
    pub at: String,
    pub by: String,
}

/// What the last boot could not build, for `GET /admin/project`.
pub fn boot_problems() -> Vec<Diagnostic> {
    BOOT_PROBLEMS.lock().unwrap().clone()
}

/// Unpack into a new directory, which is removed again unless the caller
/// keeps it.
async fn unpack(archive: Bytes) -> Result<tempfile::TempDir, DeployError> {
    let staged = tempfile::Builder::new()
        .prefix(DIR_PREFIX)
        .tempdir()
        .map_err(|e| {
            DeployError::Internal(format!("could not create a directory to unpack into: {e}"))
        })?;
    let dest = staged.path().to_path_buf();
    tokio::task::spawn_blocking(move || bundle::unpack(&archive, &dest))
        .await
        .map_err(|e| DeployError::Internal(format!("unpacking stopped: {e}")))?
        .map_err(DeployError::Invalid)?;
    // A project whose last file was removed is empty, not missing.
    std::fs::create_dir_all(staged.path().join("src"))
        .map_err(|e| DeployError::Internal(format!("could not create the project's src/: {e}")))?;
    Ok(staged)
}

fn is_deploy_dir(root: &Path) -> bool {
    root.file_name()
        .and_then(|n| n.to_str())
        .is_some_and(|n| n.starts_with(DIR_PREFIX))
}

/// Remove the directory the replaced snapshot was built from. A run that
/// pinned that snapshot reads nothing from disk, so this cannot pull files
/// out from under it.
fn retire(previous: Option<&Path>, current: &Path) {
    let Some(previous) = previous.filter(|p| *p != current && is_deploy_dir(p)) else {
        return;
    };
    if let Err(e) = std::fs::remove_dir_all(previous) {
        tracing::warn!(
            path = %previous.display(),
            error = %e,
            "could not remove the replaced project's directory"
        );
    }
}

/// `If-Match: "abc"` and `W/"abc"` both name `abc`.
fn etag_value(header: &str) -> &str {
    let value = header.trim();
    let value = value.strip_prefix("W/").unwrap_or(value);
    value.trim_matches('"')
}

/// The tables a deployed project may not set: they configure the instance
/// rather than the project, and on a hosted one belong to its operator.
/// `[instance]` is only reported for the keys whose value differs from the
/// instance's own, so a project kept in step with its instance deploys
/// quietly. `[interpreters]`, `[libraries]` and `[happyview] version` are
/// ignored too, silently: the deploying client installs the plugins and
/// checks the version itself, and every project names them.
fn ignored_sections(config: &ProjectConfig, live: &Config) -> Vec<Diagnostic> {
    let mut warnings = Vec::new();
    let differing = instance_differences(config, live);
    if !differing.is_empty() {
        let (differ, is) = if differing.len() == 1 {
            ("differs", "is")
        } else {
            ("differ", "are")
        };
        warnings.push(Diagnostic::warning(
            PROJECT_FILE,
            format!(
                "[instance] {} {differ} from this instance's and {is} ignored by a deploy; [instance] configures the instance, not the project",
                differing.join(", ")
            ),
        ));
    }
    let mut ignored = Vec::new();
    if config.dev != Default::default() {
        ignored.push("[dev]");
    }
    if config.jetstream != Default::default() {
        ignored.push("[jetstream]");
    }
    warnings.extend(ignored.into_iter().map(|section| {
        Diagnostic::warning(
            PROJECT_FILE,
            format!(
                "{section} is ignored by a deploy; it configures the instance, not the project"
            ),
        )
    }));
    warnings
}

/// The `[instance]` keys the project sets to something other than what the
/// instance runs with.
fn instance_differences(config: &ProjectConfig, live: &Config) -> Vec<&'static str> {
    let mut differing = Vec::new();
    if let Some(name) = &config.instance.app_name
        && live.app_name.as_deref() != Some(name.as_str())
    {
        differing.push("app_name");
    }
    if let Some(did) = &config.instance.superadmin
        && crate::config::parse_superadmin_did(Some(did))
            .ok()
            .flatten()
            != live.superadmin_did
    {
        differing.push("superadmin");
    }
    differing
}

async fn apply_declarations(state: &AppState, config: &ProjectConfig) {
    crate::config::declarations::apply_project_declarations(
        config,
        &state.config.plc_url,
        &state.db,
        state.db_backend,
        &state.http,
        &state.lexicons,
    )
    .await;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_etag_is_read_strong_or_weak() {
        assert_eq!(etag_value("\"abc\""), "abc");
        assert_eq!(etag_value(" W/\"abc\" "), "abc");
        assert_eq!(etag_value("abc"), "abc");
    }

    fn live(app_name: Option<&str>, superadmin: Option<&str>) -> Config {
        let mut config = crate::test_support::test_config(crate::db::DatabaseBackend::Sqlite);
        config.app_name = app_name.map(str::to_string);
        config.superadmin_did = superadmin.map(str::to_string);
        config
    }

    fn warnings(toml: &str, live: &Config) -> Vec<String> {
        let config: ProjectConfig = toml::from_str(toml).unwrap();
        ignored_sections(&config, live)
            .iter()
            .map(|d| d.to_string())
            .collect()
    }

    #[test]
    fn instance_tables_are_named_as_ignored() {
        let found = warnings(
            "[happyview]\nversion = \"3.0.0\"\n[instance]\napp_name = \"x\"\n[jetstream]\ncompression = true\n[lexicons.\"com.example.thing\"]\nbackfill = true\n",
            &live(None, None),
        );
        assert_eq!(found.len(), 2, "{found:?}");
        assert!(
            found
                .iter()
                .all(|w| w.starts_with("happyview.toml: warning: "))
        );
        assert!(
            found
                .iter()
                .any(|w| w.contains("[instance] app_name differs"))
        );
        assert!(found.iter().any(|w| w.contains("[jetstream]")));
    }

    #[test]
    fn an_instance_table_matching_the_instance_is_not_warned_about() {
        let found = warnings(
            "[instance]\napp_name = \"Test 4\"\nsuperadmin = \"did:plc:4jrld6fwpnwqehtce56qshzv\"\n",
            &live(Some("Test 4"), Some("did:plc:4jrld6fwpnwqehtce56qshzv")),
        );
        assert!(found.is_empty(), "{found:?}");
    }

    #[test]
    fn only_the_instance_keys_that_differ_are_named() {
        let toml =
            "[instance]\napp_name = \"Mine\"\nsuperadmin = \"did:plc:4jrld6fwpnwqehtce56qshzv\"\n";
        let found = warnings(
            toml,
            &live(Some("Theirs"), Some("did:plc:4jrld6fwpnwqehtce56qshzv")),
        );
        assert_eq!(found.len(), 1, "{found:?}");
        assert!(
            found[0].contains("[instance] app_name differs"),
            "{found:?}"
        );
        assert!(!found[0].contains("superadmin"), "{found:?}");

        let found = warnings(toml, &live(Some("Mine"), None));
        assert!(
            found[0].contains("[instance] superadmin differs"),
            "{found:?}"
        );

        let found = warnings(toml, &live(None, Some("did:plc:someoneelse")));
        assert!(
            found[0].contains(
                "[instance] app_name, superadmin differ from this instance's and are ignored"
            ),
            "{found:?}"
        );
    }

    #[test]
    fn only_a_deploy_directory_is_ever_retired() {
        let project = tempfile::tempdir().unwrap();
        retire(Some(project.path()), Path::new("/elsewhere"));
        assert!(
            project.path().exists(),
            "a HAPPYVIEW_PROJECT root was removed"
        );

        let deployed = tempfile::Builder::new()
            .prefix(DIR_PREFIX)
            .tempdir()
            .unwrap();
        let path = deployed.path().to_path_buf();
        retire(Some(&path), &path);
        assert!(path.exists(), "the directory being served was removed");
        retire(Some(&path), Path::new("/elsewhere"));
        assert!(!path.exists());
    }
}
