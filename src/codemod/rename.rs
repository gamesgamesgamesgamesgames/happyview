//! Renames a script's locals out of the way of names the rewrite needs.
//!
//! A v2 script often binds a local with a name v3 gives a library or the
//! contract, such as `local sql = "SELECT ..."` beside a `db.raw` call the
//! rewrite turns into `sql.raw`. The rewrite can't bind `sql` while the script
//! holds it, so it marks the call instead. Renaming a local is always safe when
//! the new name appears nowhere else in the file: every read the local reaches
//! is renamed with it, and nothing else can be captured by the new name. So the
//! rewrite renames such locals and runs again, instead of handing the person a
//! marker for each use.
//!
//! Only locals are renamed: `local` statements, local functions, function
//! parameters and loop variables. A global the script assigns is shared with
//! whatever else reads it, so it stays marked. `handle`'s own parameters are
//! the contract's, and stay as they are.

use std::collections::{BTreeMap, HashSet};

use full_moon::ast::{Ast, Parameter, Prefix, Var};
use full_moon::tokenizer::TokenReference;
use full_moon::visitors::Visitor;

use super::detect::{REMOVED_GLOBALS, end_of, identifier, start_of};

/// A local's new name, when the rewrite needs its old one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Renamed {
    pub from: String,
    pub to: String,
}

/// `source` with every local named in `names` renamed, and what each became.
/// `None` when the script binds none of them as a local.
pub fn rename_locals(
    source: &str,
    ast: &Ast,
    names: &HashSet<String>,
) -> Option<(String, Vec<Renamed>)> {
    let mut scan = Scan {
        names,
        locals: Vec::new(),
        uses: Vec::new(),
        blocks: Vec::new(),
        body_is_handle: false,
    };
    scan.visit_ast(ast);
    if scan.locals.is_empty() {
        return None;
    }

    let taken = identifiers_in(source);
    let mut chosen: BTreeMap<&str, String> = BTreeMap::new();
    for local in &scan.locals {
        if !chosen.contains_key(local.name.as_str()) {
            let to = fresh_name(&local.name, &taken, chosen.values());
            chosen.insert(local.name.as_str(), to);
        }
    }

    // Each name token to rewrite, by where it starts. A declaration is renamed
    // itself, and a read is renamed when the binding it resolves to is one of
    // these locals rather than the host global.
    let mut at: BTreeMap<usize, &str> = BTreeMap::new();
    for local in &scan.locals {
        for &position in &local.declared_at {
            at.insert(position, local.name.as_str());
        }
    }
    for (name, position) in &scan.uses {
        let innermost = scan
            .locals
            .iter()
            .filter(|local| local.name == *name && local.from <= *position && *position < local.to)
            .max_by_key(|local| local.from);
        if innermost.is_some() {
            at.insert(*position, name.as_str());
        }
    }

    let mut out = String::with_capacity(source.len() + at.len() * 8);
    let mut cursor = 0;
    for (&position, &name) in &at {
        // A token is only ever renamed whole, and the parser gave its start.
        if source.get(position..position + name.len()) != Some(name) {
            continue;
        }
        out.push_str(&source[cursor..position]);
        out.push_str(&chosen[name]);
        cursor = position + name.len();
    }
    out.push_str(&source[cursor..]);

    let renamed = chosen
        .into_iter()
        .map(|(from, to)| Renamed {
            from: from.to_string(),
            to,
        })
        .collect();
    Some((out, renamed))
}

/// What to call `name` instead: a name that appears nowhere in the file, in
/// any role, and that v2 or v3 doesn't give a meaning of its own.
fn fresh_name<'a>(
    name: &str,
    taken: &HashSet<&str>,
    already: impl Iterator<Item = &'a String> + Clone,
) -> String {
    let base = match name {
        "sql" => "sql_text".to_string(),
        other => format!("{other}_value"),
    };
    let free = |candidate: &str| {
        !taken.contains(candidate)
            && !REMOVED_GLOBALS.contains(&candidate)
            && !already.clone().any(|used| used == candidate)
    };
    if free(&base) {
        return base;
    }
    (2..)
        .map(|n| format!("{base}{n}"))
        .find(|candidate| free(candidate))
        .expect("an unbounded range finds a free name")
}

