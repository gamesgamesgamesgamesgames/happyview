//! A dashboard edit to a resource the deployed project defines.
//!
//! The project stays the one source of truth: the edit is made to the
//! bundle's own files (the resource's file, or its key in `happyview.toml`),
//! and the result is built, stored and served exactly as a deploy would be.
//! `happyview.toml` is edited in place, so its comments and layout survive
//! for `hpy happyview sync` to bring back.
//!
//! Two writers never lose each other's work. Within one process the install
//! turn orders them; across processes a stored row names the one it
//! replaced, a second successor to the same row is refused, and the edit
//! starts again from the row that won.

use std::path::PathBuf;

use serde::Serialize;
use sha2::{Digest, Sha256};

use crate::AppState;
use crate::config::project::PROJECT_FILE;
use crate::error::AppError;
use crate::project::snapshot::ScriptBody;
use crate::project::{Diagnostic, ProjectSnapshot};

use super::changes::Changes;
use super::drift::{self, Edit, Files, Kind};
use super::store::{self, NewDeployment, Origin, SaveError};
use super::{DeployError, Problem, boot, bundle, problems, serve, stage};

/// How many times an edit starts again after losing a race.
const ATTEMPTS: usize = 5;

/// A lexicon's settings as an edit names them. `None` leaves one alone.
#[derive(Debug, Clone, Default)]
pub struct LexiconSettings {
    pub backfill: Option<bool>,
    /// `Some(None)` removes the cost.
    pub token_cost: Option<Option<u32>>,
    pub indexed: Option<bool>,
    pub rate_limited: Option<bool>,
}

#[derive(Debug, Clone)]
pub enum ProjectEdit {
    /// Replace the document and change the settings given.
    Lexicon {
        id: String,
        document: Option<serde_json::Value>,
        settings: LexiconSettings,
    },
    RemoveLexicon {
        id: String,
    },
    /// Replace the source and change the description given. `language`,
    /// when given, must be the file's own.
    Script {
        id: String,
        language: Option<String>,
        body: Option<String>,
        /// `Some(None)` removes the description.
        description: Option<Option<String>>,
    },
    RemoveScript {
        id: String,
    },
    /// Take an NSID out of `[network_lexicons] include`.
    RemoveNetworkLexicon {
        nsid: String,
    },
    /// Take a DID out of `[labels] subscribe`.
    RemoveLabeler {
        did: String,
    },
    /// Several edits, stored as one revision.
    All(Vec<ProjectEdit>),
}

#[derive(Debug, Serialize)]
pub struct EditReport {
    pub sha256: String,
    pub changes: Changes,
    pub backfills: Vec<String>,
    pub warnings: Vec<Problem>,
    /// Where this edit wrote.
    pub edited: Vec<Edit>,
}

#[derive(Debug)]
pub enum EditError {
    /// The instance serves `HAPPYVIEW_PROJECT`, whose files are on disk.
    FromFile(PathBuf),
    NotFound(String),
    /// The edit asks for something a project file cannot hold.
    Refused(String),
    /// The project would not build with the edit, so nothing changed.
    Invalid(Vec<Diagnostic>),
    /// Other writers kept landing first.
    Busy,
    /// The caller may not do what the edit would set off.
    Forbidden(String),
    Internal(String),
}

impl From<EditError> for AppError {
    fn from(e: EditError) -> Self {
        match e {
            EditError::FromFile(root) => AppError::Conflict(format!(
                "this instance serves the project at {} (HAPPYVIEW_PROJECT), so it is changed by editing those files, not here",
                root.display()
            )),
            EditError::NotFound(m) => AppError::NotFound(m),
            EditError::Refused(m) => AppError::BadRequest(m),
            EditError::Invalid(found) => AppError::InvalidProject {
                message: "the project would not build with this change, so nothing was changed"
                    .into(),
                problems: serde_json::to_value(problems(&found)).unwrap_or_default(),
            },
            EditError::Forbidden(m) => AppError::Forbidden(m),
            EditError::Busy => AppError::Conflict(
                "the project kept changing while this edit was being saved; try again".into(),
            ),
            EditError::Internal(m) => AppError::Internal(m),
        }
    }
}

