//! What the dashboard changed in the deployed project since `hpy` last
//! deployed it, and how a new deploy stands against each change.
//!
//! A dashboard edit records where it wrote: a file, a key of
//! `happyview.toml`, or one member of a list there. A deploy compares the
//! three versions of each place: the base (the last `hpy` deploy), the
//! current bundle, and the one being deployed. Where the upload already
//! matches the instance there is nothing to lose. Where it matches the base,
//! the deploy would revert the dashboard's edit. Anything else was changed on
//! both sides.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

/// A bundle's files by project path.
pub type Files = BTreeMap<String, Vec<u8>>;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    Lexicon,
    Script,
    NetworkLexicon,
    Labeler,
    /// A template's other files, and its `[templates]` entry.
    Template,
}

/// One place a dashboard edit wrote, with who wrote it last and when.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Edit {
    pub kind: Kind,
    /// The NSID, trigger id or labeler DID.
    pub id: String,
    /// Project-relative, `/`-separated.
    pub path: String,
    /// Inside `happyview.toml`, the key written. For a network lexicon or a
    /// labeler, the list the id was taken out of. Empty for a whole file.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub key: Vec<String>,
    pub at: String,
    pub by: String,
}

impl Edit {
    fn place(&self) -> (&str, &[String], Kind, &str) {
        (&self.path, &self.key, self.kind, &self.id)
    }
}

