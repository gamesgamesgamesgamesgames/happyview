//! Import aliases from the project's `tsconfig.json` or `jsconfig.json`:
//! `compilerOptions.paths` and `baseUrl`, read as TypeScript reads them, so
//! an import the editor resolves is one the runtime resolves too.

use std::path::Path;

use serde::Deserialize;
use serde::de::{Deserializer, MapAccess, Visitor};

use super::deploy::drift::Files;
use super::diagnostic::{Diagnostic, Severity};

/// Tried in this order at the project root; the first that exists is the
/// project's, as it is for `tsserver`.
pub const CONFIG_FILES: [&str; 2] = ["tsconfig.json", "jsconfig.json"];

/// The languages whose imports are aliased: the ones whose editors read the
/// same file.
pub const LANGUAGES: [&str; 2] = ["javascript", "typescript"];

/// Whether `path`, relative to the project root, is a config file that sits
/// beside `happyview.toml` and travels with a deploy: `tsconfig.json`,
/// `jsconfig.json`, or a `tsconfig.<name>.json` or `jsconfig.<name>.json` for
/// one of them to extend.
pub fn is_root_config(path: &str) -> bool {
    if path.contains('/') {
        return false;
    }
    ["tsconfig", "jsconfig"].iter().any(|stem| {
        path.strip_prefix(stem).is_some_and(|rest| {
            rest == ".json"
                || rest
                    .strip_prefix('.')
                    .and_then(|rest| rest.strip_suffix(".json"))
                    .is_some_and(|name| !name.is_empty())
        })
    })
}

/// The alias a project has when no config file declares `paths`, which is
/// also what the dashboard's editor and `hpy`'s scaffold assume.
pub const DEFAULT_PATTERN: &str = "@/*";
const DEFAULT_TARGET: &str = "src/*";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Aliases {
    /// The file read, relative to the project root. `None` when there is
    /// none.
    pub config: Option<String>,
    /// Whether `paths` is [`DEFAULT_PATTERN`]'s, because no file declared any.
    pub default_paths: bool,
    /// The file whose `paths` these are, `config` or one it extends. `None`
    /// for the default.
    pub declared_in: Option<String>,
    /// Whether `config` exists but can't be used, so the default stands in.
    unusable: bool,
    paths: Vec<Mapping>,
    /// Relative to the project root, `""` for the root itself.
    base_url: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Mapping {
    pattern: String,
    /// Each with at most one `*`. Relative to the project root once loaded,
    /// where one may climb out of the project and is refused when it is tried.
    targets: Vec<String>,
}

/// What a specifier names under the aliases, before any file is looked for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Expansion {
    /// The `paths` pattern the specifier matched. `None` when only `baseUrl`
    /// applies, and a miss then is not an error: the name is a library's.
    pub pattern: Option<String>,
    /// Paths under `src/` to look for, in order, without an extension.
    pub inside: Vec<String>,
    /// Targets that land outside `src/`, which are never read.
    pub outside: Vec<String>,
}

impl Aliases {
    pub fn applies_to(language: &str) -> bool {
        LANGUAGES.contains(&language)
    }

    fn fallback(config: Option<String>, base_url: Option<String>) -> Self {
        Self {
            config,
            default_paths: true,
            declared_in: None,
            unusable: false,
            paths: vec![Mapping {
                pattern: DEFAULT_PATTERN.to_string(),
                targets: vec![DEFAULT_TARGET.to_string()],
            }],
            base_url,
        }
    }

    /// Where an alias comes from, as the words that follow its name in a
    /// sentence.
    pub fn origin(&self) -> String {
        match (&self.config, self.default_paths) {
            (Some(config), _) if self.unusable => {
                format!(", the default since {config} can't be used")
            }
            (Some(config), false) => format!(" in {config}"),
            (Some(config), true) => format!(", the default since {config} declares no paths"),
            (None, _) => {
                ", the default since the project has no tsconfig.json or jsconfig.json".to_string()
            }
        }
    }

    /// `baseUrl`, relative to the project root.
    pub fn base_url(&self) -> Option<&str> {
        self.base_url.as_deref()
    }

    /// The directory `paths` targets are relative to, from the project root:
    /// `baseUrl`, else the directory of the file that declared them.
    pub fn targets_base(&self) -> &str {
        self.base_url
            .as_deref()
            .unwrap_or_else(|| self.declared_in.as_deref().map_or("", dir_of))
    }

    /// Whether `paths` declares `pattern` itself.
    pub fn declares(&self, pattern: &str) -> bool {
        self.paths.iter().any(|mapping| mapping.pattern == pattern)
    }

    /// Each pattern with the targets an import can use, relative to the
    /// project root, in the order they are tried. A pattern with none is
    /// left out.
    pub fn usable_paths(&self) -> impl Iterator<Item = (&str, Vec<&str>)> {
        self.paths.iter().filter_map(|mapping| {
            let targets: Vec<&str> = mapping
                .targets
                .iter()
                .map(String::as_str)
                .filter(|target| in_src(&target.replace('*', "x")))
                .collect();
            (!targets.is_empty()).then_some((mapping.pattern.as_str(), targets))
        })
    }

    /// Whether a config turned the aliases off with an empty `paths`.
    pub fn declares_none(&self) -> bool {
        !self.default_paths && self.paths.is_empty()
    }

