//! `happyview template add|upgrade|remove|list` against a project directory.
//! Installed packages are kept under `.happyview/templates/` as the base of
//! the next upgrade.

use std::collections::BTreeMap;
use std::io::Write;
use std::path::{Path, PathBuf};

use sha2::{Digest, Sha256};

use crate::config::project::{InstalledTemplate, PROJECT_FILE, ProjectConfig, load_project_config};
use crate::project::deploy::drift::Files;

use super::merge::{self, Action, Markers, Options, Others, Plan, Resolution, Source};
use super::package::{self, MAX_PACKAGE_BYTES, Package};

/// Where a package comes from on the command line.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Origin {
    Path(PathBuf),
    Url(String),
}

impl Origin {
    pub fn parse(text: &str) -> Self {
        if text.starts_with("https://") || text.starts_with("http://") {
            Self::Url(text.to_string())
        } else {
            Self::Path(PathBuf::from(text))
        }
    }
}

pub fn cache_dir(root: &Path) -> PathBuf {
    root.join(".happyview").join("templates")
}

fn cache_path(root: &Path, sha256: &str) -> PathBuf {
    cache_dir(root).join(format!("{sha256}.tar.gz"))
}

/// How long fetching one package may take, start to finish.
const FETCH_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(60);

/// A client for fetching packages from the command line.
pub fn client() -> reqwest::Client {
    reqwest::Client::builder()
        .connect_timeout(std::time::Duration::from_secs(10))
        .timeout(FETCH_TIMEOUT)
        .build()
        .unwrap_or_default()
}

/// Fetch a package from `url`, checking it against `sha256` when given.
pub async fn fetch(
    http: &reqwest::Client,
    url: &str,
    sha256: Option<&str>,
) -> Result<Vec<u8>, String> {
    let read = async {
        let response = http
            .get(url)
            .timeout(FETCH_TIMEOUT)
            .send()
            .await
            .and_then(|r| r.error_for_status())
            .map_err(|e| format!("could not fetch {url}: {e}"))?;
        crate::plugin::registry_source::read_capped(response, MAX_PACKAGE_BYTES)
            .await
            .map_err(|e| match e {
                crate::plugin::registry_source::ReadError::TooLarge { .. } => format!(
                    "{url} is larger than {} MiB",
                    MAX_PACKAGE_BYTES / (1024 * 1024)
                ),
                other => format!("could not fetch {url}: {other}"),
            })
    };
    let bytes = tokio::time::timeout(FETCH_TIMEOUT, read)
        .await
        .map_err(|_| {
            format!(
                "fetching {url} took longer than {} seconds",
                FETCH_TIMEOUT.as_secs()
            )
        })??;
    if let Some(expected) = sha256 {
        let actual = hex::encode(Sha256::digest(&bytes));
        if !actual.eq_ignore_ascii_case(expected) {
            return Err(format!(
                "{url} has sha256 {actual}, where {expected} was expected"
            ));
        }
    }
    Ok(bytes)
}

fn describe(problems: &[crate::project::Diagnostic]) -> String {
    problems
        .iter()
        .map(|d| d.to_string())
        .collect::<Vec<_>>()
        .join("\n")
}

async fn load(origin: &Origin, sha256: Option<&str>) -> Result<(Package, Source), String> {
    match origin {
        Origin::Path(path) => {
            let package = super::check::read(path).map_err(|p| describe(&p))?;
            if let Some(expected) = sha256
                && !package.sha256.eq_ignore_ascii_case(expected)
            {
                return Err(format!(
                    "{} has sha256 {}, where {expected} was expected",
                    path.display(),
                    package.sha256
                ));
            }
            Ok((package, Source::default()))
        }
        Origin::Url(url) => {
            let bytes = fetch(&client(), url, sha256).await?;
            let package = package::read_archive(&bytes).map_err(|p| describe(&p))?;
            Ok((
                package,
                Source {
                    url: Some(url.clone()),
                    ..Source::default()
                },
            ))
        }
    }
}

