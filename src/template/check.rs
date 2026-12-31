//! `happyview template check <dir>` and `happyview template test <dir>`:
//! a package read and checked, then built or tested as the project it would
//! install.

use std::collections::{BTreeMap, BTreeSet};
use std::io::Write;
use std::path::{Path, PathBuf};

use serde::Serialize;

use crate::cli::TestArgs;
use crate::config::project::PROJECT_FILE;
use crate::project::Diagnostic;
use crate::project::build::BuildReport;
use crate::project::check::{
    build, load_standalone, plugin_dirs_or_default, plural, print_failed_build,
};
use crate::project::outline::JsonDiagnostic;

use super::package::{self, Package};

/// Read a package from a directory, or from a `.tar.gz` file.
pub fn read(path: &Path) -> Result<Package, Vec<crate::project::Diagnostic>> {
    if path.is_dir() {
        return package::read_dir(path);
    }
    match std::fs::read(path) {
        Ok(bytes) => package::read_archive(&bytes),
        Err(e) => Err(vec![crate::project::Diagnostic::error(
            path,
            format!("could not be read: {e}"),
        )]),
    }
}

/// The package as a project directory: its fragment as `happyview.toml`,
/// its `src/`, and, when `with_tests`, its `tests/` laid over `src/`, so a
/// test may bring the lexicons a network declaration stands for.
pub fn materialize(package: &Package, with_tests: bool) -> std::io::Result<tempfile::TempDir> {
    let dir = tempfile::tempdir()?;
    let write = |rel: &str, bytes: &[u8]| -> std::io::Result<()> {
        let target = dir.path().join(rel);
        if let Some(parent) = target.parent() {
            std::fs::create_dir_all(parent)?;
        }
        std::fs::write(target, bytes)
    };
    std::fs::create_dir_all(dir.path().join("src"))?;
    write(PROJECT_FILE, package.fragment.as_bytes())?;
    for (path, bytes) in &package.files {
        write(path, bytes)?;
    }
    if with_tests {
        for (path, bytes) in &package.tests {
            let rel = path.strip_prefix("tests/").unwrap_or(path);
            write(&format!("src/{rel}"), bytes)?;
        }
    }
    Ok(dir)
}

/// A package read, laid out, and built as the project it would install.
enum Built {
    Ok(Box<(Package, BuildReport)>),
    Refused(Vec<Diagnostic>),
    /// Why the build couldn't run, and the exit code.
    CantRun(String, u8),
}

async fn read_and_build(root: &Path, plugin_dirs: &[PathBuf]) -> Built {
    let package = match read(root) {
        Ok(package) => package,
        Err(problems) => return Built::Refused(problems),
    };
    let dir = match materialize(&package, false) {
        Ok(dir) => dir,
        Err(e) => {
            return Built::CantRun(format!("could not lay the package out to build it: {e}"), 2);
        }
    };
    let dirs = plugin_dirs_or_default(plugin_dirs, root);
    let mut why = Vec::new();
    let (registry, executor) = match load_standalone(&dirs, &mut why).await {
        Ok(loaded) => loaded,
        Err(code) => {
            return Built::CantRun(String::from_utf8_lossy(&why).trim_end().to_string(), code);
        }
    };
    match build(dir.path(), registry, executor).await {
        Ok(report) => Built::Ok(Box::new((package, report))),
        Err(diagnostics) => Built::Refused(diagnostics),
    }
}

/// 0 when the package is valid and builds, 1 when it doesn't, 2 when the
/// check can't run.
pub async fn run(root: &Path, plugin_dirs: &[PathBuf], out: &mut dyn Write) -> u8 {
    let (package, report) = match read_and_build(root, plugin_dirs).await {
        Built::Ok(built) => *built,
        Built::Refused(problems) => {
            print_failed_build(&problems, out);
            return 1;
        }
        Built::CantRun(why, code) => {
            let _ = writeln!(out, "{why}");
            return code;
        }
    };
    for warning in &report.warnings {
        let _ = writeln!(out, "{warning}");
    }
    let snap = &report.snapshot;
    let m = &package.manifest;
    let network = package.fragment_config.network_lexicons.include.len();
    let _ = writeln!(
        out,
        "ok: {} {}: {} {}, {} {}, {} {}, {} network {}",
        m.template.id,
        m.template.version,
        snap.lexicons.len(),
        plural(snap.lexicons.len(), "lexicon", "lexicons"),
        snap.scripts.len(),
        plural(snap.scripts.len(), "script", "scripts"),
        snap.modules.len(),
        plural(snap.modules.len(), "module", "modules"),
        network,
        plural(network, "lexicon", "lexicons"),
    );
    0
}