    /// The paths `specifier` may name: the targets of the `paths` pattern it
    /// matches, then its place under `baseUrl`. `None` when neither applies.
    pub fn expand(&self, specifier: &str) -> Option<Expansion> {
        let matched = self.best_match(specifier);
        if matched.is_none() && self.base_url.is_none() {
            return None;
        }
        let (mut inside, outside): (Vec<String>, Vec<String>) = matched
            .iter()
            .flat_map(|(mapping, captured)| {
                mapping
                    .targets
                    .iter()
                    .map(|target| normalize(&target.replacen('*', captured, 1)))
            })
            .partition(|path| in_src(path));
        // TypeScript's own fallback rather than a target anyone wrote, so a
        // place outside `src/` is passed over without being called refused.
        if let Some(base) = &self.base_url {
            let path = normalize(&join(base, specifier));
            if in_src(&path) {
                inside.push(path);
            }
        }
        Some(Expansion {
            pattern: matched.map(|(mapping, _)| mapping.pattern.clone()),
            inside,
            outside,
        })
    }

    /// An exact pattern first, then the wildcard with the longest prefix,
    /// the first of equals winning: TypeScript's order.
    fn best_match<'a>(&'a self, specifier: &str) -> Option<(&'a Mapping, String)> {
        if let Some(exact) = self.paths.iter().find(|m| m.pattern == specifier) {
            return Some((exact, String::new()));
        }
        let mut best: Option<(&Mapping, usize, String)> = None;
        for mapping in &self.paths {
            let Some((prefix, suffix)) = mapping.pattern.split_once('*') else {
                continue;
            };
            if specifier.len() < prefix.len() + suffix.len()
                || !specifier.starts_with(prefix)
                || !specifier.ends_with(suffix)
            {
                continue;
            }
            if best.as_ref().is_none_or(|(_, len, _)| prefix.len() > *len) {
                let captured = &specifier[prefix.len()..specifier.len() - suffix.len()];
                best = Some((mapping, prefix.len(), captured.to_string()));
            }
        }
        best.map(|(mapping, _, captured)| (mapping, captured))
    }
}

fn in_src(path: &str) -> bool {
    path.strip_prefix("src/")
        .is_some_and(|rest| !rest.is_empty())
}

fn join(dir: &str, path: &str) -> String {
    if dir.is_empty() || path.starts_with('/') {
        path.to_string()
    } else {
        format!("{dir}/{path}")
    }
}

/// `.` and `a/..` folded away. A `..` with nothing left to undo is kept, so a
/// path that climbs out of the project still reads as one, and so is a
/// leading `/`.
fn normalize(path: &str) -> String {
    let mut parts: Vec<&str> = Vec::new();
    for segment in path.split('/') {
        match segment {
            "" | "." => {}
            ".." if parts.last().is_some_and(|last| *last != "..") => {
                parts.pop();
            }
            other => parts.push(other),
        }
    }
    let joined = parts.join("/");
    if path.starts_with('/') {
        format!("/{joined}")
    } else {
        joined
    }
}

fn dir_of(path: &str) -> &str {
    path.rsplit_once('/').map_or("", |(dir, _)| dir)
}

/// The project's aliases and what reading them raised. Where neither the
/// config file nor anything it extends declares `paths`, and where there is
/// no config file, the project has [`DEFAULT_PATTERN`] mapped to `src/*`.
/// `None` only when the config file could not be read, which comes with an
/// error that fails the build: imports would otherwise resolve differently
/// than the editor shows.
pub fn load(root: &Path) -> (Option<Aliases>, Vec<Diagnostic>) {
    load_from(Source::Dir(root))
}

/// [`load`] for the build that must not fail, the one that serves a project
/// at boot: every error a warning, and a config that can't be read leaves
/// the default alias in place, so an instance that served before an upgrade
/// still serves after it. The next check or deploy still refuses the config.
pub fn load_lenient(root: &Path) -> (Aliases, Vec<Diagnostic>) {
    let (aliases, diagnostics) = load(root);
    let mut diagnostics: Vec<Diagnostic> = diagnostics
        .into_iter()
        .map(|d| Diagnostic {
            severity: Severity::Warning,
            ..d
        })
        .collect();
    let aliases = aliases.unwrap_or_else(|| {
        let config = CONFIG_FILES
            .iter()
            .find(|name| root.join(name).is_file())
            .map(|name| name.to_string());
        diagnostics.push(Diagnostic::warning(
            config.as_deref().unwrap_or("the config"),
            format!("can't be used, so imports take the default '{DEFAULT_PATTERN}' alias until it is fixed"),
        ));
        Aliases {
            unusable: config.is_some(),
            ..Aliases::fallback(config, None)
        }
    });
    (aliases, diagnostics)
}

/// [`load`] over a project's files as a bundle holds them.
pub fn load_files(files: &Files) -> (Option<Aliases>, Vec<Diagnostic>) {
    load_from(Source::Files(files))
}