/// Every identifier-shaped word in the file, strings and comments included,
/// so a new name can't collide with anything a reader might connect it to.
fn identifiers_in(source: &str) -> HashSet<&str> {
    let mut words = HashSet::new();
    let bytes = source.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i].is_ascii_alphabetic() || bytes[i] == b'_' {
            let start = i;
            while i < bytes.len() && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_') {
                i += 1;
            }
            words.insert(&source[start..i]);
        } else {
            i += 1;
        }
    }
    words
}

struct Local {
    name: String,
    /// The byte range over which this binding is what the name means.
    from: usize,
    to: usize,
    declared_at: Vec<usize>,
}

struct Scan<'a> {
    names: &'a HashSet<String>,
    locals: Vec<Local>,
    /// Every read or write of a bare name, with where its token starts.
    uses: Vec<(String, usize)>,
    blocks: Vec<usize>,
    body_is_handle: bool,
}

impl Scan<'_> {
    fn bind(&mut self, token: &TokenReference, from: usize, to: usize) {
        let Some(name) = identifier(token) else {
            return;
        };
        if !self.names.contains(name) {
            return;
        }
        self.locals.push(Local {
            name: name.to_string(),
            from,
            to,
            declared_at: vec![token_start(token)],
        });
    }

    fn used(&mut self, token: &TokenReference) {
        if let Some(name) = identifier(token)
            && self.names.contains(name)
        {
            self.uses.push((name.to_string(), token_start(token)));
        }
    }

    fn block_end(&self) -> usize {
        self.blocks.last().copied().unwrap_or(usize::MAX)
    }
}

/// Where a token's own text starts, after any leading whitespace or comment.
fn token_start(token: &TokenReference) -> usize {
    token.token().start_position().bytes()
}