/// The installed package `entry` names, from the cache or else its URL.
async fn base(root: &Path, id: &str, entry: &InstalledTemplate) -> Result<Package, String> {
    let bytes = match std::fs::read(cache_path(root, &entry.sha256)) {
        Ok(bytes) => bytes,
        Err(_) => match &entry.url {
            Some(url) => fetch(&client(), url, Some(&entry.sha256)).await?,
            None => {
                return Err(format!(
                    "the installed package of '{id}' ({}) isn't in {}; add the same version again from where it came to restore it",
                    entry.sha256,
                    cache_dir(root).display()
                ));
            }
        },
    };
    let package = package::read_archive(&bytes).map_err(|p| describe(&p))?;
    if package.sha256 != entry.sha256 {
        return Err(format!(
            "the cached package of '{id}' doesn't hash to {}",
            entry.sha256
        ));
    }
    Ok(package)
}

fn config(root: &Path) -> Result<ProjectConfig, String> {
    load_project_config(root)
        .map(Option::unwrap_or_default)
        .map_err(|e| e.to_string())
}

async fn others(root: &Path, config: &ProjectConfig, except: &str) -> Result<Others, String> {
    let mut out = Others::default();
    for (id, entry) in config.templates.iter().filter(|(id, _)| *id != except) {
        out.add(id, entry, &base(root, id, entry).await?);
    }
    Ok(out)
}

/// The project's own files: `happyview.toml` and `src/`.
fn project_files(root: &Path) -> Result<Files, String> {
    let mut files = Files::new();
    if let Ok(bytes) = std::fs::read(root.join(PROJECT_FILE)) {
        files.insert(PROJECT_FILE.to_string(), bytes);
    }
    let names =
        std::fs::read_dir(root).map_err(|e| format!("could not read {}: {e}", root.display()))?;
    for name in names
        .flatten()
        .filter_map(|e| e.file_name().into_string().ok())
    {
        if crate::project::aliases::is_root_config(&name)
            && let Ok(bytes) = std::fs::read(root.join(&name))
        {
            files.insert(name, bytes);
        }
    }
    let src = root.join("src");
    if src.is_dir() {
        let under = crate::project::deploy::bundle::files_under(&src)
            .map_err(|e| format!("could not read {}: {e}", src.display()))?;
        files.extend(under.into_iter().map(|(p, b)| (format!("src/{p}"), b)));
    }
    Ok(files)
}

fn write_files(root: &Path, before: &Files, after: &Files) -> std::io::Result<()> {
    for (path, bytes) in after {
        if before.get(path) != Some(bytes) {
            let target = root.join(path);
            if let Some(parent) = target.parent() {
                std::fs::create_dir_all(parent)?;
            }
            std::fs::write(target, bytes)?;
        }
    }
    for path in before.keys().filter(|p| !after.contains_key(*p)) {
        std::fs::remove_file(root.join(path))?;
    }
    Ok(())
}

fn keep_package(root: &Path, package: &Package) -> std::io::Result<()> {
    let path = cache_path(root, &package.sha256);
    std::fs::create_dir_all(cache_dir(root))?;
    std::fs::write(path, &package.archive)
}

fn report(plan: &Plan, out: &mut dyn Write) {
    for change in &plan.changes {
        let what = match change.action {
            Action::Added => "added",
            Action::Updated => "updated",
            Action::Removed => "removed",
            Action::Adopted => "adopted",
            Action::Shared => "shared",
            Action::Kept => "kept",
            Action::Detached => "detached",
            Action::Marked => "conflict, marked for you to resolve",
        };
        let _ = writeln!(out, "  {what}: {}", change.path);
    }
    for r in &plan.rewritten {
        let imports = if r.imports == 1 { "import" } else { "imports" };
        let _ = writeln!(
            out,
            "  rewrote {} {imports} in {} to relative paths, since the project doesn't map @/",
            r.imports, r.path
        );
    }
    for nsid in &plan.network_added {
        let _ = writeln!(out, "  network lexicon declared: {nsid}");
    }
    for nsid in &plan.network_removed {
        let _ = writeln!(out, "  network lexicon no longer declared: {nsid}");
    }
    for setting in &plan.settings_kept {
        let _ = writeln!(out, "  your value kept: {setting}");
    }
    for breaking in &plan.breaking {
        let _ = writeln!(
            out,
            "  warning: {} changes incompatibly; records already stored may no longer validate",
            breaking.nsid
        );
    }
}