fn load_from(source: Source<'_>) -> (Option<Aliases>, Vec<Diagnostic>) {
    let Some(config) = CONFIG_FILES
        .iter()
        .find(|name| source.exists(name))
        .map(|name| name.to_string())
    else {
        return (Some(Aliases::fallback(None, None)), Vec::new());
    };
    let mut reader = Reader {
        source,
        read: std::collections::HashMap::new(),
        opened: 0,
        stack: Vec::new(),
        diagnostics: Vec::new(),
    };
    let options = reader.read(&config);
    let mut diagnostics = reader.diagnostics;
    let Some(options) = options else {
        return (None, diagnostics);
    };
    let base_url = options.base_url;
    let Some(Declared { file, mappings }) = options.paths else {
        return (Some(Aliases::fallback(Some(config), base_url)), diagnostics);
    };
    let base = base_url
        .clone()
        .unwrap_or_else(|| dir_of(&file).to_string());
    let paths = mappings
        .into_iter()
        .map(|Mapping { pattern, targets }| {
            let targets: Vec<String> = targets
                .iter()
                .map(|target| normalize(&join(&base, target)))
                .collect();
            for target in targets.iter().filter(|t| !in_src(&t.replace('*', "x"))) {
                diagnostics.push(Diagnostic::warning(
                    file.as_str(),
                    format!(
                        "the alias '{pattern}' maps to {target}, which is outside src/; local modules can only come from inside it, so imports never use that target"
                    ),
                ));
            }
            Mapping { pattern, targets }
        })
        .collect();
    (
        Some(Aliases {
            config: Some(config),
            default_paths: false,
            declared_in: Some(file),
            unusable: false,
            paths,
            base_url,
        }),
        diagnostics,
    )
}

/// The most config files one load reads, however its `extends` repeat.
const MAX_CONFIG_FILES: usize = 32;

/// The options one file and everything it extends settle on.
#[derive(Default, Clone)]
struct Options {
    paths: Option<Declared>,
    /// The directory `baseUrl` names, relative to the project root.
    base_url: Option<String>,
}

/// `paths` as one file declared it, its targets as written there.
#[derive(Clone)]
struct Declared {
    file: String,
    mappings: Vec<Mapping>,
}

#[derive(Clone, Copy)]
enum Source<'a> {
    Dir(&'a Path),
    Files(&'a Files),
}

impl Source<'_> {
    fn exists(&self, rel: &str) -> bool {
        match self {
            Source::Dir(root) => root.join(rel).is_file(),
            Source::Files(files) => files.contains_key(rel),
        }
    }

    fn read(&self, rel: &str) -> Result<String, String> {
        match self {
            Source::Dir(root) => std::fs::read_to_string(root.join(rel)).map_err(|e| e.to_string()),
            Source::Files(files) => match files.get(rel) {
                None => Err("no such file".to_string()),
                Some(bytes) => String::from_utf8(bytes.clone()).map_err(|e| e.to_string()),
            },
        }
    }
}

struct Reader<'a> {
    source: Source<'a>,
    /// Each file already read, so a base extended many times is read once.
    read: std::collections::HashMap<String, Option<Options>>,
    /// How many files this load has opened.
    opened: usize,
    /// The files being read, outermost first, to catch a cycle.
    stack: Vec<String>,
    diagnostics: Vec<Diagnostic>,
}