/// What a package holds, as a registry release describes it
/// (`at.happyproto.template.v1`), beside the tar.gz written for it.
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct Packed {
    ok: bool,
    template_id: String,
    name: String,
    version: String,
    happyview: String,
    license: String,
    /// Each required plugin's `software.release.project` at-uri, and its
    /// version requirement.
    requires: BTreeMap<String, String>,
    lexicons: BTreeSet<String>,
    network_lexicons: Vec<String>,
    /// Trigger ids, from the build.
    scripts: Vec<String>,
    variables: Vec<PackedVariable>,
    client_scopes: Vec<String>,
    sha256: String,
    size: usize,
    diagnostics: Vec<JsonDiagnostic>,
}

#[derive(Debug, Serialize)]
struct PackedVariable {
    name: String,
    description: String,
    required: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    default: Option<String>,
}

fn packed(package: &Package, report: &BuildReport) -> Packed {
    let m = &package.manifest;
    Packed {
        ok: true,
        template_id: m.template.id.clone(),
        name: m.template.name.clone(),
        version: m.template.version.to_string(),
        happyview: m.template.happyview.to_string(),
        license: m.template.license.clone(),
        requires: m
            .requires
            .all()
            .map(|(_, id, r)| {
                (
                    format!("at://{}/software.release.project/{id}", r.did),
                    r.version.to_string(),
                )
            })
            .collect(),
        lexicons: package.bundled_lexicons(),
        network_lexicons: package.fragment_config.network_lexicons.include.clone(),
        scripts: report.snapshot.scripts.keys().cloned().collect(),
        variables: m
            .variables
            .iter()
            .map(|(name, v)| PackedVariable {
                name: name.clone(),
                description: v.description.clone(),
                required: v.required,
                default: v.default.clone(),
            })
            .collect(),
        client_scopes: m.clients.scopes.clone(),
        sha256: package.sha256.clone(),
        size: package.archive.len(),
        diagnostics: report.warnings.iter().map(JsonDiagnostic::from).collect(),
    }
}

/// Check and build the package at `root`, write its tar.gz to `file`, and
/// print what it holds as one JSON object; a refusal prints
/// `{ ok: false, diagnostics }`, and a check that can't run
/// `{ ok: false, error }`. Exits as `run` does.
pub async fn pack(root: &Path, file: &Path, plugin_dirs: &[PathBuf], out: &mut dyn Write) -> u8 {
    let cant = |out: &mut dyn Write, error: String| {
        let _ = writeln!(
            out,
            "{}",
            serde_json::json!({ "ok": false, "error": error })
        );
        2
    };
    if inside(file, root) {
        return cant(
            out,
            format!(
                "--out {} is inside the package; write it elsewhere",
                file.display()
            ),
        );
    }
    let (package, report) = match read_and_build(root, plugin_dirs).await {
        Built::Ok(built) => *built,
        Built::Refused(problems) => {
            let diagnostics: Vec<JsonDiagnostic> =
                problems.iter().map(JsonDiagnostic::from).collect();
            let _ = writeln!(
                out,
                "{}",
                serde_json::json!({ "ok": false, "diagnostics": diagnostics })
            );
            return 1;
        }
        Built::CantRun(error, code) => {
            let _ = writeln!(
                out,
                "{}",
                serde_json::json!({ "ok": false, "error": error })
            );
            return code;
        }
    };
    if let Err(e) = write_atomically(file, &package.archive) {
        return cant(out, format!("could not write {}: {e}", file.display()));
    }
    let _ = writeln!(
        out,
        "{}",
        serde_json::to_string(&packed(&package, &report)).expect("the facts serialize")
    );
    0
}

/// Whether `file` would land inside the package directory `root`.
fn inside(file: &Path, root: &Path) -> bool {
    let Ok(root) = root.canonicalize() else {
        return false;
    };
    if !root.is_dir() {
        return false;
    }
    let parent = match file.parent() {
        Some(p) if !p.as_os_str().is_empty() => p,
        _ => Path::new("."),
    };
    parent
        .canonicalize()
        .is_ok_and(|parent| parent.starts_with(&root))
}