impl From<DeployError> for EditError {
    fn from(e: DeployError) -> Self {
        match e {
            DeployError::FromFile(root) => EditError::FromFile(root),
            DeployError::Invalid(found) => EditError::Invalid(found),
            DeployError::Internal(m) => EditError::Internal(m),
            other => EditError::Internal(format!("{other:?}")),
        }
    }
}

/// Make `edit` to the deployed project, as `by`. `may_backfill` is whether
/// `by` holds `backfills:create`: an edit that would start a backfill the
/// project declares is refused without it, since the backfill would start
/// from this edit or, failing that, at the next boot.
pub async fn edit(
    state: &AppState,
    edit: &ProjectEdit,
    by: &str,
    may_backfill: bool,
) -> Result<EditReport, EditError> {
    if let Some(root) = &state.config.project_root {
        return Err(EditError::FromFile(root.clone()));
    }
    for _ in 0..ATTEMPTS {
        let turn = boot::install_turn().await;
        let current = store::current(&state.db, state.db_backend)
            .await
            .map_err(|e| EditError::Internal(format!("could not read the deployed project: {e}")))?
            .ok_or_else(|| EditError::NotFound("no project has been deployed".into()))?;
        let archive = store::archive(&state.db, state.db_backend, current.id)
            .await
            .map_err(|e| EditError::Internal(format!("could not read the deployed project: {e}")))?
            .ok_or_else(|| EditError::Internal("the deployed project went missing".into()))?;
        let mut files = bundle::files(&archive).map_err(EditError::Invalid)?;
        // Paths and current values come from the snapshot of the row being
        // edited. This process serves it unless another one stored a newer
        // row, which is then built here to read them from.
        let snapshot = if super::served_sha().as_deref() == Some(current.sha256.as_str()) {
            state.project.load_full()
        } else {
            let dir = super::unpack(bytes::Bytes::from(archive.clone())).await?;
            std::sync::Arc::new(
                crate::project::build_snapshot(state, dir.path(), Default::default())
                    .await
                    .map_err(EditError::Invalid)?
                    .snapshot,
            )
        };
        let now = crate::db::now_rfc3339();
        let edited = apply(&mut files, &snapshot, edit, &now, by)?;
        // Nothing to write: answer without storing a revision that changes
        // nothing, which would still read as a dashboard edit.
        if edited.is_empty() {
            return Ok(EditReport {
                sha256: current.sha256,
                changes: Changes::default(),
                backfills: Vec::new(),
                warnings: Vec::new(),
                edited,
            });
        }

        let packed = bundle::pack(&files);
        let sha256 = hex::encode(Sha256::digest(&packed));
        let staged = stage(state, bytes::Bytes::from(packed.clone())).await?;
        if !may_backfill {
            let would = boot::declared_backfills(state, &staged.report.snapshot).await;
            if !would.is_empty() {
                return Err(EditError::Forbidden(format!(
                    "this change would start a backfill of {}, which needs the backfills:create permission",
                    would.join(", ")
                )));
            }
        }
        let all_edits = drift::accumulate(&current.edited, edited.clone());
        match store::save(
            &state.db,
            state.db_backend,
            NewDeployment {
                sha256: &sha256,
                bundle: &packed,
                deployed_by: by,
                origin: Origin::Dashboard,
                edited: &all_edits,
                plugins: None,
                parent: Some(current.id),
            },
        )
        .await
        {
            Ok(_) => {}
            Err(SaveError::Raced) => {
                drop(turn);
                continue;
            }
            Err(SaveError::Db(e)) => {
                return Err(EditError::Internal(format!(
                    "could not store the project: {e}"
                )));
            }
        }
        let changes = staged.changes.clone();
        let served = serve(state, staged, &sha256, turn).await;
        return Ok(EditReport {
            sha256,
            changes,
            backfills: served.backfills,
            warnings: problems(&served.warnings),
            edited,
        });
    }
    Err(EditError::Busy)
}