impl Reader<'_> {
    /// `rel` and what it extends merged as TypeScript merges them: each
    /// option whole, the file's own over the last base's over the first's.
    /// `None` when the file could not be read at all.
    fn read(&mut self, rel: &str) -> Option<Options> {
        if self.stack.iter().any(|seen| seen == rel) {
            let chain = self.stack.join(" -> ");
            self.diagnostics.push(Diagnostic::error(
                self.stack.last().map_or(rel, String::as_str),
                format!("extends itself: {chain} -> {rel}"),
            ));
            return None;
        }
        if let Some(options) = self.read.get(rel) {
            return options.clone();
        }
        if self.opened >= MAX_CONFIG_FILES {
            self.diagnostics.push(Diagnostic::error(
                self.stack.last().map_or(rel, String::as_str),
                format!(
                    "extends {rel}, past the {MAX_CONFIG_FILES} config files one project may read; merge some of them"
                ),
            ));
            return None;
        }
        self.opened += 1;
        let options = self.read_file(rel);
        self.read.insert(rel.to_string(), options.clone());
        options
    }

    fn read_file(&mut self, rel: &str) -> Option<Options> {
        let text = match self.source.read(rel) {
            Ok(text) => text,
            Err(e) => {
                self.diagnostics
                    .push(Diagnostic::error(rel, format!("could not be read: {e}")));
                return None;
            }
        };
        let text = text.strip_prefix('\u{feff}').unwrap_or(&text);
        let file: ConfigFile = match serde_json::from_str(&strip_jsonc(text)) {
            Ok(file) => file,
            Err(e) => {
                self.diagnostics.push(
                    Diagnostic::error(rel, format!("is not valid JSON: {e}"))
                        .at_line(u32::try_from(e.line()).ok().filter(|line| *line > 0)),
                );
                return None;
            }
        };

        self.stack.push(rel.to_string());
        let mut merged = Options::default();
        for base in file.extends.into_vec() {
            let Some(path) = self.extended(rel, &base) else {
                continue;
            };
            if let Some(options) = self.read(&path) {
                merged.paths = options.paths.or(merged.paths);
                merged.base_url = options.base_url.or(merged.base_url);
            }
        }
        self.stack.pop();

        let dir = dir_of(rel);
        if let Some(base_url) = file.compiler_options.base_url {
            merged.base_url = Some(normalize(&join(dir, &base_url)));
        }
        if let Some(paths) = file.compiler_options.paths {
            merged.paths = Some(Declared {
                file: rel.to_string(),
                mappings: self.checked_paths(rel, paths.0)?,
            });
        }
        Some(merged)
    }

    /// The project path `base` names when `rel` extends it, if it is one this
    /// build follows: a relative path to a file that stays in the project and
    /// travels with a deploy.
    fn extended(&mut self, rel: &str, base: &str) -> Option<String> {
        if !(base.starts_with("./") || base.starts_with("../")) {
            self.diagnostics.push(Diagnostic::warning(
                rel,
                format!(
                    "extends '{base}', which is not a relative path; only files in the project are followed, so its options are ignored"
                ),
            ));
            return None;
        }
        let path = normalize(&join(dir_of(rel), base));
        let path = if path.ends_with(".json") || self.source.exists(&path) {
            path
        } else {
            format!("{path}.json")
        };
        if !(is_root_config(&path) || in_src(&path)) || path.starts_with("../") {
            self.diagnostics.push(Diagnostic::warning(
                rel,
                format!(
                    "extends '{base}', which is not a file a deploy carries; only a tsconfig.*.json or jsconfig.*.json beside happyview.toml, or a file under src/, is followed, so its options are ignored"
                ),
            ));
            return None;
        }
        Some(path)
    }

    /// Each pattern and target held to TypeScript's rules, every problem
    /// reported. `None` when any is broken.
    fn checked_paths(
        &mut self,
        rel: &str,
        paths: Vec<(String, serde_json::Value)>,
    ) -> Option<Vec<Mapping>> {
        let mut problems = Vec::new();
        let mut out = Vec::new();
        for (pattern, value) in paths {
            if pattern.matches('*').count() > 1 {
                problems.push(format!(
                    "the alias '{pattern}' has more than one '*'; a pattern may have at most one"
                ));
            }
            let serde_json::Value::Array(values) = value else {
                problems.push(format!(
                    "the targets of the alias '{pattern}' must be an array of paths"
                ));
                continue;
            };
            if values.is_empty() {
                problems.push(format!(
                    "the alias '{pattern}' has no targets; give it at least one path"
                ));
            }
            let mut targets = Vec::new();
            for value in values {
                let serde_json::Value::String(target) = value else {
                    problems.push(format!(
                        "a target of the alias '{pattern}' is {value}, not a path"
                    ));
                    continue;
                };
                if target.matches('*').count() > 1 {
                    problems.push(format!(
                        "the target '{target}' of the alias '{pattern}' has more than one '*'; a target may have at most one"
                    ));
                }
                targets.push(target.replace('\\', "/"));
            }
            out.push(Mapping { pattern, targets });
        }
        if problems.is_empty() {
            return Some(out);
        }
        self.diagnostics.extend(
            problems
                .into_iter()
                .map(|problem| Diagnostic::error(rel, format!("compilerOptions.paths: {problem}"))),
        );
        None
    }
}

#[derive(Deserialize)]
struct ConfigFile {
    #[serde(default)]
    extends: Extends,
    #[serde(default, rename = "compilerOptions")]
    compiler_options: CompilerOptions,
}

#[derive(Default, Deserialize)]
#[serde(untagged)]
enum Extends {
    #[default]
    None,
    One(String),
    Many(Vec<String>),
}

impl Extends {
    fn into_vec(self) -> Vec<String> {
        match self {
            Self::None => Vec::new(),
            Self::One(base) => vec![base],
            Self::Many(bases) => bases,
        }
    }
}

#[derive(Default, Deserialize)]
struct CompilerOptions {
    #[serde(default, rename = "baseUrl")]
    base_url: Option<String>,
    #[serde(default)]
    paths: Option<Ordered>,
}

/// `paths` in the order it was written, which breaks a tie between two
/// patterns with the same prefix.
struct Ordered(Vec<(String, serde_json::Value)>);

impl<'de> Deserialize<'de> for Ordered {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct OrderedVisitor;
        impl<'de> Visitor<'de> for OrderedVisitor {
            type Value = Ordered;
            fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
                f.write_str("an object mapping each alias to its targets")
            }
            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Ordered, A::Error> {
                let mut entries = Vec::new();
                while let Some(entry) = map.next_entry()? {
                    entries.push(entry);
                }
                Ok(Ordered(entries))
            }
        }
        deserializer.deserialize_map(OrderedVisitor)
    }
}