// The scopes match `detect::BindingScan`'s, which decides what the rewrite
// treats as bound: a local reaches from the end of its statement to the end
// of its block, a parameter over its function's body, a loop variable over
// its loop's body.
impl Visitor for Scan<'_> {
    fn visit_block(&mut self, node: &full_moon::ast::Block) {
        self.blocks.push(end_of(node).unwrap_or(usize::MAX));
    }

    fn visit_block_end(&mut self, _node: &full_moon::ast::Block) {
        self.blocks.pop();
    }

    fn visit_local_assignment(&mut self, node: &full_moon::ast::LocalAssignment) {
        let from = end_of(node).unwrap_or(0);
        let to = self.block_end();
        for name in node.names() {
            self.bind(name, from, to);
        }
    }

    fn visit_local_function(&mut self, node: &full_moon::ast::LocalFunction) {
        let from = start_of(node).unwrap_or(0);
        let to = self.block_end();
        self.bind(node.name(), from, to);
    }

    fn visit_function_declaration(&mut self, node: &full_moon::ast::FunctionDeclaration) {
        let mut names = node.name().names().iter();
        let first = names.next();
        self.body_is_handle = first.and_then(identifier) == Some("handle")
            && names.next().is_none()
            && node.name().method_name().is_none();
        // `function sql()` assigns the global, which stays as it is; but a
        // `function sql.x()` reads `sql`, which may be a local.
        if let Some(first) = first
            && (node.name().names().len() > 1 || node.name().method_name().is_some())
        {
            self.used(first);
        }
    }

    fn visit_function_body(&mut self, node: &full_moon::ast::FunctionBody) {
        if std::mem::take(&mut self.body_is_handle) {
            return;
        }
        let from = start_of(node).unwrap_or(0);
        let to = end_of(node).unwrap_or(usize::MAX);
        for parameter in node.parameters() {
            if let Parameter::Name(name) = parameter {
                self.bind(name, from, to);
            }
        }
    }

    fn visit_generic_for(&mut self, node: &full_moon::ast::GenericFor) {
        let from = end_of(node.do_token()).unwrap_or(0);
        let to = end_of(node).unwrap_or(usize::MAX);
        for name in node.names() {
            self.bind(name, from, to);
        }
    }

    fn visit_numeric_for(&mut self, node: &full_moon::ast::NumericFor) {
        let from = end_of(node.do_token()).unwrap_or(0);
        let to = end_of(node).unwrap_or(usize::MAX);
        self.bind(node.index_variable(), from, to);
    }

    fn visit_var(&mut self, node: &Var) {
        if let Var::Name(name) = node {
            self.used(name);
        }
    }

    fn visit_prefix(&mut self, node: &Prefix) {
        if let Prefix::Name(name) = node {
            self.used(name);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rename(source: &str, names: &[&str]) -> Option<(String, Vec<Renamed>)> {
        let ast = full_moon::parse(source).unwrap();
        let names = names.iter().map(|n| n.to_string()).collect();
        rename_locals(source, &ast, &names)
    }

    #[test]
    fn a_local_and_every_read_it_reaches_are_renamed() {
        let source = "local sql = \"SELECT 1\"\nprint(sql, #sql)\n";
        let (out, renamed) = rename(source, &["sql"]).unwrap();
        assert_eq!(
            out,
            "local sql_text = \"SELECT 1\"\nprint(sql_text, #sql_text)\n"
        );
        assert_eq!(
            renamed,
            vec![Renamed {
                from: "sql".into(),
                to: "sql_text".into()
            }]
        );
    }

    #[test]
    fn a_read_before_the_local_or_after_its_block_is_the_global() {
        let source = "print(sql)\ndo\n  local sql = sql or 1\n  print(sql)\nend\nprint(sql)\n";
        let (out, _) = rename(source, &["sql"]).unwrap();
        assert_eq!(
            out,
            "print(sql)\ndo\n  local sql_text = sql or 1\n  print(sql_text)\nend\nprint(sql)\n"
        );
    }

    #[test]
    fn parameters_and_loop_variables_are_renamed_within_their_body() {
        let source = "local function f(record)\n  return record.x\nend\nfor _, record in ipairs(t) do\n  g(record)\nend\nfor input = 1, 3 do\n  h(input)\nend\nreturn record\n";
        let (out, _) = rename(source, &["record", "input"]).unwrap();
        assert_eq!(
            out,
            "local function f(record_value)\n  return record_value.x\nend\nfor _, record_value in ipairs(t) do\n  g(record_value)\nend\nfor input_value = 1, 3 do\n  h(input_value)\nend\nreturn record\n"
        );
    }

    #[test]
    fn fields_keys_and_methods_with_the_name_are_left_alone() {
        let source = "local sql = 1\nlocal t = { sql = sql }\nprint(t.sql, t:sql(), sql)\n";
        let (out, _) = rename(source, &["sql"]).unwrap();
        assert_eq!(
            out,
            "local sql_text = 1\nlocal t = { sql = sql_text }\nprint(t.sql, t:sql(), sql_text)\n"
        );
    }

    #[test]
    fn handles_own_parameters_are_the_contracts_and_stay() {
        let source = "function handle(input, ctx)\n  local x = input\nend\n";
        assert!(rename(source, &["input"]).is_none());
    }

    #[test]
    fn a_global_the_script_assigns_is_not_renamed() {
        assert!(rename("sql = 1\nprint(sql)\n", &["sql"]).is_none());
    }

    #[test]
    fn the_new_name_is_one_the_file_never_mentions() {
        let source = "local sql = 1\n-- sql_text is a word in a comment\nprint(sql)\n";
        let (out, _) = rename(source, &["sql"]).unwrap();
        assert!(out.contains("local sql_text2 = 1"), "{out}");
        assert!(out.contains("print(sql_text2)"), "{out}");
    }

    #[test]
    fn an_inner_local_of_the_same_name_shadows_the_outer_one() {
        let source =
            "local sql = 1\nlocal function f()\n  local sql = 2\n  return sql\nend\nreturn sql\n";
        let (out, renamed) = rename(source, &["sql"]).unwrap();
        assert_eq!(
            out,
            "local sql_text = 1\nlocal function f()\n  local sql_text = 2\n  return sql_text\nend\nreturn sql_text\n"
        );
        assert_eq!(renamed.len(), 1);
    }
}