/// Writes `bytes` to `file` through a temporary file beside it, so a reader
/// never sees half an archive.
fn write_atomically(file: &Path, bytes: &[u8]) -> std::io::Result<()> {
    let dir = match file.parent() {
        Some(p) if !p.as_os_str().is_empty() => p,
        _ => Path::new("."),
    };
    let mut temp = tempfile::NamedTempFile::new_in(dir)?;
    temp.write_all(bytes)?;
    temp.as_file().sync_all()?;
    temp.persist(file).map_err(|e| e.error)?;
    Ok(())
}

/// Run the package's `tests/` against it, as `happyview test` runs a
/// project's.
pub async fn test(
    root: &Path,
    plugin_dirs: &[PathBuf],
    filter: Option<String>,
    out: &mut (dyn Write + Send),
) -> u8 {
    let package = match read(root) {
        Ok(package) => package,
        Err(problems) => {
            print_failed_build(&problems, out);
            return 1;
        }
    };
    let dir = match materialize(&package, true) {
        Ok(dir) => dir,
        Err(e) => {
            let _ = writeln!(out, "could not lay the package out to test it: {e}");
            return 2;
        }
    };
    let args = TestArgs {
        root: dir.path().to_path_buf(),
        watch: false,
        filter,
        plugin_dirs: plugin_dirs_or_default(plugin_dirs, root),
    };
    crate::testing::runner::run(&args, out).await
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::template::package::tests::package_files;

    fn write_package(dir: &Path, files: &crate::project::deploy::drift::Files) {
        for (path, bytes) in files {
            let target = dir.join(path);
            std::fs::create_dir_all(target.parent().unwrap()).unwrap();
            std::fs::write(target, bytes).unwrap();
        }
    }

    #[tokio::test]
    async fn a_valid_package_checks_ok() {
        let dir = tempfile::tempdir().unwrap();
        let mut files = package_files(&[]);
        files.remove("src/lib/templates/bookmarks/util.lua");
        write_package(dir.path(), &files);
        let mut out = Vec::new();
        let code = run(dir.path(), &[], &mut out).await;
        let text = String::from_utf8(out).unwrap();
        assert_eq!(code, 0, "{text}");
        assert!(
            text.contains(
                "ok: bookmarks 1.0.0: 1 lexicon, 0 scripts, 0 modules, 1 network lexicon"
            ),
            "{text}"
        );
    }

    const PACKED_MANIFEST: &str = "[template]\nid = \"bookmarks\"\nname = \"Bookmarks\"\nversion = \"1.2.0\"\nlicense = \"MIT\"\nhappyview = \">=3.0.0-beta.1\"\n\n[requires.interpreters]\necho = { did = \"did:plc:abc\", version = \">=1.0.0\" }\n\n[variables.BOOKMARKS_SCOPE]\ndescription = \"Whose bookmarks.\"\ndefault = \"all\"\nrequired = true\n\n[clients]\nscopes = [\"include:community.lexicon.bookmarks.authManageBookmarks\"]\n";

    #[tokio::test]
    async fn pack_writes_the_archive_and_prints_what_it_holds() {
        let Some(echo) =
            crate::plugin::loader::built_fixture("interpreter_echo", "wasm32-unknown-unknown")
        else {
            return;
        };
        let dir = tempfile::tempdir().unwrap();
        let mut files = package_files(&[
            (
                "src/lexicons/dev/happyview/bookmarks/listBookmarks.echo",
                "echo",
            ),
            ("template.toml", PACKED_MANIFEST),
            ("hpy.toml", "[project]\nkind = \"social\"\n"),
        ]);
        files.remove("src/lib/templates/bookmarks/util.lua");
        write_package(dir.path(), &files);
        let elsewhere = tempfile::tempdir().unwrap();
        let file = elsewhere.path().join("out.tar.gz");
        let mut out = Vec::new();
        let code = pack(dir.path(), &file, &[echo], &mut out).await;
        let text = String::from_utf8(out).unwrap();
        assert_eq!(code, 0, "{text}");
        let facts: serde_json::Value = serde_json::from_str(&text).unwrap();
        assert_eq!(
            facts,
            serde_json::json!({
                "ok": true,
                "templateId": "bookmarks",
                "name": "Bookmarks",
                "version": "1.2.0",
                "happyview": ">=3.0.0-beta.1",
                "license": "MIT",
                "requires": { "at://did:plc:abc/software.release.project/echo": ">=1.0.0" },
                "lexicons": ["dev.happyview.bookmarks.listBookmarks"],
                "networkLexicons": ["community.lexicon.bookmarks.bookmark"],
                "scripts": ["xrpc.query:dev.happyview.bookmarks.listBookmarks"],
                "variables": [{
                    "name": "BOOKMARKS_SCOPE",
                    "description": "Whose bookmarks.",
                    "required": true,
                    "default": "all",
                }],
                "clientScopes": ["include:community.lexicon.bookmarks.authManageBookmarks"],
                "sha256": facts["sha256"],
                "size": facts["size"],
                "diagnostics": [],
            })
        );
        let archive = std::fs::read(&file).unwrap();
        assert_eq!(facts["size"], archive.len());
        let packaged = package::read_archive(&archive).unwrap();
        assert_eq!(facts["sha256"], packaged.sha256);
        assert_eq!(packaged.manifest.template.version.to_string(), "1.2.0");
    }

    #[tokio::test]
    async fn pack_refuses_an_invalid_package_as_json_and_writes_nothing() {
        let dir = tempfile::tempdir().unwrap();
        write_package(dir.path(), &package_files(&[("notes/x.txt", "x")]));
        let elsewhere = tempfile::tempdir().unwrap();
        let file = elsewhere.path().join("out.tar.gz");
        let mut out = Vec::new();
        let code = pack(dir.path(), &file, &[], &mut out).await;
        let text = String::from_utf8(out).unwrap();
        assert_eq!(code, 1, "{text}");
        let refused: serde_json::Value = serde_json::from_str(&text).unwrap();
        assert_eq!(refused["ok"], false);
        assert_eq!(refused["diagnostics"][0]["path"], "notes/x.txt");
        assert!(!file.exists());
    }

    #[tokio::test]
    async fn pack_refuses_an_out_inside_the_package() {
        let dir = tempfile::tempdir().unwrap();
        write_package(dir.path(), &package_files(&[]));
        let file = dir.path().join("src").join("out.tar.gz");
        let mut out = Vec::new();
        let code = pack(dir.path(), &file, &[], &mut out).await;
        let text = String::from_utf8(out).unwrap();
        assert_eq!(code, 2, "{text}");
        let refused: serde_json::Value = serde_json::from_str(&text).unwrap();
        assert!(
            refused["error"]
                .as_str()
                .unwrap()
                .contains("is inside the package"),
            "{text}"
        );
        assert!(!file.exists());
    }

    #[test]
    fn a_package_checks_with_the_default_alias() {
        let mut files = package_files(&[]);
        files.remove("src/lib/templates/bookmarks/util.lua");
        let dir = tempfile::tempdir().unwrap();
        write_package(dir.path(), &files);
        let project = materialize(&read(dir.path()).unwrap(), false).unwrap();
        let (aliases, diagnostics) = crate::project::aliases::load(project.path());
        assert!(diagnostics.is_empty(), "{diagnostics:?}");
        let aliases = aliases.unwrap();
        assert!(aliases.default_paths);
        assert_eq!(aliases.expand("@/lib/x").unwrap().inside, ["src/lib/x"]);
    }

    #[tokio::test]
    async fn each_refusal_names_its_file() {
        let dir = tempfile::tempdir().unwrap();
        write_package(
            dir.path(),
            &package_files(&[("src/lib/stray.lua", "return 1"), ("notes/x.txt", "x")]),
        );
        let mut out = Vec::new();
        let code = run(dir.path(), &[], &mut out).await;
        let text = String::from_utf8(out).unwrap();
        assert_eq!(code, 1, "{text}");
        assert!(text.contains("notes/x.txt: is outside src/"), "{text}");
        assert!(
            text.contains("src/lib/stray.lua: is a module outside"),
            "{text}"
        );
        assert!(text.ends_with("2 errors\n"), "{text}");
    }

    #[tokio::test]
    async fn a_package_that_does_not_build_reports_the_build() {
        let dir = tempfile::tempdir().unwrap();
        let mut files = package_files(&[]);
        files.remove("src/lib/templates/bookmarks/util.lua");
        files.insert(
            PROJECT_FILE.into(),
            b"[lexicons.\"com.example.gone\"]\nbackfill = true\n".to_vec(),
        );
        write_package(dir.path(), &files);
        let mut out = Vec::new();
        let code = run(dir.path(), &[], &mut out).await;
        let text = String::from_utf8(out).unwrap();
        assert_eq!(code, 1, "{text}");
        assert!(
            text.contains("[lexicons.\"com.example.gone\"] names no lexicon"),
            "{text}"
        );
    }
}
