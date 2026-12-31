//! A template package: `template.toml`, a `happyview.toml` fragment, the
//! `src/` files it installs, and `tests/` it never installs. Read from a
//! directory or a tar.gz, and checked as it is read.

use std::collections::{BTreeMap, BTreeSet};
use std::io::Read;
use std::path::Path;

use sha2::{Digest, Sha256};

use crate::config::project::{PROJECT_FILE, ProjectConfig, parse_project_config};
use crate::project::Diagnostic;
use crate::project::deploy::drift::Files;

use super::manifest::{self, MANIFEST_FILE, TemplateManifest};

pub const README_FILE: &str = "README.md";
/// `hpy`'s release settings, kept beside a package and never packed.
pub const PUBLISHER_FILE: &str = "hpy.toml";
/// Largest package accepted, compressed.
pub const MAX_PACKAGE_BYTES: usize = 5 * 1024 * 1024;
const MAX_EXPANDED_BYTES: u64 = 50 * 1024 * 1024;
const MAX_ENTRIES: usize = 2_000;
/// Room past the file bytes for tar headers and padding.
const MAX_HEADER_BYTES: u64 = MAX_ENTRIES as u64 * 1536;

/// The `happyview.toml` tables a fragment may hold.
pub const FRAGMENT_TABLES: &[&str] = &[
    "lexicons",
    "scripts",
    "network_lexicons",
    "labels",
    "jobs",
    "caches",
];

/// The directories under `src/` whose files have a role by their path.
const ROLE_DIRS: &[&str] = &[
    "lexicons", "jobs", "labels", "hooks", "identity", "account", "repo",
];

#[derive(Debug, Clone)]
pub struct Package {
    pub manifest: TemplateManifest,
    /// The fragment's text, kept as written so a merge keeps its layout.
    pub fragment: String,
    pub fragment_config: ProjectConfig,
    /// What the install writes into the project, by project path.
    pub files: Files,
    /// `tests/`, by package path.
    pub tests: Files,
    pub readme: Option<String>,
    /// The package as a tar.gz, and its sha256.
    pub archive: Vec<u8>,
    pub sha256: String,
}

impl Package {
    pub fn id(&self) -> &str {
        &self.manifest.template.id
    }

    /// The module directory the template owns.
    pub fn module_dir(&self) -> String {
        module_dir(self.id())
    }

    /// The lexicons the package bundles, by NSID.
    pub fn bundled_lexicons(&self) -> BTreeSet<String> {
        self.files.keys().filter_map(|p| lexicon_id(p)).collect()
    }
}

pub fn module_dir(id: &str) -> String {
    format!("src/lib/templates/{id}/")
}

/// The NSID a project path names when it is a lexicon file.
pub fn lexicon_id(path: &str) -> Option<String> {
    let rest = path.strip_prefix("src/lexicons/")?.strip_suffix(".json")?;
    Some(rest.replace('/', "."))
}

/// Read and check the package in `root`.
pub fn read_dir(root: &Path) -> Result<Package, Vec<Diagnostic>> {
    let mut raw = Files::new();
    let mut problems = Vec::new();
    walk(root, "", &mut raw, &mut problems);
    if !problems.is_empty() {
        return Err(problems);
    }
    let archive = pack(&raw);
    from_files(raw, archive)
}

/// Read and check a package tar.gz. A package whose files all sit under one
/// top directory is read from inside it.
pub fn read_archive(archive: &[u8]) -> Result<Package, Vec<Diagnostic>> {
    if archive.len() > MAX_PACKAGE_BYTES {
        return Err(vec![Diagnostic::error(
            "",
            format!(
                "the package is larger than {} MiB",
                MAX_PACKAGE_BYTES / (1024 * 1024)
            ),
        )]);
    }
    let raw = unpack(archive)?;
    from_files(strip_top_dir(raw), archive.to_vec())
}