/// Make `edit` to `files` and answer where it wrote. Pure, so every edit is
/// tested without an instance.
pub fn apply(
    files: &mut Files,
    snapshot: &ProjectSnapshot,
    edit: &ProjectEdit,
    at: &str,
    by: &str,
) -> Result<Vec<Edit>, EditError> {
    if let ProjectEdit::All(edits) = edit {
        let mut out = Vec::new();
        for e in edits {
            out.extend(apply(files, snapshot, e, at, by)?);
        }
        return Ok(out);
    }
    let mut toml = ProjectToml::read(files)?;
    let mut out = Vec::new();
    let mut wrote = |kind: Kind, id: &str, path: &str, key: Vec<String>| {
        out.push(Edit {
            kind,
            id: id.to_string(),
            path: path.to_string(),
            key,
            at: at.to_string(),
            by: by.to_string(),
        })
    };
    match edit {
        ProjectEdit::Lexicon {
            id,
            document,
            settings,
        } => {
            let lexicon = snapshot.lexicons.get(id).ok_or_else(|| {
                EditError::NotFound(format!("the project defines no lexicon '{id}'"))
            })?;
            let path = crate::catalog::path_string(&lexicon.path);
            if let Some(document) = document {
                if document.get("id").and_then(|v| v.as_str()) != Some(id.as_str()) {
                    return Err(EditError::Refused(format!(
                        "the document's id must stay '{id}', which its file path names"
                    )));
                }
                let same = files
                    .get(&path)
                    .and_then(|b| serde_json::from_slice::<serde_json::Value>(b).ok())
                    .is_some_and(|stored| &stored == document);
                if !same {
                    let text = ordered_json(document, files.get(&path).map(Vec::as_slice));
                    files.insert(path.clone(), text.into_bytes());
                    wrote(Kind::Lexicon, id, &path, Vec::new());
                }
            }
            let mut setting = |field: &str, value: Option<toml_edit::Value>| {
                toml.set("lexicons", id, field, value);
                wrote(
                    Kind::Lexicon,
                    id,
                    PROJECT_FILE,
                    drift::toml_key("lexicons", id, field),
                );
            };
            if let Some(v) = settings.backfill.filter(|v| *v != lexicon.backfill) {
                setting("backfill", Some(v.into()));
            }
            if let Some(v) = settings.indexed.filter(|v| *v != lexicon.indexed) {
                setting("indexed", Some(v.into()));
            }
            if let Some(v) = settings
                .rate_limited
                .filter(|v| *v != lexicon.parsed.rate_limited)
            {
                setting("rate_limited", Some(v.into()));
            }
            if let Some(v) = settings
                .token_cost
                .filter(|v| *v != lexicon.parsed.token_cost)
            {
                setting("token_cost", v.map(|c| i64::from(c).into()));
            }
        }
        ProjectEdit::RemoveLexicon { id } => {
            let lexicon = snapshot.lexicons.get(id).ok_or_else(|| {
                EditError::NotFound(format!("the project defines no lexicon '{id}'"))
            })?;
            let path = crate::catalog::path_string(&lexicon.path);
            files.remove(&path);
            wrote(Kind::Lexicon, id, &path, Vec::new());
            if toml.remove_table("lexicons", id) {
                wrote(
                    Kind::Lexicon,
                    id,
                    PROJECT_FILE,
                    vec!["lexicons".into(), id.clone()],
                );
            }
        }
        ProjectEdit::Script {
            id,
            language,
            body,
            description,
        } => {
            let script = snapshot.scripts.get(id).ok_or_else(|| {
                EditError::NotFound(format!("the project defines no script '{id}'"))
            })?;
            let path = crate::catalog::path_string(&script.path);
            let source = match &script.body {
                ScriptBody::Source { source, .. } => source.clone(),
                ScriptBody::Module { .. } => {
                    return Err(EditError::Refused(format!(
                        "'{id}' is a handler of a compiled module, whose source this instance does not have; change it in the project and deploy"
                    )));
                }
            };
            if let Some(language) = language.as_deref()
                && language != script.language_id
            {
                return Err(EditError::Refused(format!(
                    "{path} is {}; a project script's language is its file's extension",
                    script.language_id
                )));
            }
            if let Some(body) = body.as_deref().filter(|b| *b != &*source) {
                files.insert(path.clone(), body.as_bytes().to_vec());
                wrote(Kind::Script, id, &path, Vec::new());
            }
            if let Some(d) = description {
                let d = d.as_deref().filter(|s| !s.is_empty());
                if d != script.description.as_deref() {
                    toml.set("scripts", id, "description", d.map(Into::into));
                    wrote(
                        Kind::Script,
                        id,
                        PROJECT_FILE,
                        drift::toml_key("scripts", id, "description"),
                    );
                }
            }
        }
        ProjectEdit::RemoveScript { id } => {
            let script = snapshot.scripts.get(id).ok_or_else(|| {
                EditError::NotFound(format!("the project defines no script '{id}'"))
            })?;
            if matches!(script.body, ScriptBody::Module { .. }) {
                return Err(EditError::Refused(format!(
                    "'{id}' is a handler of a compiled module; remove it from the project and deploy"
                )));
            }
            let path = crate::catalog::path_string(&script.path);
            files.remove(&path);
            wrote(Kind::Script, id, &path, Vec::new());
            if toml.remove_table("scripts", id) {
                wrote(
                    Kind::Script,
                    id,
                    PROJECT_FILE,
                    vec!["scripts".into(), id.clone()],
                );
            }
        }
        ProjectEdit::RemoveNetworkLexicon { nsid } => {
            if !toml.remove_member("network_lexicons", "include", nsid) {
                return Err(EditError::NotFound(format!(
                    "'{nsid}' is not in [network_lexicons] include"
                )));
            }
            wrote(
                Kind::NetworkLexicon,
                nsid,
                PROJECT_FILE,
                vec!["network_lexicons".into(), "include".into()],
            );
        }
        ProjectEdit::All(_) => unreachable!("handled above"),
        ProjectEdit::RemoveLabeler { did } => {
            if !toml.remove_member("labels", "subscribe", did) {
                return Err(EditError::NotFound(format!(
                    "'{did}' is not in [labels] subscribe"
                )));
            }
            wrote(
                Kind::Labeler,
                did,
                PROJECT_FILE,
                vec!["labels".into(), "subscribe".into()],
            );
        }
    }
    if toml.changed {
        files.insert(PROJECT_FILE.to_string(), toml.doc.to_string().into_bytes());
    }
    Ok(out)
}