fn refuse(plan: &Plan, out: &mut dyn Write) -> u8 {
    let _ = writeln!(
        out,
        "nothing was changed; settle each of these with --keep, --replace, or --remove:"
    );
    for c in &plan.conflicts {
        let choices: Vec<String> = c
            .choices
            .iter()
            .map(|r| {
                format!(
                    "--{}",
                    serde_json::to_value(r)
                        .ok()
                        .and_then(|v| v.as_str().map(String::from))
                        .unwrap_or_default()
                )
            })
            .collect();
        let why = c.why();
        let _ = writeln!(out, "  {}: {why} ({})", c.path, choices.join(" or "));
    }
    1
}

fn needs(package: &Package, config: &ProjectConfig, out: &mut dyn Write) {
    let named = |id: &str, did: &str| {
        config
            .interpreters
            .values()
            .chain(config.libraries.values())
            .any(|e| e.name == id && e.did == did)
    };
    for (kind, id, req) in package.manifest.requires.all() {
        if !named(id, &req.did) {
            let kind = match kind {
                super::manifest::RequiredKind::Interpreter => "interpreter",
                super::manifest::RequiredKind::Library => "library",
            };
            let _ = writeln!(
                out,
                "  needs the {kind} {id} {} from {}; install it with hpy",
                req.version, req.did
            );
        }
    }
    for (name, variable) in &package.manifest.variables {
        let required = if variable.required {
            "required"
        } else {
            "optional"
        };
        let default = variable
            .default
            .as_deref()
            .map(|d| format!(", default '{d}'"))
            .unwrap_or_default();
        let _ = writeln!(
            out,
            "  set {name} in .env ({required}{default}): {}",
            variable.description
        );
    }
}

/// Apply `plan` to `root`, or refuse it with what needs settling.
fn finish(
    root: &Path,
    before: &Files,
    plan: &Plan,
    keep: Option<&Package>,
    out: &mut dyn Write,
) -> u8 {
    if !plan.is_clean() {
        return refuse(plan, out);
    }
    if let Some(package) = keep
        && let Err(e) = keep_package(root, package)
    {
        let _ = writeln!(
            out,
            "could not keep the package in {}: {e}",
            cache_dir(root).display()
        );
        return 2;
    }
    if let Err(e) = write_files(root, before, &plan.files) {
        let _ = writeln!(out, "could not write the project: {e}");
        return 2;
    }
    report(plan, out);
    0
}

pub async fn add(
    root: &Path,
    origin: &Origin,
    sha256: Option<&str>,
    resolutions: &BTreeMap<String, Resolution>,
    out: &mut dyn Write,
) -> u8 {
    let run = async {
        let config = config(root)?;
        let (package, source) = load(origin, sha256).await?;
        let others = others(root, &config, package.id()).await?;
        let before = project_files(root)?;
        let plan = merge::add(
            &before,
            &package,
            &source,
            &others,
            &Options::new(resolutions, Markers::Write),
        )
        .map_err(|e| e.to_string())?;
        Ok::<_, String>((config, package, before, plan))
    };
    let (config, package, before, plan) = match run.await {
        Ok(found) => found,
        Err(e) => {
            let _ = writeln!(out, "{e}");
            return 2;
        }
    };
    let m = &package.manifest.template;
    if plan.is_clean() {
        let _ = writeln!(out, "added {} {}:", m.id, m.version);
    }
    let code = finish(root, &before, &plan, Some(&package), out);
    if code == 0 {
        needs(&package, &config, out);
    }
    code
}