fn from_files(mut raw: Files, archive: Vec<u8>) -> Result<Package, Vec<Diagnostic>> {
    let mut problems = Vec::new();
    let manifest = match raw.remove(MANIFEST_FILE) {
        None => {
            return Err(vec![Diagnostic::error(
                MANIFEST_FILE,
                "is missing; every template package has one",
            )]);
        }
        Some(bytes) => match std::str::from_utf8(&bytes) {
            Ok(text) => manifest::parse(text).map_err(|d| vec![d])?,
            Err(_) => return Err(vec![Diagnostic::error(MANIFEST_FILE, "is not UTF-8")]),
        },
    };
    let id = manifest.template.id.clone();

    let fragment = match raw.remove(PROJECT_FILE) {
        None => String::new(),
        Some(bytes) => match String::from_utf8(bytes) {
            Ok(text) => text,
            Err(_) => return Err(vec![Diagnostic::error(PROJECT_FILE, "is not UTF-8")]),
        },
    };
    problems.extend(forbidden_tables(&fragment));
    let fragment_config = match parse_project_config(&fragment, Path::new(PROJECT_FILE)) {
        Ok(config) => config,
        Err(e) => {
            problems.push(Diagnostic::error(PROJECT_FILE, e.to_string()));
            ProjectConfig::default()
        }
    };

    let readme = raw
        .remove(README_FILE)
        .map(|b| String::from_utf8_lossy(&b).into_owned());
    let mut files = Files::new();
    let mut tests = Files::new();
    for (path, bytes) in raw {
        if path.starts_with("tests/") {
            tests.insert(path, bytes);
        } else if path.starts_with("src/") {
            match src_problem(&path, &id) {
                Some(why) => problems.push(Diagnostic::error(path, why)),
                None => {
                    files.insert(path, bytes);
                }
            }
        } else if !is_root_document(&path) {
            let why = outside_why(&path);
            problems.push(Diagnostic::error(path, why));
        }
    }

    let bundled: BTreeSet<String> = files.keys().filter_map(|p| lexicon_id(p)).collect();
    for nsid in manifest.backfill.keys() {
        if !bundled.contains(nsid) && !fragment_config.declares_network_lexicon(nsid) {
            problems.push(Diagnostic::error(
                MANIFEST_FILE,
                format!(
                    "[backfill.\"{nsid}\"] names a lexicon the template neither bundles nor declares"
                ),
            ));
        }
    }
    for path in files.keys() {
        if let Some(nsid) = xrpc_script_nsid(path, &files)
            && !fragment_config.declares_network_lexicon(&nsid)
        {
            problems.push(Diagnostic::error(
                path.clone(),
                format!(
                    "names {nsid}, which the template neither bundles nor declares; add it to [network_lexicons] include, or the file is a module rather than its script"
                ),
            ));
        }
    }
    for nsid in &bundled {
        if fragment_config.declares_network_lexicon(nsid) {
            problems.push(Diagnostic::error(
                format!("src/lexicons/{}.json", nsid.replace('.', "/")),
                format!(
                    "'{nsid}' is also in [network_lexicons] include; declare a published lexicon or bundle your own, not both"
                ),
            ));
        }
    }

    if !problems.is_empty() {
        crate::project::diagnostic::sort(&mut problems);
        return Err(problems);
    }
    let sha256 = hex::encode(Sha256::digest(&archive));
    Ok(Package {
        manifest,
        fragment,
        fragment_config,
        files,
        tests,
        readme,
        archive,
        sha256,
    })
}

/// Why a file under `src/` can't be part of template `id`, if it can't.
fn src_problem(path: &str, id: &str) -> Option<String> {
    let rest = path.strip_prefix("src/")?;
    let first = rest.split('/').next().unwrap_or_default();
    if ROLE_DIRS.contains(&first) && rest.contains('/') {
        return None;
    }
    if let Some(owner) = rest
        .strip_prefix("lib/templates/")
        .and_then(|r| r.split_once('/'))
        .map(|(owner, _)| owner)
    {
        return (owner != id).then(|| {
            format!("is under src/lib/templates/{owner}/, but this template's id is '{id}'")
        });
    }
    Some(format!(
        "is a module outside src/lib/templates/{id}/; a template's shared modules go there so two templates can't collide"
    ))
}

/// The NSID a `src/lexicons/<nsid path>.query.<ext>` or `.procedure.<ext>`
/// file names, when no lexicon file of that name is beside it.
fn xrpc_script_nsid(path: &str, files: &Files) -> Option<String> {
    let rest = path.strip_prefix("src/lexicons/")?;
    let (dir, name) = rest.rsplit_once('/')?;
    let (base, extension) = name.rsplit_once('.')?;
    if crate::project::layout::is_document(extension) {
        return None;
    }
    let (stem, action) = base.rsplit_once('.')?;
    if !matches!(action, "query" | "procedure") {
        return None;
    }
    let segments: Vec<&str> = dir.split('/').chain([stem]).collect();
    if segments.len() < 3 || segments.iter().any(|s| s.is_empty() || s.contains('.')) {
        return None;
    }
    if files.contains_key(&format!("src/lexicons/{dir}/{stem}.json")) {
        return None;
    }
    Some(segments.join("."))
}