/// The key order of a JSON document's objects, as written.
#[derive(Debug, Default)]
enum KeyOrder {
    Object(Vec<(String, KeyOrder)>),
    Array(Vec<KeyOrder>),
    #[default]
    Leaf,
}

impl<'de> serde::Deserialize<'de> for KeyOrder {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct Visit;
        impl<'de> serde::de::Visitor<'de> for Visit {
            type Value = KeyOrder;
            fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
                f.write_str("JSON")
            }
            fn visit_map<A: serde::de::MapAccess<'de>>(
                self,
                mut m: A,
            ) -> Result<KeyOrder, A::Error> {
                let mut keys = Vec::new();
                while let Some((k, v)) = m.next_entry::<String, KeyOrder>()? {
                    keys.push((k, v));
                }
                Ok(KeyOrder::Object(keys))
            }
            fn visit_seq<A: serde::de::SeqAccess<'de>>(
                self,
                mut s: A,
            ) -> Result<KeyOrder, A::Error> {
                let mut items = Vec::new();
                while let Some(v) = s.next_element::<KeyOrder>()? {
                    items.push(v);
                }
                Ok(KeyOrder::Array(items))
            }
            fn visit_bool<E>(self, _: bool) -> Result<KeyOrder, E> {
                Ok(KeyOrder::Leaf)
            }
            fn visit_i64<E>(self, _: i64) -> Result<KeyOrder, E> {
                Ok(KeyOrder::Leaf)
            }
            fn visit_u64<E>(self, _: u64) -> Result<KeyOrder, E> {
                Ok(KeyOrder::Leaf)
            }
            fn visit_f64<E>(self, _: f64) -> Result<KeyOrder, E> {
                Ok(KeyOrder::Leaf)
            }
            fn visit_str<E>(self, _: &str) -> Result<KeyOrder, E> {
                Ok(KeyOrder::Leaf)
            }
            fn visit_unit<E>(self) -> Result<KeyOrder, E> {
                Ok(KeyOrder::Leaf)
            }
        }
        d.deserialize_any(Visit)
    }
}

