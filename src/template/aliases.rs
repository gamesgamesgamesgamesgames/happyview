//! The default `@/*` alias kept working through a template install: a
//! project whose tsconfig or jsconfig declares its own `paths` has no
//! default, so the `@/` imports a template ships would find nothing. The
//! alias is written into the file that declares `paths`, its formatting and
//! comments left as they are.

use crate::project::aliases::{self, Aliases, DEFAULT_PATTERN};
use crate::project::deploy::drift::Files;

/// Adds [`DEFAULT_PATTERN`] to the project's `paths` when they don't map it,
/// and names the file it changed. `None` when nothing needs changing, or the
/// config can't be read or edited safely.
pub fn add_default(files: &mut Files, package: &Files) -> Option<String> {
    if !imports_the_alias(package) {
        return None;
    }
    let (Some(before), _) = aliases::load_files(files) else {
        return None;
    };
    if before.default_paths || before.declares_none() || before.declares(DEFAULT_PATTERN) {
        return None;
    }
    let file = before.declared_in.clone()?;
    let target = target(before.targets_base())?;
    let text = std::str::from_utf8(files.get(&file)?).ok()?;
    let edited = insert(text, &format!("\"{DEFAULT_PATTERN}\": [\"{target}\"]"))?;
    let mut after = files.clone();
    after.insert(file.clone(), edited.into_bytes());
    let (Some(aliases), _) = aliases::load_files(&after) else {
        return None;
    };
    if !maps_into_src(&aliases) {
        return None;
    }
    *files = after;
    Some(file)
}

/// Whether a package file names a module through the default alias.
fn imports_the_alias(package: &Files) -> bool {
    let prefix = DEFAULT_PATTERN.trim_end_matches('*');
    package
        .iter()
        .filter(|(path, _)| !path.ends_with(".json"))
        .filter_map(|(_, bytes)| std::str::from_utf8(bytes).ok())
        .any(|text| {
            ['"', '\'', '`']
                .iter()
                .any(|q| text.contains(&format!("{q}{prefix}")))
        })
}

pub(super) fn maps_into_src(aliases: &Aliases) -> bool {
    aliases.expand("@/x").is_some_and(|e| {
        e.pattern.as_deref() == Some(DEFAULT_PATTERN)
            && e.inside.first().map(String::as_str) == Some("src/x")
    })
}

/// `src/*` relative to `base`, a directory under the project root.
fn target(base: &str) -> Option<String> {
    let base: Vec<&str> = base
        .split('/')
        .filter(|s| !s.is_empty() && *s != ".")
        .collect();
    if base.contains(&"..") {
        return None;
    }
    if base.first() == Some(&"src") {
        let up = "../".repeat(base.len() - 1);
        return Some(if up.is_empty() {
            "./*".to_string()
        } else {
            format!("{up}*")
        });
    }
    Some(format!("{}src/*", "../".repeat(base.len())))
}

/// `text` with `entry` first in `compilerOptions.paths`, laid out as the
/// object already is.
fn insert(text: &str, entry: &str) -> Option<String> {
    let open = paths_object(text)?;
    let after = &text[open + 1..];
    let next = skip_trivia(after);
    if after[next..].starts_with('}') {
        return None;
    }
    let edited = if after[..next].contains('\n') {
        let indent: String = after[..next]
            .rsplit('\n')
            .next()
            .unwrap_or("")
            .chars()
            .take_while(|c| *c == ' ' || *c == '\t')
            .collect();
        format!("{}\n{indent}{entry},{}", &text[..=open], after)
    } else {
        let at = open + 1 + next;
        format!("{}{entry}, {}", &text[..at], &text[at..])
    };
    Some(edited)
}

/// The byte offset of the `{` that opens `compilerOptions.paths`.
fn paths_object(text: &str) -> Option<usize> {
    let bytes = text.as_bytes();
    let mut stack: Vec<Option<String>> = Vec::new();
    let mut key: Option<String> = None;
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'"' => {
                let end = string_end(bytes, i)?;
                let value = serde_json::from_str::<String>(&text[i..end]).ok()?;
                let next = end + skip_trivia(&text[end..]);
                if bytes.get(next) == Some(&b':') {
                    key = Some(value);
                    i = next + 1;
                } else {
                    i = end;
                }
                continue;
            }
            b'/' if bytes.get(i + 1) == Some(&b'/') || bytes.get(i + 1) == Some(&b'*') => {
                i += skip_trivia(&text[i..]).max(1);
                continue;
            }
            b'{' | b'[' => {
                let opened = key.take();
                let is_paths = bytes[i] == b'{'
                    && stack.len() == 2
                    && stack[1].as_deref() == Some("compilerOptions")
                    && opened.as_deref() == Some("paths");
                if is_paths {
                    return Some(i);
                }
                stack.push(if bytes[i] == b'{' { opened } else { None });
            }
            b'}' | b']' => {
                stack.pop();
                key = None;
            }
            b',' => key = None,
            _ => {}
        }
        i += 1;
    }
    None
}

/// The offset just past the string that opens at `start`.
fn string_end(bytes: &[u8], start: usize) -> Option<usize> {
    let mut i = start + 1;
    while i < bytes.len() {
        match bytes[i] {
            b'\\' => i += 2,
            b'"' => return Some(i + 1),
            _ => i += 1,
        }
    }
    None
}