fn is_root_document(path: &str) -> bool {
    !path.contains('/')
        && (path.ends_with(".md") || path == "LICENSE" || path.starts_with("LICENSE."))
}

fn outside_why(path: &str) -> String {
    if path.starts_with(".happyview/") {
        "is build output or local state, which a template never carries".into()
    } else if path == ".env" || path.starts_with(".env.") {
        "holds environment values, which a template never carries; declare [variables] in template.toml".into()
    } else {
        "is outside src/ and tests/; a template holds template.toml, happyview.toml, README.md, src/, and tests/".into()
    }
}

/// The instance-level and plugin tables a fragment can't set, each at its
/// line.
fn forbidden_tables(text: &str) -> Vec<Diagnostic> {
    let Ok(doc) = text.parse::<toml_edit::Document<String>>() else {
        return Vec::new();
    };
    doc.as_table()
        .iter()
        .filter(|(key, _)| !FRAGMENT_TABLES.contains(key))
        .map(|(key, _)| {
            let line = doc
                .as_table()
                .key(key)
                .and_then(|k| k.span())
                .map(|span| crate::config::project::line_col(text, span.start).0 as u32);
            let why = match key {
                "interpreters" | "libraries" => format!(
                    "[{key}] can't be set by a template; name the plugins under [requires] in template.toml"
                ),
                "templates" => "[templates] is written by the install, not by a template".into(),
                "modules" => {
                    "[modules] can't be set by a template; compiled modules aren't supported in templates yet".into()
                }
                _ => format!(
                    "[{key}] can't be set by a template; a fragment holds only {}",
                    FRAGMENT_TABLES
                        .iter()
                        .map(|t| format!("[{t}]"))
                        .collect::<Vec<_>>()
                        .join(", ")
                ),
            };
            Diagnostic::error(PROJECT_FILE, why).at_line(line)
        })
        .collect()
}

fn walk(dir: &Path, rel: &str, out: &mut Files, problems: &mut Vec<Diagnostic>) {
    let entries = match std::fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(e) => {
            problems.push(Diagnostic::error(rel, format!("could not be read: {e}")));
            return;
        }
    };
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        if name == ".git" || name == ".DS_Store" || name == ".gitignore" {
            continue;
        }
        // The publisher's `hpy` settings for registry releases, never part
        // of what is installed.
        if rel.is_empty() && name == PUBLISHER_FILE {
            continue;
        }
        let path = if rel.is_empty() {
            name
        } else {
            format!("{rel}/{name}")
        };
        match entry.file_type() {
            Ok(t) if t.is_dir() => walk(&entry.path(), &path, out, problems),
            Ok(t) if t.is_file() => match std::fs::read(entry.path()) {
                Ok(bytes) => {
                    out.insert(path, bytes);
                }
                Err(e) => problems.push(Diagnostic::error(path, format!("could not be read: {e}"))),
            },
            _ => problems.push(Diagnostic::error(
                path,
                "is not a regular file; links are refused",
            )),
        }
    }
}

/// Reads at most `left` bytes, then fails: every byte the tar reader pulls,
/// headers and long names included, counts against the package's limit.
struct Capped<R> {
    inner: R,
    left: u64,
}

impl<R: Read> Read for Capped<R> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        if self.left == 0 {
            return Err(std::io::Error::other(format!(
                "the package expands past {} MiB",
                MAX_EXPANDED_BYTES / (1024 * 1024)
            )));
        }
        let want = buf
            .len()
            .min(usize::try_from(self.left).unwrap_or(usize::MAX));
        let read = self.inner.read(&mut buf[..want])?;
        self.left -= read as u64;
        Ok(read)
    }
}