/// `document` as pretty JSON with a trailing newline, each object's keys in
/// the order the file it replaces had them. Keys the file lacked follow, in
/// the order the document holds them.
fn ordered_json(document: &serde_json::Value, original: Option<&[u8]>) -> String {
    let order: KeyOrder = original
        .and_then(|b| serde_json::from_slice(b).ok())
        .unwrap_or_default();
    let mut out = String::new();
    write_ordered(document, &order, 0, &mut out);
    out.push('\n');
    out
}

fn write_ordered(v: &serde_json::Value, order: &KeyOrder, depth: usize, out: &mut String) {
    use serde_json::Value;
    let pad = |n: usize| "  ".repeat(n);
    match v {
        Value::Object(map) if !map.is_empty() => {
            let known: Vec<(&String, &KeyOrder)> = match order {
                KeyOrder::Object(keys) => keys
                    .iter()
                    .filter(|(k, _)| map.contains_key(k))
                    .map(|(k, o)| (k, o))
                    .collect(),
                _ => Vec::new(),
            };
            let none = KeyOrder::Leaf;
            let rest = map
                .keys()
                .filter(|k| !known.iter().any(|(kk, _)| kk == k))
                .map(|k| (k, &none));
            let keys: Vec<(&String, &KeyOrder)> = known.iter().copied().chain(rest).collect();
            out.push_str("{\n");
            for (n, (k, o)) in keys.iter().enumerate() {
                out.push_str(&pad(depth + 1));
                out.push_str(&serde_json::to_string(k).expect("a key serializes"));
                out.push_str(": ");
                write_ordered(&map[k.as_str()], o, depth + 1, out);
                if n + 1 < keys.len() {
                    out.push(',');
                }
                out.push('\n');
            }
            out.push_str(&pad(depth));
            out.push('}');
        }
        Value::Array(items) if !items.is_empty() => {
            let none = KeyOrder::Leaf;
            out.push_str("[\n");
            for (n, item) in items.iter().enumerate() {
                let o = match order {
                    KeyOrder::Array(os) => os.get(n).unwrap_or(&none),
                    _ => &none,
                };
                out.push_str(&pad(depth + 1));
                write_ordered(item, o, depth + 1, out);
                if n + 1 < items.len() {
                    out.push(',');
                }
                out.push('\n');
            }
            out.push_str(&pad(depth));
            out.push(']');
        }
        other => out.push_str(&serde_json::to_string(other).expect("JSON serializes")),
    }
}

/// `happyview.toml`, edited in place.
struct ProjectToml {
    doc: toml_edit::DocumentMut,
    changed: bool,
}

impl ProjectToml {
    fn read(files: &Files) -> Result<Self, EditError> {
        let text = files
            .get(PROJECT_FILE)
            .map(|b| String::from_utf8_lossy(b).into_owned())
            .unwrap_or_default();
        let doc = text.parse().map_err(|e| {
            EditError::Invalid(vec![Diagnostic::error(
                PROJECT_FILE,
                format!("could not be read to edit: {e}"),
            )])
        })?;
        Ok(Self {
            doc,
            changed: false,
        })
    }