/// How many bytes of whitespace and comments `text` starts with.
fn skip_trivia(text: &str) -> usize {
    let bytes = text.as_bytes();
    let mut i = 0;
    loop {
        match (bytes.get(i), bytes.get(i + 1)) {
            (Some(c), _) if c.is_ascii_whitespace() => i += 1,
            (Some(b'/'), Some(b'/')) => {
                i = text[i..].find('\n').map_or(bytes.len(), |n| i + n);
            }
            (Some(b'/'), Some(b'*')) => {
                i = text[i + 2..]
                    .find("*/")
                    .map_or(bytes.len(), |n| i + 2 + n + 2);
            }
            _ => return i,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn files(entries: &[(&str, &str)]) -> Files {
        entries
            .iter()
            .map(|(p, t)| (p.to_string(), t.as_bytes().to_vec()))
            .collect()
    }

    fn importing() -> Files {
        files(&[(
            "src/lib/templates/x/feed.ts",
            "import { COLLECTION } from \"@/lib/templates/x/collection\";\n",
        )])
    }

    fn added(entries: &[(&str, &str)]) -> Option<(String, String)> {
        let mut f = files(entries);
        let path = add_default(&mut f, &importing())?;
        let text = String::from_utf8(f[&path].clone()).unwrap();
        Some((path, text))
    }

    #[test]
    fn nothing_changes_when_the_default_already_applies() {
        assert_eq!(added(&[]), None);
        assert_eq!(added(&[("tsconfig.json", "{}")]), None);
        assert_eq!(
            added(&[(
                "tsconfig.json",
                r#"{ "compilerOptions": { "baseUrl": "." } }"#
            )]),
            None
        );
    }

    #[test]
    fn a_package_that_never_imports_the_alias_changes_nothing() {
        let config = r#"{ "compilerOptions": { "paths": { "~/*": ["src/lib/*"] } } }"#;
        let mut f = files(&[("tsconfig.json", config)]);
        let package = files(&[
            ("src/jobs/a.lua", "local x = require('lib.x')\n"),
            ("src/lexicons/a.json", "{\"x\": \"@/not-an-import\"}"),
        ]);
        assert_eq!(add_default(&mut f, &package), None);
        assert_eq!(f["tsconfig.json"], config.as_bytes());
    }

    #[test]
    fn a_config_that_maps_the_alias_itself_is_left_alone() {
        assert_eq!(
            added(&[(
                "tsconfig.json",
                r#"{ "compilerOptions": { "paths": { "@/*": ["src/lib/*"] } } }"#
            )]),
            None
        );
    }

    #[test]
    fn the_alias_joins_paths_laid_out_over_lines() {
        let text = "{\n  // mine\n  \"compilerOptions\": {\n    \"paths\": {\n      \"~/*\": [\"src/lib/*\"], // utils\n    },\n  },\n}\n";
        let (path, out) = added(&[("tsconfig.json", text)]).unwrap();
        assert_eq!(path, "tsconfig.json");
        assert_eq!(
            out,
            "{\n  // mine\n  \"compilerOptions\": {\n    \"paths\": {\n      \"@/*\": [\"src/*\"],\n      \"~/*\": [\"src/lib/*\"], // utils\n    },\n  },\n}\n"
        );
    }

    #[test]
    fn the_alias_joins_paths_on_one_line() {
        let (_, out) = added(&[(
            "jsconfig.json",
            r#"{"compilerOptions":{"paths":{"~/*":["src/lib/*"]}}}"#,
        )])
        .unwrap();
        assert_eq!(
            out,
            r#"{"compilerOptions":{"paths":{"@/*": ["src/*"], "~/*":["src/lib/*"]}}}"#
        );
    }

    #[test]
    fn empty_paths_are_an_opt_out_left_alone() {
        assert_eq!(
            added(&[("tsconfig.json", r#"{ "compilerOptions": { "paths": {} } }"#)]),
            None
        );
    }

    #[test]
    fn the_target_is_written_relative_to_base_url() {
        let (_, out) = added(&[(
            "tsconfig.json",
            r#"{ "compilerOptions": { "baseUrl": "./src", "paths": { "~/*": ["lib/*"] } } }"#,
        )])
        .unwrap();
        assert!(out.contains(r#""@/*": ["./*"]"#), "{out}");
        let (_, out) = added(&[(
            "tsconfig.json",
            r#"{ "compilerOptions": { "baseUrl": "src/lib", "paths": { "~/*": ["*"] } } }"#,
        )])
        .unwrap();
        assert!(out.contains(r#""@/*": ["../*"]"#), "{out}");
    }

    #[test]
    fn the_file_that_declares_paths_is_the_one_changed() {
        let base = "{ \"compilerOptions\": { \"paths\": { \"~/*\": [\"./src/lib/*\"] } } }";
        let (path, out) = added(&[
            ("tsconfig.json", r#"{ "extends": "./tsconfig.base.json" }"#),
            ("tsconfig.base.json", base),
        ])
        .unwrap();
        assert_eq!(path, "tsconfig.base.json");
        assert!(out.contains(r#""@/*": ["src/*"]"#), "{out}");
    }

    #[test]
    fn keys_in_strings_and_comments_and_other_objects_are_not_paths() {
        let text = r#"{
  "references": [{ "paths": {} }],
  /* "compilerOptions": { "paths": { */
  "compilerOptions": { "note": "\"paths\": {", "paths": { "~/*": ["src/lib/*"] } }
}"#;
        let (_, out) = added(&[("tsconfig.json", text)]).unwrap();
        assert!(
            out.contains(r#""paths": { "@/*": ["src/*"], "~/*": ["src/lib/*"] }"#),
            "{out}"
        );
        assert!(out.contains(r#""references": [{ "paths": {} }]"#), "{out}");
    }

    #[test]
    fn a_config_that_cannot_be_read_is_left_alone() {
        assert_eq!(added(&[("tsconfig.json", "{ nope")]), None);
    }
}