/// JSONC as plain JSON: comments and trailing commas blanked out, every line
/// break kept so a parse error still names the right line.
fn strip_jsonc(text: &str) -> String {
    let chars: Vec<char> = text.chars().collect();
    let mut out: Vec<char> = Vec::with_capacity(chars.len());
    let mut i = 0;
    while i < chars.len() {
        match chars[i] {
            '"' => {
                out.push('"');
                i += 1;
                while i < chars.len() {
                    out.push(chars[i]);
                    match chars[i] {
                        '\\' if i + 1 < chars.len() => {
                            out.push(chars[i + 1]);
                            i += 2;
                        }
                        '"' => {
                            i += 1;
                            break;
                        }
                        _ => i += 1,
                    }
                }
            }
            '/' if chars.get(i + 1) == Some(&'/') => {
                while i < chars.len() && chars[i] != '\n' {
                    out.push(' ');
                    i += 1;
                }
            }
            '/' if chars.get(i + 1) == Some(&'*') => {
                out.extend([' ', ' ']);
                i += 2;
                while i < chars.len() && !(chars[i] == '*' && chars.get(i + 1) == Some(&'/')) {
                    out.push(if chars[i] == '\n' { '\n' } else { ' ' });
                    i += 1;
                }
                if i < chars.len() {
                    out.extend([' ', ' ']);
                    i += 2;
                }
            }
            ',' => {
                let next = chars[i + 1..]
                    .iter()
                    .copied()
                    .enumerate()
                    .find(|(_, c)| !c.is_whitespace());
                let trailing = match next {
                    Some((_, '}' | ']')) => true,
                    Some((offset, '/')) => {
                        let rest: String = chars[i + 1 + offset..].iter().collect();
                        strip_jsonc(&rest).trim_start().starts_with(['}', ']'])
                    }
                    _ => false,
                };
                out.push(if trailing { ' ' } else { ',' });
                i += 1;
            }
            c => {
                out.push(c);
                i += 1;
            }
        }
    }
    out.into_iter().collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn project(files: &[(&str, &str)]) -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        for (path, text) in files {
            let target = dir.path().join(path);
            std::fs::create_dir_all(target.parent().unwrap()).unwrap();
            std::fs::write(target, text).unwrap();
        }
        dir
    }

    fn loaded(files: &[(&str, &str)]) -> (Option<Aliases>, Vec<String>) {
        let dir = project(files);
        let (aliases, diagnostics) = load(dir.path());
        (
            aliases,
            diagnostics.iter().map(ToString::to_string).collect(),
        )
    }

    fn aliases(files: &[(&str, &str)]) -> Aliases {
        let (aliases, diagnostics) = loaded(files);
        assert!(diagnostics.is_empty(), "{diagnostics:?}");
        aliases.expect("aliases")
    }

    fn inside(aliases: &Aliases, specifier: &str) -> Vec<String> {
        aliases
            .expand(specifier)
            .map(|e| e.inside)
            .unwrap_or_default()
    }

    #[test]
    fn root_configs_are_the_two_names_and_their_named_variants() {
        for path in [
            "tsconfig.json",
            "jsconfig.json",
            "tsconfig.base.json",
            "jsconfig.app.json",
        ] {
            assert!(is_root_config(path), "{path}");
        }
        for path in [
            "src/tsconfig.json",
            "tsconfig..json",
            "tsconfig.jsonc",
            "mytsconfig.json",
            "tsconfig",
            "package.json",
        ] {
            assert!(!is_root_config(path), "{path}");
        }
    }

    fn at(aliases: &Aliases) -> Option<Expansion> {
        aliases.expand("@/lib/format")
    }

    fn default_expansion() -> Option<Expansion> {
        Some(Expansion {
            pattern: Some(DEFAULT_PATTERN.into()),
            inside: vec!["src/lib/format".into()],
            outside: Vec::new(),
        })
    }

    #[test]
    fn with_no_config_the_default_alias_maps_into_src() {
        let a = aliases(&[]);
        assert!(a.default_paths);
        assert_eq!(a.config, None);
        assert_eq!(at(&a), default_expansion());
        assert_eq!(a.expand("lodash"), None);
        assert_eq!(
            a.origin(),
            ", the default since the project has no tsconfig.json or jsconfig.json"
        );
    }

    #[test]
    fn a_config_declaring_no_paths_gets_the_default_and_keeps_its_base_url() {
        let a = aliases(&[("tsconfig.json", r#"{"compilerOptions":{"strict":true}}"#)]);
        assert!(a.default_paths);
        assert_eq!(at(&a), default_expansion());
        assert_eq!(
            a.origin(),
            ", the default since tsconfig.json declares no paths"
        );

        let a = aliases(&[(
            "jsconfig.json",
            r#"{"compilerOptions":{"baseUrl":"./src"}}"#,
        )]);
        assert!(a.default_paths);
        assert_eq!(a.base_url(), Some("src"));
        assert_eq!(
            inside(&a, "@/lib/format"),
            ["src/lib/format", "src/@/lib/format"]
        );
    }

    #[test]
    fn paths_from_a_base_count_as_declared() {
        let a = aliases(&[
            (
                "tsconfig.base.json",
                r#"{"compilerOptions":{"paths":{"~/*":["src/*"]}}}"#,
            ),
            ("tsconfig.json", r#"{"extends":"./tsconfig.base.json"}"#),
        ]);
        assert!(!a.default_paths);
        assert_eq!(at(&a), None);
    }

    #[test]
    fn empty_paths_turn_the_default_off() {
        let a = aliases(&[("tsconfig.json", r#"{"compilerOptions":{"paths":{}}}"#)]);
        assert!(!a.default_paths);
        assert_eq!(at(&a), None);
    }

    #[test]
    fn usable_paths_leave_out_targets_outside_src() {
        let (aliases, _) = loaded(&[(
            "tsconfig.json",
            r#"{"compilerOptions":{"paths":{"@/*":["src/*","lib/*"],"~out":["lib/*"],"~x":["src/x"]}}}"#,
        )]);
        let aliases = aliases.unwrap();
        let usable: Vec<(&str, Vec<&str>)> = aliases.usable_paths().collect();
        assert_eq!(usable, [("@/*", vec!["src/*"]), ("~x", vec!["src/x"])]);
    }

    #[test]
    fn a_wildcard_captures_and_substitutes_relative_to_the_config() {
        let a = aliases(&[(
            "tsconfig.json",
            r#"{"compilerOptions":{"paths":{"@/*":["./src/*"]}}}"#,
        )]);
        assert_eq!(a.config.as_deref(), Some("tsconfig.json"));
        assert_eq!(
            a.expand("@/lib/format"),
            Some(Expansion {
                pattern: Some("@/*".into()),
                inside: vec!["src/lib/format".into()],
                outside: Vec::new(),
            })
        );
        assert_eq!(a.expand("lodash"), None);
        assert_eq!(a.expand("@other/x"), None);
    }

    #[test]
    fn fallback_targets_are_kept_in_order() {
        let a = aliases(&[(
            "tsconfig.json",
            r#"{"compilerOptions":{"paths":{"~lib/*":["src/generated/*","src/lib/*"]}}}"#,
        )]);
        assert_eq!(
            inside(&a, "~lib/format"),
            ["src/generated/format", "src/lib/format"]
        );
    }

    #[test]
    fn an_exact_pattern_beats_a_wildcard_and_the_longest_prefix_wins() {
        let a = aliases(&[(
            "tsconfig.json",
            r#"{"compilerOptions":{"paths":{
                "*":["src/vendor/*"],
                "@/*":["src/*"],
                "@/lib/*":["src/library/*"],
                "@/lib/format":["src/fmt"]
            }}}"#,
        )]);
        assert_eq!(inside(&a, "@/lib/format"), ["src/fmt"]);
        assert_eq!(inside(&a, "@/lib/parse"), ["src/library/parse"]);
        assert_eq!(inside(&a, "@/jobs/x"), ["src/jobs/x"]);
        assert_eq!(inside(&a, "left-pad"), ["src/vendor/left-pad"]);
    }

    #[test]
    fn a_suffix_must_match_too() {
        let a = aliases(&[(
            "tsconfig.json",
            r#"{"compilerOptions":{"paths":{"~*.data":["src/data/*"]}}}"#,
        )]);
        assert_eq!(inside(&a, "~users.data"), ["src/data/users"]);
        assert_eq!(a.expand("~users"), None);
    }

    #[test]
    fn targets_are_relative_to_base_url_when_there_is_one() {
        let a = aliases(&[(
            "tsconfig.json",
            r#"{"compilerOptions":{"baseUrl":"./src","paths":{"@/*":["*"]}}}"#,
        )]);
        assert_eq!(
            inside(&a, "@/lib/format"),
            ["src/lib/format", "src/@/lib/format"]
        );
    }

    #[test]
    fn base_url_alone_resolves_bare_names_beneath_it_and_a_miss_is_no_error() {
        let a = aliases(&[("jsconfig.json", r#"{"compilerOptions":{"baseUrl":"src"}}"#)]);
        assert_eq!(a.config.as_deref(), Some("jsconfig.json"));
        assert_eq!(
            a.expand("lib/format"),
            Some(Expansion {
                pattern: None,
                inside: vec!["src/lib/format".into()],
                outside: Vec::new(),
            })
        );
    }

    #[test]
    fn tsconfig_wins_over_jsconfig() {
        let a = aliases(&[
            (
                "tsconfig.json",
                r#"{"compilerOptions":{"paths":{"@ts/*":["src/*"]}}}"#,
            ),
            (
                "jsconfig.json",
                r#"{"compilerOptions":{"paths":{"@js/*":["src/*"]}}}"#,
            ),
        ]);
        assert_eq!(a.config.as_deref(), Some("tsconfig.json"));
        assert!(a.expand("@ts/x").is_some());
        assert!(a.expand("@js/x").is_none());
    }

    #[test]
    fn comments_and_trailing_commas_are_allowed() {
        let a = aliases(&[(
            "tsconfig.json",
            "\u{feff}{\n  // the editor's aliases\n  \"compilerOptions\": {\n    /* one */ \"paths\": {\n      \"@/*\": [\"src/*\",], // trailing\n    },\n  },\n}\n",
        )]);
        assert_eq!(inside(&a, "@/x"), ["src/x"]);
    }

    #[test]
    fn comment_markers_inside_strings_are_text() {
        assert_eq!(
            strip_jsonc(r#"{"a":"//not, a comment","b":"/*x*/",}"#),
            r#"{"a":"//not, a comment","b":"/*x*/" }"#
        );
        assert_eq!(strip_jsonc(r#"["\"",]"#), r#"["\"" ]"#);
        assert_eq!(strip_jsonc("[1, // c\n]"), "[1      \n]");
    }

    #[test]
    fn a_parse_error_names_the_file_and_line() {
        let (aliases, diagnostics) = loaded(&[(
            "tsconfig.json",
            "{\n  \"compilerOptions\": {\n    \"paths\": oops\n  }\n}",
        )]);
        assert_eq!(aliases, None);
        assert_eq!(diagnostics.len(), 1, "{diagnostics:?}");
        assert!(
            diagnostics[0].starts_with("tsconfig.json:3: is not valid JSON"),
            "{diagnostics:?}"
        );
    }

    #[test]
    fn extends_inherits_and_the_child_replaces_each_option_whole() {
        let a = aliases(&[
            (
                "tsconfig.base.json",
                r#"{"compilerOptions":{"baseUrl":".","paths":{"@base/*":["src/base/*"]}}}"#,
            ),
            (
                "tsconfig.json",
                r#"{"extends":"./tsconfig.base","compilerOptions":{"paths":{"@/*":["src/*"]}}}"#,
            ),
        ]);
        assert_eq!(a.expand("@base/x").and_then(|e| e.pattern), None);
        assert_eq!(
            a.expand("@/x"),
            Some(Expansion {
                pattern: Some("@/*".into()),
                inside: vec!["src/x".into()],
                outside: Vec::new(),
            })
        );
        assert_eq!(inside(&a, "src/lib/x"), ["src/lib/x"]);
    }

    #[test]
    fn paths_from_a_base_in_src_are_relative_to_that_base() {
        let a = aliases(&[
            (
                "src/config/aliases.json",
                r#"{"compilerOptions":{"paths":{"@/*":["../*"]}}}"#,
            ),
            (
                "tsconfig.json",
                r#"{"extends":["./src/config/aliases.json"]}"#,
            ),
        ]);
        assert_eq!(inside(&a, "@/lib/x"), ["src/lib/x"]);
    }

    #[test]
    fn a_later_base_in_an_array_overrides_an_earlier_one() {
        let a = aliases(&[
            (
                "tsconfig.a.json",
                r#"{"compilerOptions":{"paths":{"@/*":["src/a/*"]}}}"#,
            ),
            (
                "tsconfig.b.json",
                r#"{"compilerOptions":{"paths":{"@/*":["src/b/*"]}}}"#,
            ),
            (
                "tsconfig.json",
                r#"{"extends":["./tsconfig.a.json","./tsconfig.b.json"]}"#,
            ),
        ]);
        assert_eq!(inside(&a, "@/x"), ["src/b/x"]);
    }

    #[test]
    fn a_package_or_an_uncarried_file_is_not_followed() {
        let (aliases, diagnostics) = loaded(&[
            (
                "config/base.json",
                r#"{"compilerOptions":{"paths":{"@c/*":["src/*"]}}}"#,
            ),
            (
                "tsconfig.json",
                r#"{"extends":["@tsconfig/node20/tsconfig.json","./config/base.json","../outside.json"],"compilerOptions":{"paths":{"@/*":["src/*"]}}}"#,
            ),
        ]);
        let aliases = aliases.unwrap();
        assert!(aliases.expand("@c/x").is_none());
        assert_eq!(diagnostics.len(), 3, "{diagnostics:?}");
        assert!(
            diagnostics
                .iter()
                .all(|d| d.starts_with("tsconfig.json: warning: extends '")),
            "{diagnostics:?}"
        );
        assert!(
            diagnostics[0].contains("not a relative path"),
            "{diagnostics:?}"
        );
        assert!(
            diagnostics[1].contains("not a file a deploy carries"),
            "{diagnostics:?}"
        );
    }

    #[test]
    fn a_cycle_is_an_error() {
        let (_, diagnostics) = loaded(&[
            ("tsconfig.json", r#"{"extends":"./tsconfig.a.json"}"#),
            ("tsconfig.a.json", r#"{"extends":"./tsconfig.json"}"#),
        ]);
        assert_eq!(diagnostics.len(), 1, "{diagnostics:?}");
        assert!(
            diagnostics[0]
                .contains("extends itself: tsconfig.json -> tsconfig.a.json -> tsconfig.json"),
            "{diagnostics:?}"
        );
    }

    #[test]
    fn a_missing_base_is_an_error() {
        let (_, diagnostics) =
            loaded(&[("tsconfig.json", r#"{"extends":"./tsconfig.base.json"}"#)]);
        assert_eq!(diagnostics.len(), 1, "{diagnostics:?}");
        assert!(
            diagnostics[0].starts_with("tsconfig.base.json: could not be read"),
            "{diagnostics:?}"
        );
    }

    #[test]
    fn broken_patterns_and_targets_are_each_reported() {
        let (aliases, diagnostics) = loaded(&[(
            "tsconfig.json",
            r#"{"compilerOptions":{"paths":{"@/*/*":["src/*"],"a":"src/a","b":[],"c":[1],"d/*":["src/*/*"]}}}"#,
        )]);
        assert_eq!(aliases, None);
        assert_eq!(diagnostics.len(), 5, "{diagnostics:?}");
        assert!(
            diagnostics
                .iter()
                .all(|d| d.starts_with("tsconfig.json: compilerOptions.paths: ")),
            "{diagnostics:?}"
        );
    }

    #[test]
    fn a_backslash_target_is_read_with_slashes_as_typescript_reads_it() {
        let a = aliases(&[(
            "tsconfig.json",
            r#"{"compilerOptions":{"paths":{"@/*":["src\\lib\\*"]}}}"#,
        )]);
        assert_eq!(a.expand("@/x").unwrap().inside, ["src/lib/x"]);
    }

    #[test]
    fn a_base_extended_many_times_is_read_once() {
        let mut files = vec![(
            "tsconfig.json".to_string(),
            r#"{"extends":["./tsconfig.a.json","./tsconfig.b.json"]}"#.to_string(),
        )];
        for name in ["a", "b"] {
            files.push((
                format!("tsconfig.{name}.json"),
                r#"{"extends":["./tsconfig.c.json","./tsconfig.c.json","./tsconfig.pkg.json"]}"#
                    .to_string(),
            ));
        }
        files.push((
            "tsconfig.c.json".to_string(),
            r#"{"extends":"some-package","compilerOptions":{"paths":{"~/*":["./src/*"]}}}"#
                .to_string(),
        ));
        files.push(("tsconfig.pkg.json".to_string(), "{}".to_string()));
        let refs: Vec<(&str, &str)> = files
            .iter()
            .map(|(p, t)| (p.as_str(), t.as_str()))
            .collect();
        let (aliases, diagnostics) = loaded(&refs);
        assert_eq!(aliases.unwrap().expand("~/x").unwrap().inside, ["src/x"]);
        assert_eq!(diagnostics.len(), 1, "{diagnostics:?}");
    }

    #[test]
    fn a_load_reads_at_most_32_config_files() {
        let mut files: Vec<(String, String)> = (0..40)
            .map(|i| {
                (
                    format!("tsconfig.{i}.json"),
                    format!(r#"{{"extends":"./tsconfig.{}.json"}}"#, i + 1),
                )
            })
            .collect();
        files.push(("tsconfig.40.json".to_string(), "{}".to_string()));
        files.push((
            "tsconfig.json".to_string(),
            r#"{"extends":"./tsconfig.0.json"}"#.to_string(),
        ));
        let refs: Vec<(&str, &str)> = files
            .iter()
            .map(|(p, t)| (p.as_str(), t.as_str()))
            .collect();
        let (_, diagnostics) = loaded(&refs);
        assert_eq!(diagnostics.len(), 1, "{diagnostics:?}");
        assert!(
            diagnostics[0].contains("past the 32 config files one project may read"),
            "{diagnostics:?}"
        );
    }

    #[test]
    fn a_lenient_load_warns_and_keeps_the_default() {
        let dir = project(&[(
            "tsconfig.json",
            r#"{"extends":"./tsconfig.gone.json","compilerOptions":{"paths":{"@/*/*":["src/*"]}}}"#,
        )]);
        let (aliases, diagnostics) = load_lenient(dir.path());
        assert!(!diagnostics.is_empty());
        assert!(diagnostics.iter().all(|d| !d.is_error()), "{diagnostics:?}");
        assert!(
            diagnostics.iter().any(|d| d
                .to_string()
                .contains("imports take the default '@/*' alias")),
            "{diagnostics:?}"
        );
        assert_eq!(aliases.expand("@/x").unwrap().inside, ["src/x"]);
        assert_eq!(
            aliases.origin(),
            ", the default since tsconfig.json can't be used"
        );
    }

    #[test]
    fn a_target_outside_src_is_warned_about_and_never_inside() {
        let (aliases, diagnostics) = loaded(&[(
            "tsconfig.json",
            r#"{"compilerOptions":{"paths":{"@/*":["src/*","lib/*","../*"]}}}"#,
        )]);
        assert_eq!(diagnostics.len(), 2, "{diagnostics:?}");
        assert!(
            diagnostics[0].contains("lib/*, which is outside src/"),
            "{diagnostics:?}"
        );
        assert!(
            diagnostics[1].contains("../*, which is outside src/"),
            "{diagnostics:?}"
        );
        let expansion = aliases.unwrap().expand("@/x").unwrap();
        assert_eq!(expansion.inside, ["src/x"]);
        assert_eq!(expansion.outside, ["lib/x", "../x"]);
    }

    #[test]
    fn a_capture_that_climbs_out_of_src_is_outside() {
        let a = aliases(&[(
            "tsconfig.json",
            r#"{"compilerOptions":{"paths":{"@/*":["src/*"]}}}"#,
        )]);
        let expansion = a.expand("@/../happyview.toml").unwrap();
        assert!(expansion.inside.is_empty());
        assert_eq!(expansion.outside, ["happyview.toml"]);
        assert_eq!(
            a.expand("@/../../etc/passwd").unwrap().outside,
            ["../etc/passwd"]
        );
        assert_eq!(a.expand("@/").unwrap().outside, ["src"]);
    }

    #[test]
    fn an_absolute_target_stays_absolute_and_outside() {
        let (aliases, diagnostics) = loaded(&[(
            "tsconfig.json",
            r#"{"compilerOptions":{"baseUrl":".","paths":{"@/*":["/src/*","src/*"]}}}"#,
        )]);
        assert_eq!(diagnostics.len(), 1, "{diagnostics:?}");
        let expansion = aliases.unwrap().expand("@/x").unwrap();
        assert_eq!(expansion.outside, ["/src/x"]);
        assert_eq!(expansion.inside, ["src/x"]);
    }
}