    /// Set `[table."id"] field`, or remove it with `None`. A replaced value
    /// keeps the comments around it; a table left empty goes.
    fn set(&mut self, table: &str, id: &str, field: &str, value: Option<toml_edit::Value>) {
        self.changed = true;
        let root = self.doc.as_table_mut();
        let outer = root.entry(table).or_insert_with(|| {
            let mut t = toml_edit::Table::new();
            t.set_implicit(true);
            toml_edit::Item::Table(t)
        });
        let Some(outer) = outer.as_table_like_mut() else {
            return;
        };
        let inner = outer.entry(id).or_insert_with(|| {
            // A new table is set off from what comes before it.
            let mut t = toml_edit::Table::new();
            t.decor_mut().set_prefix("\n");
            toml_edit::Item::Table(t)
        });
        let Some(inner) = inner.as_table_like_mut() else {
            return;
        };
        match value {
            Some(mut value) => match inner.get_mut(field) {
                Some(toml_edit::Item::Value(old)) => {
                    *value.decor_mut() = old.decor().clone();
                    *old = value;
                }
                _ => {
                    inner.insert(field, toml_edit::Item::Value(value));
                }
            },
            None => {
                inner.remove(field);
            }
        }
        if inner.is_empty() {
            outer.remove(id);
        }
    }

    fn remove_table(&mut self, table: &str, id: &str) -> bool {
        let removed = self
            .doc
            .as_table_mut()
            .get_mut(table)
            .and_then(|t| t.as_table_like_mut())
            .is_some_and(|t| t.remove(id).is_some());
        self.changed |= removed;
        removed
    }

