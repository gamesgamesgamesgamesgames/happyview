//! `happyview template check <dir>` and `happyview template test <dir>`:
//! a package read and checked, then built or tested as the project it would
//! install.

use std::io::Write;
use std::path::{Path, PathBuf};

use crate::cli::TestArgs;
use crate::config::project::PROJECT_FILE;
use crate::project::check::{
    build, load_standalone, plugin_dirs_or_default, plural, print_failed_build,
};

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

/// 0 when the package is valid and builds, 1 when it doesn't, 2 when the
/// check can't run.
pub async fn run(root: &Path, plugin_dirs: &[PathBuf], out: &mut dyn Write) -> u8 {
    let package = match read(root) {
        Ok(package) => package,
        Err(problems) => {
            print_failed_build(&problems, out);
            return 1;
        }
    };
    let dir = match materialize(&package, false) {
        Ok(dir) => dir,
        Err(e) => {
            let _ = writeln!(out, "could not lay the package out to build it: {e}");
            return 2;
        }
    };
    let dirs = plugin_dirs_or_default(plugin_dirs, root);
    let (registry, executor) = match load_standalone(&dirs, out).await {
        Ok(loaded) => loaded,
        Err(code) => return code,
    };
    match build(dir.path(), registry, executor).await {
        Ok(report) => {
            for warning in &report.warnings {
                let _ = writeln!(out, "{warning}");
            }
            let snap = &report.snapshot;
            let m = &package.manifest;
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
                package.fragment_config.network_lexicons.include.len(),
                plural(
                    package.fragment_config.network_lexicons.include.len(),
                    "lexicon",
                    "lexicons"
                ),
            );
            0
        }
        Err(diagnostics) => {
            print_failed_build(&diagnostics, out);
            1
        }
    }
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