pub async fn upgrade(
    root: &Path,
    origin: &Origin,
    sha256: Option<&str>,
    resolutions: &BTreeMap<String, Resolution>,
    out: &mut dyn Write,
) -> u8 {
    let run = async {
        let config = config(root)?;
        let (package, source) = load(origin, sha256).await?;
        let id = package.id().to_string();
        let entry = config
            .templates
            .get(&id)
            .ok_or_else(|| format!("'{id}' is not installed; add it instead"))?;
        let base = base(root, &id, entry).await?;
        let others = others(root, &config, &id).await?;
        let before = project_files(root)?;
        let plan = merge::upgrade(
            &before,
            &base,
            &package,
            &source,
            &others,
            &Options::new(resolutions, Markers::Write),
        )
        .map_err(|e| e.to_string())?;
        Ok::<_, String>((config, base, package, before, plan))
    };
    let (config, base, package, before, plan) = match run.await {
        Ok(found) => found,
        Err(e) => {
            let _ = writeln!(out, "{e}");
            return 2;
        }
    };
    if plan.is_clean() {
        let _ = writeln!(
            out,
            "upgraded {} {} to {}:",
            package.id(),
            base.manifest.template.version,
            package.manifest.template.version
        );
    }
    let code = finish(root, &before, &plan, Some(&package), out);
    if code == 0 {
        needs(&package, &config, out);
        if plan.changes.iter().any(|c| c.action == Action::Marked) {
            let _ = writeln!(out, "resolve the conflict markers, then deploy");
        }
    }
    code
}

pub async fn remove(
    root: &Path,
    id: &str,
    keep_files: bool,
    resolutions: &BTreeMap<String, Resolution>,
    out: &mut dyn Write,
) -> u8 {
    let run = async {
        let config = config(root)?;
        let entry = config
            .templates
            .get(id)
            .ok_or_else(|| format!("'{id}' is not installed"))?;
        let base = base(root, id, entry).await?;
        let others = others(root, &config, id).await?;
        let before = project_files(root)?;
        let plan = merge::remove(
            &before,
            &base,
            &others,
            keep_files,
            &Options::new(resolutions, Markers::Refuse),
        )
        .map_err(|e| e.to_string())?;
        Ok::<_, String>((base, before, plan))
    };
    let (base, before, plan) = match run.await {
        Ok(found) => found,
        Err(e) => {
            let _ = writeln!(out, "{e}");
            return 2;
        }
    };
    if plan.is_clean() {
        let _ = writeln!(out, "removed {} {}:", id, base.manifest.template.version);
    }
    let code = finish(root, &before, &plan, None, out);
    if code == 0 {
        let _ = std::fs::remove_file(cache_path(root, &base.sha256));
        if base.manifest.requires.all().next().is_some() || !base.manifest.variables.is_empty() {
            let _ = writeln!(
                out,
                "  the plugins and variables it needed stay; remove them with hpy and from .env if nothing else uses them"
            );
        }
    }
    code
}

pub fn list(root: &Path, out: &mut dyn Write) -> u8 {
    let config = match config(root) {
        Ok(config) => config,
        Err(e) => {
            let _ = writeln!(out, "{e}");
            return 2;
        }
    };
    if config.templates.is_empty() {
        let _ = writeln!(out, "no templates installed");
        return 0;
    }
    for (id, entry) in &config.templates {
        let from = match (&entry.did, &entry.url) {
            (Some(did), _) => format!(
                "{did}{}",
                entry
                    .channel
                    .as_deref()
                    .map(|c| format!(" ({c})"))
                    .unwrap_or_default()
            ),
            (None, Some(url)) => url.clone(),
            (None, None) => "a local package".into(),
        };
        let detached = match entry.detached.len() {
            0 => String::new(),
            1 => ", 1 file detached".into(),
            n => format!(", {n} files detached"),
        };
        let _ = writeln!(out, "{id} {} from {from}{detached}", entry.version);
    }
    0
}

#[cfg(test)]
mod tests;