fn unpack(archive: &[u8]) -> Result<Files, Vec<Diagnostic>> {
    let mut tar = tar::Archive::new(Capped {
        inner: flate2::read::GzDecoder::new(archive),
        left: MAX_EXPANDED_BYTES + MAX_HEADER_BYTES,
    });
    let unreadable = |e: std::io::Error| {
        Diagnostic::error("", format!("the package is not a readable tar.gz: {e}"))
    };
    let entries = tar.entries().map_err(|e| vec![unreadable(e)])?;
    let mut out = Files::new();
    let mut problems = Vec::new();
    let mut expanded: u64 = 0;
    for (count, entry) in entries.enumerate() {
        if count == MAX_ENTRIES {
            problems.push(Diagnostic::error(
                "",
                format!("the package holds more than {MAX_ENTRIES} entries"),
            ));
            break;
        }
        let mut entry = match entry {
            Ok(entry) => entry,
            Err(e) => {
                problems.push(unreadable(e));
                break;
            }
        };
        let kind = entry.header().entry_type();
        if kind.is_dir() || kind.is_pax_global_extensions() || kind.is_pax_local_extensions() {
            continue;
        }
        let raw = String::from_utf8_lossy(&entry.path_bytes()).into_owned();
        let Some(path) = normalize(&raw) else {
            problems.push(Diagnostic::error(raw, "is not a plain relative path"));
            continue;
        };
        if kind != tar::EntryType::Regular {
            problems.push(Diagnostic::error(
                path,
                "is not a regular file; links are refused",
            ));
            continue;
        }
        let size = entry.header().size().unwrap_or(u64::MAX);
        expanded = expanded.saturating_add(size);
        if expanded > MAX_EXPANDED_BYTES {
            problems.push(Diagnostic::error(
                "",
                format!(
                    "the package expands past {} MiB",
                    MAX_EXPANDED_BYTES / (1024 * 1024)
                ),
            ));
            break;
        }
        let mut bytes = Vec::with_capacity(size as usize);
        if let Err(e) = (&mut entry).take(size).read_to_end(&mut bytes) {
            problems.push(unreadable(e));
            break;
        }
        if out.insert(path.clone(), bytes).is_some() {
            problems.push(Diagnostic::error(path, "appears in the package twice"));
        }
    }
    if problems.is_empty() {
        Ok(out)
    } else {
        Err(problems)
    }
}

fn normalize(raw: &str) -> Option<String> {
    let mut path = raw;
    while let Some(rest) = path.strip_prefix("./") {
        path = rest;
    }
    let plain = !path.is_empty()
        && !path.starts_with('/')
        && !path.contains('\\')
        && path
            .split('/')
            .all(|c| !c.is_empty() && c != "." && c != "..");
    plain.then(|| path.to_string())
}

fn strip_top_dir(raw: Files) -> Files {
    if raw.contains_key(MANIFEST_FILE) {
        return raw;
    }
    let tops: BTreeSet<&str> = raw
        .keys()
        .filter_map(|p| p.split_once('/'))
        .map(|(t, _)| t)
        .collect();
    let [top] = tops.into_iter().collect::<Vec<_>>()[..] else {
        return raw;
    };
    let prefix = format!("{top}/");
    if !raw.keys().all(|p| p.starts_with(&prefix)) {
        return raw;
    }
    raw.into_iter()
        .map(|(p, b)| (p[prefix.len()..].to_string(), b))
        .collect::<BTreeMap<_, _>>()
}