/// `earlier` with `later` folded in: one entry per place, the newest writer
/// standing. Kept sorted so the same edits always read the same.
pub fn accumulate(earlier: &[Edit], later: Vec<Edit>) -> Vec<Edit> {
    let mut out: Vec<Edit> = earlier
        .iter()
        .filter(|e| !later.iter().any(|l| l.place() == e.place()))
        .cloned()
        .collect();
    out.extend(later);
    out.sort_by(|a, b| (a.kind, &a.id, &a.path, &a.key).cmp(&(b.kind, &b.id, &b.path, &b.key)));
    out
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum State {
    /// Changed on the instance only: deploying would revert it.
    Remote,
    /// Changed on the instance and differently in the upload.
    Conflict,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Drifted {
    #[serde(flatten)]
    pub edit: Edit,
    pub state: State,
}

/// What a place holds in one bundle.
#[derive(Debug, PartialEq)]
enum Value {
    File(Option<Vec<u8>>),
    Key(Option<toml::Value>),
    Member(bool),
}

fn value(edit: &Edit, files: &Files) -> Value {
    let raw = files.get(&edit.path);
    if edit.key.is_empty() {
        return Value::File(raw.cloned());
    }
    let table: Option<toml::Table> = raw
        .and_then(|b| std::str::from_utf8(b).ok())
        .and_then(|s| toml::from_str(s).ok());
    let mut at: Option<toml::Value> = table.map(toml::Value::Table);
    for k in &edit.key {
        at = at.and_then(|v| match v {
            toml::Value::Table(mut t) => t.remove(k),
            _ => None,
        });
    }
    match edit.kind {
        Kind::NetworkLexicon | Kind::Labeler => Value::Member(
            at.as_ref()
                .and_then(|v| v.as_array())
                .is_some_and(|a| a.iter().any(|m| m.as_str() == Some(&edit.id))),
        ),
        _ => Value::Key(at),
    }
}

/// How the upload stands against each edit since the base. An edit the
/// upload already carries is left out.
pub fn classify(edits: &[Edit], base: &Files, current: &Files, uploaded: &Files) -> Vec<Drifted> {
    edits
        .iter()
        .filter_map(|edit| {
            let theirs = value(edit, current);
            let ours = value(edit, uploaded);
            if ours == theirs {
                return None;
            }
            let state = if ours == value(edit, base) {
                State::Remote
            } else {
                State::Conflict
            };
            Some(Drifted {
                edit: edit.clone(),
                state,
            })
        })
        .collect()
}

/// An interpreter or library whose installed version is not the one the
/// base was deployed with. `None` on a side: not installed there.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PluginDrift {
    pub id: String,
    pub deployed: Option<String>,
    pub installed: Option<String>,
}

pub fn plugin_drift(
    deployed: &BTreeMap<String, String>,
    installed: &BTreeMap<String, String>,
) -> Vec<PluginDrift> {
    let mut ids: Vec<&String> = deployed.keys().chain(installed.keys()).collect();
    ids.sort();
    ids.dedup();
    ids.into_iter()
        .filter(|id| deployed.get(*id) != installed.get(*id))
        .map(|id| PluginDrift {
            id: id.clone(),
            deployed: deployed.get(id).cloned(),
            installed: installed.get(id).cloned(),
        })
        .collect()
}

/// The interpreters and libraries installed now, by id: the plugins a
/// project's lock manages.
pub async fn installed_plugins(
    registry: &crate::plugin::PluginRegistry,
) -> BTreeMap<String, String> {
    let mut out = BTreeMap::new();
    for kind in [
        crate::plugin::PluginType::Interpreter,
        crate::plugin::PluginType::Library,
    ] {
        for p in registry.list_by_type(kind).await {
            out.insert(p.info.id.clone(), p.info.version.clone());
        }
    }
    out
}

/// The key of a setting in `happyview.toml`.
pub fn toml_key(table: &str, id: &str, field: &str) -> Vec<String> {
    vec![table.to_string(), id.to_string(), field.to_string()]
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::project::PROJECT_FILE;

    fn edit(kind: Kind, id: &str, path: &str, key: &[&str]) -> Edit {
        Edit {
            kind,
            id: id.into(),
            path: path.into(),
            key: key.iter().map(|k| k.to_string()).collect(),
            at: "t".into(),
            by: "did:plc:x".into(),
        }
    }

    fn files(pairs: &[(&str, &str)]) -> Files {
        pairs
            .iter()
            .map(|(p, b)| (p.to_string(), b.as_bytes().to_vec()))
            .collect()
    }

    const DOC: &str = "src/lexicons/com/example/thing.json";

    #[test]
    fn a_later_edit_to_the_same_place_replaces_the_earlier() {
        let first = vec![edit(Kind::Lexicon, "com.example.thing", DOC, &[])];
        let mut again = edit(Kind::Lexicon, "com.example.thing", DOC, &[]);
        again.by = "did:plc:y".into();
        let other = edit(Kind::Script, "job.run:x", "src/jobs/x.lua", &[]);
        let all = accumulate(&first, vec![again.clone(), other.clone()]);
        assert_eq!(all, vec![again, other]);
    }

    #[test]
    fn a_file_is_remote_conflicting_or_already_carried() {
        let e = vec![edit(Kind::Lexicon, "com.example.thing", DOC, &[])];
        let base = files(&[(DOC, "a")]);
        let current = files(&[(DOC, "b")]);

        let reverting = classify(&e, &base, &current, &files(&[(DOC, "a")]));
        assert_eq!(reverting[0].state, State::Remote);

        let both = classify(&e, &base, &current, &files(&[(DOC, "c")]));
        assert_eq!(both[0].state, State::Conflict);

        assert!(classify(&e, &base, &current, &files(&[(DOC, "b")])).is_empty());
    }

    #[test]
    fn a_deleted_file_is_carried_by_an_upload_without_it() {
        let e = vec![edit(Kind::Script, "job.run:x", "src/jobs/x.lua", &[])];
        let base = files(&[("src/jobs/x.lua", "a")]);
        let current = files(&[]);
        assert!(classify(&e, &base, &current, &files(&[])).is_empty());
        assert_eq!(classify(&e, &base, &current, &base)[0].state, State::Remote);
    }

    #[test]
    fn a_setting_compares_its_value_not_the_file() {
        let key = ["lexicons", "com.example.thing", "indexed"];
        let e = vec![edit(Kind::Lexicon, "com.example.thing", PROJECT_FILE, &key)];
        let base = files(&[(PROJECT_FILE, "[lexicons.\"com.example.thing\"]\n")]);
        let current = files(&[(
            PROJECT_FILE,
            "[lexicons.\"com.example.thing\"]\nindexed = false\n",
        )]);
        // Edited elsewhere in the file, the upload still carries the setting.
        let uploaded = files(&[(
            PROJECT_FILE,
            "# mine\n[lexicons.\"com.example.thing\"]\nindexed = false\nbackfill = true\n",
        )]);
        assert!(classify(&e, &base, &current, &uploaded).is_empty());

        let reverting = files(&[(PROJECT_FILE, "# mine\n")]);
        assert_eq!(
            classify(&e, &base, &current, &reverting)[0].state,
            State::Remote
        );
    }

    #[test]
    fn a_list_member_compares_membership_not_order() {
        let key = ["network_lexicons", "include"];
        let e = vec![edit(
            Kind::NetworkLexicon,
            "app.bsky.feed.post",
            PROJECT_FILE,
            &key,
        )];
        let base = files(&[(
            PROJECT_FILE,
            "[network_lexicons]\ninclude = [\"app.bsky.feed.post\", \"a.b.c\"]\n",
        )]);
        let current = files(&[(PROJECT_FILE, "[network_lexicons]\ninclude = [\"a.b.c\"]\n")]);
        let reordered = files(&[(
            PROJECT_FILE,
            "[network_lexicons]\ninclude = [\"x.y.z\", \"a.b.c\"]\n",
        )]);
        assert!(classify(&e, &base, &current, &reordered).is_empty());
        assert_eq!(classify(&e, &base, &current, &base)[0].state, State::Remote);
    }

    #[test]
    fn plugin_drift_names_what_moved_appeared_or_went() {
        let deployed = BTreeMap::from([
            ("lua".to_string(), "1.0.0".to_string()),
            ("js".to_string(), "2.0.0".to_string()),
        ]);
        let installed = BTreeMap::from([
            ("lua".to_string(), "1.1.0".to_string()),
            ("wasm".to_string(), "0.1.0".to_string()),
        ]);
        let found = plugin_drift(&deployed, &installed);
        let ids: Vec<&str> = found.iter().map(|d| d.id.as_str()).collect();
        assert_eq!(ids, ["js", "lua", "wasm"]);
        assert_eq!(found[0].installed, None);
        assert_eq!(found[2].deployed, None);
        assert!(plugin_drift(&deployed, &deployed).is_empty());
    }
}
