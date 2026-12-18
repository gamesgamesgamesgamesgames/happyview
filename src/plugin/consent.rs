//! What an operator consents to when a plugin is installed, reloaded or
//! updated: each capability it is granted, the collections each record-script
//! capability reaches, and the lexicons it ships. A version that adds any of
//! these is refused until a request accepts what it adds.

use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::plugin::LoadedPlugin;
use crate::plugin::records::{ANY, HeldElsewhere, RecordScope};

/// What a request accepts. An absent field accepts nothing.
#[derive(Debug, Clone, Default, Deserialize)]
pub struct Accepted {
    #[serde(default)]
    pub accepted_capabilities: Option<Vec<String>>,
    /// By capability, the collections accepted for it.
    #[serde(default)]
    pub accepted_collections: BTreeMap<String, Vec<String>>,
    /// The ids of the shipped lexicons accepted.
    #[serde(default)]
    pub accepted_lexicons: Vec<String>,
}

/// What installing a plugin grants it on this instance.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct Grants {
    /// Each capability, with the collections a record-script one reaches.
    pub capabilities: BTreeMap<String, BTreeSet<String>>,
    /// The ids of the lexicons it ships.
    pub lexicons: BTreeSet<String>,
}

impl Grants {
    pub fn of(plugin: &LoadedPlugin, held: &HeldElsewhere) -> Self {
        let mut capabilities: BTreeMap<String, BTreeSet<String>> = plugin
            .declared_capabilities()
            .iter()
            .map(|c| (c.as_str().to_string(), BTreeSet::new()))
            .collect();
        if let Some(manifest) = plugin.manifest.as_ref() {
            for entry in plugin.record_scripts().iter().filter(|e| *e != ANY) {
                let capability =
                    RecordScope::of(manifest, entry, held).capability_in(&manifest.capabilities);
                capabilities
                    .entry(capability.as_str().to_string())
                    .or_default()
                    .insert(entry.clone());
            }
        }
        let lexicons = plugin
            .lexicons()
            .iter()
            .filter_map(|l| l.get("id").and_then(Value::as_str))
            .map(str::to_string)
            .collect();
        Self {
            capabilities,
            lexicons,
        }
    }

    /// What this grants that `accepted` does not accept, each as a refusal
    /// names it: `capability`, `capability (collection, …)`, or
    /// `lexicon <id>`.
    pub fn unaccepted(&self, accepted: &Accepted) -> Vec<String> {
        let names = accepted
            .accepted_capabilities
            .as_deref()
            .unwrap_or_default();
        let mut missing = Vec::new();
        for (capability, collections) in &self.capabilities {
            let held = names
                .contains(capability)
                .then(|| accepted.accepted_collections.get(capability))
                .flatten();
            let new: Vec<&str> = collections
                .iter()
                .filter(|c| !held.is_some_and(|h| h.contains(c)))
                .map(String::as_str)
                .collect();
            match (names.contains(capability), new.is_empty()) {
                (true, true) => {}
                (_, true) => missing.push(capability.clone()),
                (_, false) => missing.push(format!("{capability} ({})", new.join(", "))),
            }
        }
        missing.extend(
            self.lexicons
                .iter()
                .filter(|id| !accepted.accepted_lexicons.contains(id))
                .map(|id| format!("lexicon {id}")),
        );
        missing
    }

    /// The capability names, sorted.
    pub fn capability_names(&self) -> Vec<String> {
        self.capabilities.keys().cloned().collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn grants() -> Grants {
        Grants {
            capabilities: BTreeMap::from([
                ("kv:read".to_string(), BTreeSet::new()),
                (
                    "record_scripts:named".to_string(),
                    BTreeSet::from(["com.x.a".to_string(), "app.bsky.feed.post".to_string()]),
                ),
            ]),
            lexicons: BTreeSet::from(["com.x.shipped".to_string()]),
        }
    }

    fn accepted(names: &[&str], named: &[&str], lexicons: &[&str]) -> Accepted {
        Accepted {
            accepted_capabilities: Some(names.iter().map(|s| s.to_string()).collect()),
            accepted_collections: BTreeMap::from([(
                "record_scripts:named".to_string(),
                named.iter().map(|s| s.to_string()).collect(),
            )]),
            accepted_lexicons: lexicons.iter().map(|s| s.to_string()).collect(),
        }
    }

    #[test]
    fn everything_granted_must_be_accepted() {
        let g = grants();
        assert!(
            g.unaccepted(&accepted(
                &["kv:read", "record_scripts:named"],
                &["com.x.a", "app.bsky.feed.post"],
                &["com.x.shipped"],
            ))
            .is_empty()
        );
        assert_eq!(
            g.unaccepted(&Accepted::default()),
            [
                "kv:read",
                "record_scripts:named (app.bsky.feed.post, com.x.a)",
                "lexicon com.x.shipped"
            ]
        );
    }

    #[test]
    fn a_held_capability_does_not_cover_a_new_collection() {
        assert_eq!(
            grants().unaccepted(&accepted(
                &["kv:read", "record_scripts:named"],
                &["com.x.a"],
                &["com.x.shipped"],
            )),
            ["record_scripts:named (app.bsky.feed.post)"]
        );
    }

    #[test]
    fn a_new_shipped_lexicon_needs_accepting() {
        assert_eq!(
            grants().unaccepted(&accepted(
                &["kv:read", "record_scripts:named"],
                &["com.x.a", "app.bsky.feed.post"],
                &[],
            )),
            ["lexicon com.x.shipped"]
        );
    }
}