/// A tar.gz of `files`, the same bytes for the same files.
pub fn pack(files: &Files) -> Vec<u8> {
    crate::project::deploy::bundle::pack(files)
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    pub(crate) const MANIFEST: &str = "[template]\nid = \"bookmarks\"\nname = \"Bookmarks\"\nversion = \"1.0.0\"\nlicense = \"MIT\"\nhappyview = \">=3.0.0-beta.1\"\n";

    pub(crate) fn package_files(extra: &[(&str, &str)]) -> Files {
        let mut files = Files::from([
            (MANIFEST_FILE.to_string(), MANIFEST.as_bytes().to_vec()),
            (
                PROJECT_FILE.to_string(),
                b"[network_lexicons]\ninclude = [\"community.lexicon.bookmarks.bookmark\"]\n".to_vec(),
            ),
            (README_FILE.to_string(), b"# Bookmarks\n".to_vec()),
            (
                "src/lexicons/dev/happyview/bookmarks/listBookmarks.json".to_string(),
                br#"{"lexicon":1,"id":"dev.happyview.bookmarks.listBookmarks","defs":{"main":{"type":"query"}}}"#.to_vec(),
            ),
            (
                "src/lib/templates/bookmarks/util.lua".to_string(),
                b"return {}\n".to_vec(),
            ),
            ("tests/list.test.lua".to_string(), b"-- test\n".to_vec()),
        ]);
        for (path, text) in extra {
            files.insert(path.to_string(), text.as_bytes().to_vec());
        }
        files
    }

    fn read(files: Files) -> Result<Package, Vec<Diagnostic>> {
        read_archive(&pack(&files))
    }

    fn problems(files: Files) -> Vec<String> {
        read(files)
            .expect_err("the package should be refused")
            .iter()
            .map(|d| d.to_string())
            .collect()
    }

    #[test]
    fn a_valid_package_reads_into_its_parts() {
        let p = read(package_files(&[])).unwrap();
        assert_eq!(p.id(), "bookmarks");
        assert_eq!(
            p.files.keys().collect::<Vec<_>>(),
            [
                "src/lexicons/dev/happyview/bookmarks/listBookmarks.json",
                "src/lib/templates/bookmarks/util.lua"
            ]
        );
        assert_eq!(p.tests.len(), 1);
        assert_eq!(p.readme.as_deref(), Some("# Bookmarks\n"));
        assert!(
            p.fragment_config
                .declares_network_lexicon("community.lexicon.bookmarks.bookmark")
        );
        assert_eq!(
            p.bundled_lexicons().into_iter().collect::<Vec<_>>(),
            ["dev.happyview.bookmarks.listBookmarks"]
        );
        assert_eq!(p.sha256, hex::encode(Sha256::digest(&p.archive)));
    }

    #[test]
    fn a_package_under_one_top_directory_is_read_from_inside_it() {
        let nested: Files = package_files(&[])
            .into_iter()
            .map(|(p, b)| (format!("bookmarks/{p}"), b))
            .collect();
        assert_eq!(read(nested).unwrap().id(), "bookmarks");
    }

    #[test]
    fn a_directory_reads_the_same_as_its_archive() {
        let dir = tempfile::tempdir().unwrap();
        for (path, bytes) in package_files(&[]) {
            let target = dir.path().join(&path);
            std::fs::create_dir_all(target.parent().unwrap()).unwrap();
            std::fs::write(target, bytes).unwrap();
        }
        std::fs::create_dir_all(dir.path().join(".git")).unwrap();
        std::fs::write(dir.path().join(".git/HEAD"), "ref").unwrap();
        std::fs::write(dir.path().join(PUBLISHER_FILE), "[project]\n").unwrap();
        let from_dir = read_dir(dir.path()).unwrap();
        assert_eq!(from_dir.files, read(package_files(&[])).unwrap().files);
        assert_eq!(from_dir.sha256, read(package_files(&[])).unwrap().sha256);
    }

    #[test]
    fn hpy_toml_is_read_only_beside_the_package() {
        let found = problems(package_files(&[(PUBLISHER_FILE, "[project]\n")]));
        assert!(
            found
                .iter()
                .any(|p| p.starts_with("hpy.toml: is outside src/")),
            "{found:?}"
        );
    }

    #[test]
    fn a_forbidden_table_is_named_at_its_line() {
        let mut files = package_files(&[]);
        files.insert(
            PROJECT_FILE.into(),
            b"[network_lexicons]\ninclude = []\n\n[instance]\napp_name = \"x\"\n\n[libraries]\n"
                .to_vec(),
        );
        let found = problems(files);
        assert!(
            found
                .iter()
                .any(|p| p.starts_with("happyview.toml:4: [instance] can't be set by a template")),
            "{found:?}"
        );
        assert!(
            found.iter().any(
                |p| p.starts_with("happyview.toml:7: [libraries] can't be set")
                    && p.contains("[requires]")
            ),
            "{found:?}"
        );
    }

    #[test]
    fn a_query_or_procedure_script_needs_its_network_lexicon_declared() {
        let mut files = package_files(&[
            ("src/lexicons/org/other/getStuff.query.ts", "x"),
            ("src/lexicons/org/other/getStuff.query.md", "x"),
            (
                "src/lexicons/dev/happyview/bookmarks/listBookmarks.query.ts",
                "x",
            ),
        ]);
        let found = problems(files.clone());
        assert_eq!(
            found,
            [
                "src/lexicons/org/other/getStuff.query.ts: names org.other.getStuff, which the template neither bundles nor declares; add it to [network_lexicons] include, or the file is a module rather than its script"
            ],
        );
        files.insert(
            PROJECT_FILE.to_string(),
            b"[network_lexicons]\ninclude = [\"community.lexicon.bookmarks.bookmark\", \"org.other.getStuff\"]\n".to_vec(),
        );
        read(files).unwrap();
    }

    #[test]
    fn a_path_outside_src_is_refused_by_name() {
        let found = problems(package_files(&[
            ("scripts/thing.lua", "x"),
            (".happyview/build/m.wasm", "x"),
            (".env", "A=1"),
        ]));
        assert!(
            found
                .iter()
                .any(|p| p.starts_with("scripts/thing.lua: is outside src/")),
            "{found:?}"
        );
        assert!(
            found
                .iter()
                .any(|p| p.starts_with(".happyview/build/m.wasm: is build output")),
            "{found:?}"
        );
        assert!(
            found
                .iter()
                .any(|p| p.starts_with(".env: holds environment values")),
            "{found:?}"
        );
    }

    #[test]
    fn a_module_outside_the_templates_own_directory_is_refused() {
        let found = problems(package_files(&[("src/lib/util.lua", "return {}")]));
        assert_eq!(
            found,
            [
                "src/lib/util.lua: is a module outside src/lib/templates/bookmarks/; a template's shared modules go there so two templates can't collide"
            ]
        );
    }

    #[test]
    fn a_module_under_another_templates_id_is_an_id_mismatch() {
        let found = problems(package_files(&[("src/lib/templates/other/util.lua", "x")]));
        assert_eq!(
            found,
            [
                "src/lib/templates/other/util.lua: is under src/lib/templates/other/, but this template's id is 'bookmarks'"
            ]
        );
    }

    #[test]
    fn a_bad_version_requirement_reports_the_manifest_line() {
        let mut files = package_files(&[]);
        files.insert(
            MANIFEST_FILE.into(),
            MANIFEST.replace(">=3.0.0-beta.1", "newest").into_bytes(),
        );
        let found = problems(files);
        assert_eq!(found.len(), 1, "{found:?}");
        assert!(found[0].starts_with("template.toml:6: "), "{found:?}");
    }

    #[test]
    fn a_missing_manifest_is_refused() {
        let mut files = package_files(&[]);
        files.remove(MANIFEST_FILE);
        assert_eq!(
            problems(files),
            ["template.toml: is missing; every template package has one"]
        );
    }

    #[test]
    fn a_lexicon_both_bundled_and_declared_is_refused() {
        let mut files = package_files(&[]);
        files.insert(
            PROJECT_FILE.into(),
            b"[network_lexicons]\ninclude = [\"dev.happyview.bookmarks.listBookmarks\"]\n".to_vec(),
        );
        let found = problems(files);
        assert!(
            found[0].contains("declare a published lexicon or bundle your own"),
            "{found:?}"
        );
    }

    #[test]
    fn a_backfill_note_for_an_unknown_lexicon_is_refused() {
        let mut files = package_files(&[]);
        files.insert(
            MANIFEST_FILE.into(),
            format!("{MANIFEST}\n[backfill.\"com.example.nope\"]\nnote = \"x\"\n").into_bytes(),
        );
        assert!(problems(files)[0].contains("neither bundles nor declares"));
    }

    #[test]
    fn a_link_in_the_archive_is_refused() {
        let mut builder = tar::Builder::new(flate2::write::GzEncoder::new(
            Vec::new(),
            flate2::Compression::default(),
        ));
        let mut header = tar::Header::new_gnu();
        header.set_entry_type(tar::EntryType::Symlink);
        header.set_size(0);
        builder
            .append_link(&mut header, "src/lexicons/x.json", "/etc/passwd")
            .unwrap();
        let archive = builder.into_inner().unwrap().finish().unwrap();
        let found = read_archive(&archive).unwrap_err();
        assert!(found[0].message.contains("links are refused"), "{found:?}");
    }

    #[test]
    fn a_package_that_expands_past_the_limit_is_refused_while_reading() {
        let mut builder = tar::Builder::new(flate2::write::GzEncoder::new(
            Vec::new(),
            flate2::Compression::fast(),
        ));
        let name = "a/".repeat(28 * 1024 * 1024);
        let mut header = tar::Header::new_gnu();
        header.set_size(1);
        header.set_mode(0o644);
        builder.append_data(&mut header, &name, &b"x"[..]).unwrap();
        let archive = builder.into_inner().unwrap().finish().unwrap();
        assert!(archive.len() < MAX_PACKAGE_BYTES, "{}", archive.len());
        let found = read_archive(&archive).unwrap_err();
        assert!(found[0].message.contains("expands past"), "{found:?}");
    }
}
