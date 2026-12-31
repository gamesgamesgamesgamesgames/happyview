//! A template's `@/` imports made relative for a project that opted out of
//! the default alias. The rewrite is a pure function of each file's path and
//! text, so the installed base is rewritten the same way before an upgrade
//! or removal compares against it, and a file the operator never touched
//! still reads as untouched.

use std::sync::LazyLock;

use regex::Regex;
use serde::Serialize;

use crate::project::aliases::{self, DEFAULT_PATTERN};
use crate::project::deploy::drift::Files;

use super::package::Package;

const SCRIPT_EXTENSIONS: [&str; 8] = ["js", "mjs", "cjs", "jsx", "ts", "mts", "cts", "tsx"];

/// The `@/` imports one installed file had rewritten.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct RewrittenImports {
    pub path: String,
    pub imports: usize,
}

/// A specifier after `from`, `import`, or `import(`, up to the `@/` that
/// opens it; the closing quote is found by hand.
static IMPORT: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"\b(?:from|import)\s*(?:\(\s*)?(["'])@/"#).expect("a valid pattern")
});

/// Whether `package`'s `@/` imports must become relative in `project`: they
/// would resolve elsewhere or nowhere, and the install won't add the alias.
pub fn needed(project: &Files, package: &Package) -> bool {
    let rewritable = package
        .files
        .iter()
        .any(|(path, bytes)| rewrite(path, bytes).is_some());
    if !rewritable {
        return false;
    }
    let mut trial = project.clone();
    if super::aliases::add_default(&mut trial, &package.files).is_some() {
        return false;
    }
    match aliases::load_files(project) {
        (Some(aliases), _) => !super::aliases::maps_into_src(&aliases),
        (None, _) => true,
    }
}

/// `package` with every `@/` import made relative, and what changed.
pub fn relative(package: &Package) -> (Package, Vec<RewrittenImports>) {
    let mut out = package.clone();
    let mut rewritten = Vec::new();
    for (path, bytes) in &package.files {
        if let Some((text, imports)) = rewrite(path, bytes) {
            out.files.insert(path.clone(), text.into_bytes());
            rewritten.push(RewrittenImports {
                path: path.clone(),
                imports,
            });
        }
    }
    (out, rewritten)
}

/// `base` as `project` holds it: each file the project has in its rewritten
/// form is taken rewritten, so an earlier rewrite doesn't read as an edit.
pub fn as_installed(project: &Files, base: &Package) -> Package {
    let mut out = base.clone();
    for (path, bytes) in &base.files {
        if let Some(text) = installed_form(project, path, bytes) {
            out.files.insert(path.clone(), text);
        }
    }
    out
}

/// `bytes` rewritten, when that is the form `project` holds at `path`.
pub fn installed_form(project: &Files, path: &str, bytes: &[u8]) -> Option<Vec<u8>> {
    let (text, _) = rewrite(path, bytes)?;
    (project.get(path).map(Vec::as_slice) == Some(text.as_bytes())).then(|| text.into_bytes())
}

/// `bytes` with each `@/` import relative to `path`, and how many there
/// were. `None` for a file that isn't a script or has none.
fn rewrite(path: &str, bytes: &[u8]) -> Option<(String, usize)> {
    let extension = path.rsplit_once('.').map(|(_, e)| e)?;
    if !SCRIPT_EXTENSIONS.contains(&extension) {
        return None;
    }
    let text = std::str::from_utf8(bytes).ok()?;
    let prefix = DEFAULT_PATTERN.trim_end_matches('*');
    let mut out = String::with_capacity(text.len());
    let mut copied = 0;
    let mut imports = 0;
    for found in IMPORT.captures_iter(text) {
        let quote = found.get(1).expect("the quote group").as_str();
        let whole = found.get(0).expect("the match");
        let start = whole.end() - prefix.len();
        let Some(length) = text[start..].find([quote.chars().next()?, '\n']) else {
            continue;
        };
        let specifier = &text[start..start + length];
        if !text[start + length..].starts_with(quote) {
            continue;
        }
        out.push_str(&text[copied..start]);
        out.push_str(&relative_path(
            path,
            &format!("src/{}", &specifier[prefix.len()..]),
        ));
        copied = start + length;
        imports += 1;
    }
    if imports == 0 {
        return None;
    }
    out.push_str(&text[copied..]);
    Some((out, imports))
}

/// `target` as a relative import from the file at `from`.
fn relative_path(from: &str, target: &str) -> String {
    let dir: Vec<&str> = from.split('/').collect();
    let dir = &dir[..dir.len() - 1];
    let target: Vec<&str> = target.split('/').collect();
    let common = dir.iter().zip(&target).take_while(|(a, b)| a == b).count();
    let up = dir.len() - common;
    let rest = target[common..].join("/");
    if up == 0 {
        format!("./{rest}")
    } else {
        format!("{}{rest}", "../".repeat(up))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rewritten(path: &str, text: &str) -> Option<(String, usize)> {
        rewrite(path, text.as_bytes())
    }

    #[test]
    fn static_dynamic_and_re_exports_become_relative() {
        let text = "import { a } from \"@/lib/a\";\nimport type { T } from '@/lib/types.ts';\nimport \"@/lib/side\";\nexport * from \"@/lib/all\";\nexport { b } from '@/b';\nconst c = await import(\"@/lib/c\");\nconst d = await import( '@/lib/d' );\n";
        let (out, n) = rewritten("src/lexicons/com/example/hello.ts", text).unwrap();
        assert_eq!(n, 7);
        assert_eq!(
            out,
            "import { a } from \"../../../lib/a\";\nimport type { T } from '../../../lib/types.ts';\nimport \"../../../lib/side\";\nexport * from \"../../../lib/all\";\nexport { b } from '../../../b';\nconst c = await import(\"../../../lib/c\");\nconst d = await import( '../../../lib/d' );\n"
        );
    }

    #[test]
    fn a_file_beside_its_target_gets_a_dot_slash() {
        let (out, _) = rewritten("src/lib/a.js", "import b from '@/lib/b';").unwrap();
        assert_eq!(out, "import b from './b';");
        let (out, _) = rewritten("src/lib/deep/a.js", "import b from '@/lib/b';").unwrap();
        assert_eq!(out, "import b from '../b';");
    }

    #[test]
    fn only_import_specifiers_in_scripts_change() {
        assert_eq!(
            rewritten(
                "src/a.ts",
                "const s = \"@/lib/x\";\nimport x from \"lib.x\";"
            ),
            None
        );
        assert_eq!(rewritten("src/a.lua", "require(\"@/lib/x\")"), None);
        assert_eq!(rewritten("src/a.json", "{\"from\": \"@/x\"}"), None);
        assert_eq!(rewritten("src/a.ts", "import x from \"@/lib/x';"), None);
    }

    #[test]
    fn the_same_text_always_rewrites_the_same_way() {
        let text = "import { a } from \"@/lib/a\";\n";
        let once = rewritten("src/jobs/x.ts", text).unwrap().0;
        assert_eq!(rewritten("src/jobs/x.ts", text).unwrap().0, once);
        assert_eq!(rewritten("src/jobs/x.ts", &once), None);
    }
}