    fn remove_member(&mut self, table: &str, key: &str, member: &str) -> bool {
        let Some(list) = self
            .doc
            .as_table_mut()
            .get_mut(table)
            .and_then(|t| t.as_table_like_mut())
            .and_then(|t| t.get_mut(key))
            .and_then(|v| v.as_array_mut())
        else {
            return false;
        };
        let before = list.len();
        // The first element sits against the bracket; whatever replaces it
        // takes its spacing, or a removed first member leaves a gap.
        let lead = list.get(0).and_then(|v| v.decor().prefix().cloned());
        list.retain(|v| v.as_str() != Some(member));
        if let (Some(lead), Some(first)) = (lead, list.get_mut(0)) {
            first.decor_mut().set_prefix(lead);
        }
        let removed = list.len() != before;
        self.changed |= removed;
        removed
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::lexicon::ParsedLexicon;
    use crate::project::snapshot::{ProjectLexicon, ProjectScript};
    use std::sync::Arc;

    const DOC: &str = "src/lexicons/com/example/thing.json";
    const SCRIPT: &str = "src/jobs/tidy.lua";

    fn document(description: &str) -> serde_json::Value {
        serde_json::json!({
            "lexicon": 1,
            "id": "com.example.thing",
            "defs": {"main": {"type": "query", "description": description}},
        })
    }

    fn snapshot() -> ProjectSnapshot {
        let mut s = ProjectSnapshot::empty();
        s.lexicons.insert(
            "com.example.thing".into(),
            ProjectLexicon {
                parsed: ParsedLexicon::parse(document("one"), 1, None).unwrap(),
                path: DOC.into(),
                backfill: false,
                indexed: true,
            },
        );
        s.scripts.insert(
            "job.run:tidy".into(),
            ProjectScript {
                trigger: "job.run:tidy".into(),
                path: SCRIPT.into(),
                language_id: "lua".into(),
                body: ScriptBody::Source {
                    source: Arc::from("return 1\n"),
                    artifact: None,
                },
                description: None,
                outbound_xrpcs: Vec::new(),
            },
        );
        s
    }

    const TOML: &str = "# My project\n[happyview]\nversion = \"3.0.0\" # pinned\n\n[network_lexicons]\ninclude = [\"app.bsky.feed.post\", \"a.b.c\"] # read these\n\n[lexicons.\"com.example.thing\"]\ntoken_cost = 2 # cheap\n";

    fn files() -> Files {
        Files::from([
            (PROJECT_FILE.to_string(), TOML.as_bytes().to_vec()),
            (DOC.to_string(), b"{\"lexicon\":1}".to_vec()),
            (SCRIPT.to_string(), b"return 1\n".to_vec()),
        ])
    }

    fn run(files: &mut Files, edit: ProjectEdit) -> Result<Vec<Edit>, EditError> {
        apply(files, &snapshot(), &edit, "t", "did:plc:me")
    }

    fn toml_of(files: &Files) -> String {
        String::from_utf8(files[PROJECT_FILE].clone()).unwrap()
    }

    #[test]
    fn a_lexicon_document_is_written_to_its_file() {
        let mut f = files();
        let edited = run(
            &mut f,
            ProjectEdit::Lexicon {
                id: "com.example.thing".into(),
                document: Some(document("two")),
                settings: LexiconSettings::default(),
            },
        )
        .unwrap();
        assert_eq!(edited.len(), 1);
        assert_eq!(edited[0].path, DOC);
        let written: serde_json::Value = serde_json::from_slice(&f[DOC]).unwrap();
        assert_eq!(written, document("two"));
        assert_eq!(toml_of(&f), TOML, "happyview.toml was rewritten");
    }

    #[test]
    fn a_rewritten_document_keeps_the_files_key_order() {
        let mut f = files();
        f.insert(
            DOC.into(),
            br#"{"lexicon": 1, "id": "com.example.thing", "defs": {"main": {"type": "query", "description": "one"}}}"#.to_vec(),
        );
        let mut doc = document("two");
        doc["defs"]["main"]["parameters"] = serde_json::json!({"type": "params"});
        run(
            &mut f,
            ProjectEdit::Lexicon {
                id: "com.example.thing".into(),
                document: Some(doc.clone()),
                settings: LexiconSettings::default(),
            },
        )
        .unwrap();
        let text = String::from_utf8(f[DOC].clone()).unwrap();
        assert_eq!(
            text,
            "{\n  \"lexicon\": 1,\n  \"id\": \"com.example.thing\",\n  \"defs\": {\n    \"main\": {\n      \"type\": \"query\",\n      \"description\": \"two\",\n      \"parameters\": {\n        \"type\": \"params\"\n      }\n    }\n  }\n}\n"
        );
        let back: serde_json::Value = serde_json::from_str(&text).unwrap();
        assert_eq!(back, doc);
    }

    #[tokio::test]
    async fn a_change_the_project_would_not_build_with_is_a_422_listing_its_problems() {
        use axum::response::IntoResponse;
        use http_body_util::BodyExt;
        let err: AppError =
            EditError::Invalid(vec![Diagnostic::error(DOC, "is not a lexicon")]).into();
        let resp = err.into_response();
        assert_eq!(resp.status(), axum::http::StatusCode::UNPROCESSABLE_ENTITY);
        let bytes = resp.into_body().collect().await.unwrap().to_bytes();
        let body: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(body["error"], "InvalidProject");
        assert_eq!(body["problems"][0]["path"], DOC);
        assert_eq!(body["problems"][0]["message"], "is not a lexicon");
    }

    #[test]
    fn an_unchanged_document_is_not_rewritten() {
        let mut f = files();
        f.insert(DOC.into(), serde_json::to_vec(&document("one")).unwrap());
        let before = f.clone();
        let edited = run(
            &mut f,
            ProjectEdit::Lexicon {
                id: "com.example.thing".into(),
                document: Some(document("one")),
                settings: LexiconSettings {
                    indexed: Some(true),
                    ..Default::default()
                },
            },
        )
        .unwrap();
        assert!(edited.is_empty(), "{edited:?}");
        assert_eq!(f, before);
    }

    #[test]
    fn a_document_cannot_change_its_id() {
        let mut doc = document("two");
        doc["id"] = "com.example.other".into();
        let found = run(
            &mut files(),
            ProjectEdit::Lexicon {
                id: "com.example.thing".into(),
                document: Some(doc),
                settings: LexiconSettings::default(),
            },
        );
        assert!(matches!(found, Err(EditError::Refused(_))), "{found:?}");
    }

    #[test]
    fn a_setting_is_written_to_happyview_toml_keeping_its_comments() {
        let mut f = files();
        let edited = run(
            &mut f,
            ProjectEdit::Lexicon {
                id: "com.example.thing".into(),
                document: None,
                settings: LexiconSettings {
                    indexed: Some(false),
                    token_cost: Some(Some(5)),
                    rate_limited: Some(true),
                    ..Default::default()
                },
            },
        )
        .unwrap();
        let keys: Vec<String> = edited.iter().map(|e| e.key.join(".")).collect();
        assert_eq!(
            keys,
            [
                "lexicons.com.example.thing.indexed",
                "lexicons.com.example.thing.token_cost"
            ]
        );
        let text = toml_of(&f);
        assert!(text.starts_with("# My project\n"), "{text}");
        assert!(text.contains("version = \"3.0.0\" # pinned"), "{text}");
        assert!(text.contains("token_cost = 5 # cheap"), "{text}");
        assert!(text.contains("indexed = false"), "{text}");
        let parsed: crate::config::project::ProjectConfig = toml::from_str(&text).unwrap();
        let o = &parsed.lexicons["com.example.thing"];
        assert_eq!(o.indexed, Some(false));
        assert_eq!(o.token_cost, Some(5));
    }

    #[test]
    fn a_setting_for_a_lexicon_with_no_table_gets_one() {
        let mut f = files();
        f.insert(
            PROJECT_FILE.into(),
            b"[happyview]\nversion = \"3.0.0\"\n".to_vec(),
        );
        run(
            &mut f,
            ProjectEdit::Lexicon {
                id: "com.example.thing".into(),
                document: None,
                settings: LexiconSettings {
                    backfill: Some(true),
                    ..Default::default()
                },
            },
        )
        .unwrap();
        let text = toml_of(&f);
        assert!(
            text.contains("\n\n[lexicons.\"com.example.thing\"]\nbackfill = true"),
            "{text}"
        );
        assert!(!text.contains("[lexicons]\n"), "{text}");
    }

    #[test]
    fn removing_a_lexicon_takes_its_file_and_its_table() {
        let mut f = files();
        let edited = run(
            &mut f,
            ProjectEdit::RemoveLexicon {
                id: "com.example.thing".into(),
            },
        )
        .unwrap();
        assert_eq!(edited.len(), 2);
        assert!(!f.contains_key(DOC));
        assert!(!toml_of(&f).contains("com.example.thing"));
    }

    #[test]
    fn a_script_body_and_description_are_written() {
        let mut f = files();
        let edited = run(
            &mut f,
            ProjectEdit::Script {
                id: "job.run:tidy".into(),
                language: Some("lua".into()),
                body: Some("return 2\n".into()),
                description: Some(Some("Tidies up".into())),
            },
        )
        .unwrap();
        assert_eq!(edited.len(), 2);
        assert_eq!(f[SCRIPT], b"return 2\n");
        assert!(
            toml_of(&f).contains("[scripts.\"job.run:tidy\"]\ndescription = \"Tidies up\""),
            "{}",
            toml_of(&f)
        );
    }

    #[test]
    fn a_script_cannot_change_language() {
        let found = run(
            &mut files(),
            ProjectEdit::Script {
                id: "job.run:tidy".into(),
                language: Some("javascript".into()),
                body: Some("export default 1".into()),
                description: None,
            },
        );
        assert!(matches!(found, Err(EditError::Refused(_))), "{found:?}");
    }

    #[test]
    fn a_declared_network_lexicon_leaves_the_list_with_its_comment() {
        let mut f = files();
        run(
            &mut f,
            ProjectEdit::RemoveNetworkLexicon {
                nsid: "app.bsky.feed.post".into(),
            },
        )
        .unwrap();
        let text = toml_of(&f);
        assert!(
            text.contains("include = [\"a.b.c\"] # read these"),
            "{text}"
        );
        let missing = run(
            &mut f,
            ProjectEdit::RemoveNetworkLexicon {
                nsid: "app.bsky.feed.post".into(),
            },
        );
        assert!(matches!(missing, Err(EditError::NotFound(_))));
    }

    #[test]
    fn an_id_the_project_does_not_define_is_not_found() {
        let found = run(
            &mut files(),
            ProjectEdit::RemoveScript {
                id: "job.run:nope".into(),
            },
        );
        assert!(matches!(found, Err(EditError::NotFound(_))));
    }
}
