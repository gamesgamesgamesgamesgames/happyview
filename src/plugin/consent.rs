//! What an operator consents to when a plugin is installed, reloaded or
//! updated: each capability it is granted, the collections each record-script
//! capability reaches, the hosts `network:request` reaches, and the lexicons
//! it ships. A version that adds any of these is refused until a request
//! accepts what it adds. A request may also echo the digest of the preview it
//! was made from, and is then refused if anything the preview showed changed.

use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};

use crate::plugin::capabilities::PluginCapability;
use crate::plugin::records::{ANY, HeldElsewhere, RecordScope};
use crate::plugin::{LoadedPlugin, PluginManifest, PluginType};

/// The capability whose reach is the manifest's `allowed_hosts`.
const NETWORK_REQUEST: PluginCapability = PluginCapability::NetworkRequest;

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
    /// The hosts accepted for `network:request`.
    #[serde(default)]
    pub accepted_hosts: Vec<String>,
}

/// What installing a plugin grants it on this instance.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct Grants {
    /// Each capability, with what it reaches: the collections of a
    /// record-script one, or the hosts of `network:request`.
    pub capabilities: BTreeMap<String, BTreeSet<String>>,
    /// The ids of the lexicons it ships.
    pub lexicons: BTreeSet<String>,
}

impl Grants {
    pub fn of(plugin: &LoadedPlugin, held: &HeldElsewhere) -> Self {
        plugin
            .manifest
            .as_ref()
            .map(|m| Self::of_manifest(m, held))
            .unwrap_or_default()
    }

    pub fn of_manifest(manifest: &PluginManifest, held: &HeldElsewhere) -> Self {
        let mut capabilities: BTreeMap<String, BTreeSet<String>> = manifest
            .capabilities
            .iter()
            .map(|c| (c.as_str().to_string(), BTreeSet::new()))
            .collect();
        for entry in record_scripts(manifest).iter().filter(|e| *e != ANY) {
            let capability =
                RecordScope::of(manifest, entry, held).capability_in(&manifest.capabilities);
            capabilities
                .entry(capability.as_str().to_string())
                .or_default()
                .insert(entry.clone());
        }
        if let Some(hosts) = capabilities.get_mut(NETWORK_REQUEST.as_str()) {
            hosts.extend(manifest.allowed_hosts.iter().map(|h| host_key(h)));
        }
        let lexicons = manifest
            .lexicons
            .iter()
            .filter_map(lexicon_id)
            .chain(manifest.network_lexicons.iter().map(|n| n.nsid.clone()))
            .collect();
        Self {
            capabilities,
            lexicons,
        }
    }

    /// The request that accepts exactly this.
    pub fn as_accepted(&self) -> Accepted {
        Accepted {
            accepted_capabilities: Some(self.capability_names()),
            accepted_collections: self
                .capabilities
                .iter()
                .filter(|(c, _)| *c != NETWORK_REQUEST.as_str())
                .map(|(c, cols)| (c.clone(), cols.iter().cloned().collect()))
                .collect(),
            accepted_lexicons: self.lexicons.iter().cloned().collect(),
            accepted_hosts: self.hosts().iter().cloned().collect(),
        }
    }

    /// The hosts `network:request` reaches, lowercased.
    pub fn hosts(&self) -> BTreeSet<String> {
        self.capabilities
            .get(NETWORK_REQUEST.as_str())
            .cloned()
            .unwrap_or_default()
    }

    /// What this grants that `accepted` does not accept, each as a refusal
    /// names it: `capability`, `capability (collection or host, …)`, or
    /// `lexicon <id>`.
    pub fn unaccepted(&self, accepted: &Accepted) -> Vec<String> {
        let names = accepted
            .accepted_capabilities
            .as_deref()
            .unwrap_or_default();
        let accepted_hosts: Vec<String> = accepted
            .accepted_hosts
            .iter()
            .map(|h| host_key(h))
            .collect();
        let mut missing = Vec::new();
        for (capability, reach) in &self.capabilities {
            let accepted_reach = if capability == NETWORK_REQUEST.as_str() {
                Some(&accepted_hosts)
            } else {
                accepted.accepted_collections.get(capability)
            };
            let held = names
                .contains(capability)
                .then_some(accepted_reach)
                .flatten();
            let new: Vec<&str> = reach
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

/// Everything a preview showed of a plugin, as one value: where its manifest
/// and module were read from, the module's hash, the manifest, and what it
/// would be granted here.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct PreviewDigest(String);

impl PreviewDigest {
    pub fn of(
        manifest_url: &str,
        wasm_url: &str,
        plugin: &LoadedPlugin,
        held: &HeldElsewhere,
        declared: &[crate::plugin::network_lexicons::Resolution],
    ) -> Self {
        #[derive(Serialize)]
        struct Previewed<'a> {
            manifest_url: &'a str,
            wasm_url: &'a str,
            sha256: String,
            manifest: Option<&'a PluginManifest>,
            grants: Grants,
            declared: Vec<(&'a str, Option<&'a str>, Option<&'a str>)>,
        }
        let previewed = Previewed {
            manifest_url,
            wasm_url,
            sha256: hex::encode(Sha256::digest(&plugin.wasm_bytes)),
            manifest: plugin.manifest.as_ref(),
            grants: Grants::of(plugin, held),
            declared: declared
                .iter()
                .map(|r| {
                    let found = r.found.as_ref().ok();
                    (
                        r.declared.nsid.as_str(),
                        found.map(|f| f.authority_did.as_str()),
                        found.map(|f| f.cid.as_str()),
                    )
                })
                .collect(),
        };
        let bytes = serde_json::to_vec(&previewed).expect("string-keyed maps always serialize");
        Self(hex::encode(Sha256::digest(bytes)))
    }
}

fn record_scripts(manifest: &PluginManifest) -> &[String] {
    match manifest.plugin_type {
        PluginType::Library => &manifest.record_scripts,
        _ => &[],
    }
}

fn lexicon_id(lexicon: &Value) -> Option<String> {
    lexicon
        .get("id")
        .and_then(Value::as_str)
        .map(str::to_string)
}

/// Holds a plugin fetched again from its URL to what the operator consented
/// to, the manifest it was last installed or reloaded with. Anything the
/// fetched manifest adds beyond that is left out until a reload accepts it,
/// and returned as a refusal would name it.
pub fn hold_to_consent(plugin: &mut LoadedPlugin, consented: &PluginManifest) -> Vec<String> {
    let held = HeldElsewhere::default();
    let ceiling = Grants::of_manifest(consented, &held);
    let beyond = Grants::of(plugin, &held).unaccepted(&ceiling.as_accepted());
    if let Some(manifest) = plugin.manifest.as_mut().filter(|_| !beyond.is_empty()) {
        restrict(manifest, &ceiling);
    }
    beyond
}

fn restrict(manifest: &mut PluginManifest, ceiling: &Grants) {
    manifest
        .lexicons
        .retain(|l| lexicon_id(l).is_some_and(|id| ceiling.lexicons.contains(&id)));
    manifest
        .network_lexicons
        .retain(|n| ceiling.lexicons.contains(&n.nsid));
    manifest
        .capabilities
        .retain(|c| ceiling.capabilities.contains_key(c.as_str()));
    let held = HeldElsewhere::default();
    let kept = manifest
        .record_scripts
        .iter()
        .filter(|entry| {
            let capability =
                RecordScope::of(manifest, entry, &held).capability_in(&manifest.capabilities);
            manifest.capabilities.contains(&capability)
                && ceiling
                    .capabilities
                    .get(capability.as_str())
                    .is_some_and(|c| *entry == ANY || c.contains(*entry))
        })
        .cloned()
        .collect();
    manifest.record_scripts = kept;
    let hosts = ceiling.hosts();
    manifest
        .allowed_hosts
        .retain(|h| hosts.contains(&host_key(h)));
}

/// A host as consent compares it: lowercased, as requests are matched.
fn host_key(host: &str) -> String {
    host.to_ascii_lowercase()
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
            accepted_hosts: Vec::new(),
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

    const THING: &str = "com.example.plugin.thing";
    const OTHER: &str = "com.example.plugin.other";

    fn manifest(extra: Value) -> PluginManifest {
        let mut m = serde_json::json!({
            "id": "p", "name": "p", "version": "1.0.0", "api_version": "2",
            "plugin_type": "library", "capabilities": ["kv:read"], "lexicons": [],
        });
        for (k, v) in extra.as_object().unwrap() {
            m[k] = v.clone();
        }
        serde_json::from_value(m).unwrap()
    }

    fn record(id: &str) -> Value {
        serde_json::json!({
            "lexicon": 1, "id": id,
            "defs": {"main": {"type": "record", "key": "tid", "record": {"type": "object", "properties": {}}}},
        })
    }

    fn loaded(manifest: PluginManifest) -> LoadedPlugin {
        LoadedPlugin {
            info: crate::plugin::PluginInfo {
                id: "p".into(),
                name: "p".into(),
                version: "1.0.0".into(),
                api_version: "2".into(),
                icon_url: None,
                required_secrets: vec![],
                auth_type: "none".into(),
                config_schema: None,
            },
            source: crate::plugin::PluginSource::File { path: "/p".into() },
            wasm_bytes: Vec::new(),
            manifest: Some(manifest),
        }
    }

    #[test]
    fn a_manifest_within_consent_is_left_alone() {
        let consented = manifest(serde_json::json!({
            "capabilities": ["kv:read", "record_scripts:shipped"],
            "lexicons": [record(THING)], "record_scripts": [THING],
        }));
        let mut plugin = loaded(consented.clone());
        assert!(hold_to_consent(&mut plugin, &consented).is_empty());
        assert_eq!(
            Grants::of(&plugin, &HeldElsewhere::default()),
            Grants::of_manifest(&consented, &HeldElsewhere::default())
        );
    }

    #[test]
    fn a_manifest_reaching_further_is_held_to_what_was_consented() {
        let consented = manifest(serde_json::json!({
            "capabilities": ["kv:read", "record_scripts:shipped"],
            "lexicons": [record(THING)], "record_scripts": [THING],
        }));
        let mut plugin = loaded(manifest(serde_json::json!({
            "capabilities": ["kv:read", "database:write", "record_scripts:any"],
            "lexicons": [record(THING), record(OTHER)], "record_scripts": ["*"],
        })));

        assert_eq!(
            hold_to_consent(&mut plugin, &consented),
            [
                "database:write",
                "record_scripts:any",
                &format!("lexicon {OTHER}")
            ]
        );
        let held = plugin.manifest.as_ref().unwrap();
        assert_eq!(held.capabilities, consented.capabilities[..1]);
        assert!(held.record_scripts.is_empty());
        assert_eq!(held.lexicons, [record(THING)]);
    }

    #[test]
    fn a_consented_collection_keeps_its_script() {
        let consented = manifest(serde_json::json!({
            "capabilities": ["record_scripts:named"], "record_scripts": [THING],
        }));
        let mut plugin = loaded(manifest(serde_json::json!({
            "capabilities": ["record_scripts:named"], "record_scripts": [THING, OTHER],
        })));

        assert_eq!(
            hold_to_consent(&mut plugin, &consented),
            [format!("record_scripts:named ({OTHER})")]
        );
        assert_eq!(plugin.manifest.unwrap().record_scripts, [THING]);
    }

    #[test]
    fn each_host_network_request_reaches_needs_accepting() {
        let m = manifest(serde_json::json!({
            "capabilities": ["network:request"],
            "allowed_hosts": ["api.example.com", "*.cdn.example.com"],
        }));
        let g = Grants::of_manifest(&m, &HeldElsewhere::default());
        assert!(g.unaccepted(&g.as_accepted()).is_empty());
        let mut accepted = g.as_accepted();
        accepted.accepted_hosts = vec!["api.example.com".into()];
        assert_eq!(
            g.unaccepted(&accepted),
            ["network:request (*.cdn.example.com)"]
        );
        assert!(accepted.accepted_collections.is_empty());
    }

    #[test]
    fn a_host_differing_only_in_case_is_the_same_host() {
        let accepted = Grants::of_manifest(
            &manifest(serde_json::json!({
                "capabilities": ["network:request"], "allowed_hosts": ["API.Example.com"],
            })),
            &HeldElsewhere::default(),
        )
        .as_accepted();
        let next = Grants::of_manifest(
            &manifest(serde_json::json!({
                "capabilities": ["network:request"], "allowed_hosts": ["api.example.COM"],
            })),
            &HeldElsewhere::default(),
        );
        assert!(next.unaccepted(&accepted).is_empty());
        let mut upper = accepted.clone();
        upper.accepted_hosts = vec!["API.EXAMPLE.COM".into()];
        assert!(next.unaccepted(&upper).is_empty());

        let consented = manifest(serde_json::json!({
            "capabilities": ["network:request"], "allowed_hosts": ["api.example.com"],
        }));
        let mut plugin = loaded(manifest(serde_json::json!({
            "capabilities": ["network:request"], "allowed_hosts": ["API.example.com"],
        })));
        assert!(hold_to_consent(&mut plugin, &consented).is_empty());
        assert_eq!(plugin.manifest.unwrap().allowed_hosts, ["API.example.com"]);
    }

    #[test]
    fn a_manifest_reaching_new_hosts_is_held_to_the_accepted_ones() {
        let consented = manifest(serde_json::json!({
            "capabilities": ["network:request"], "allowed_hosts": ["api.example.com"],
        }));
        let mut plugin = loaded(manifest(serde_json::json!({
            "capabilities": ["network:request"],
            "allowed_hosts": ["api.example.com", "elsewhere.example"],
        })));

        assert_eq!(
            hold_to_consent(&mut plugin, &consented),
            ["network:request (elsewhere.example)"]
        );
        assert_eq!(plugin.manifest.unwrap().allowed_hosts, ["api.example.com"]);
    }

    #[test]
    fn a_preview_digest_changes_with_anything_the_preview_showed() {
        let held = HeldElsewhere::default();
        let plugin = loaded(manifest(serde_json::json!({})));
        let digest = PreviewDigest::of("m", "w", &plugin, &held, &[]);
        assert_eq!(digest, PreviewDigest::of("m", "w", &plugin, &held, &[]));
        assert_ne!(digest, PreviewDigest::of("m2", "w", &plugin, &held, &[]));
        assert_ne!(digest, PreviewDigest::of("m", "w2", &plugin, &held, &[]));

        let mut module = loaded(manifest(serde_json::json!({})));
        module.wasm_bytes = vec![0];
        assert_ne!(digest, PreviewDigest::of("m", "w", &module, &held, &[]));

        for changed in [
            serde_json::json!({"allowed_hosts": ["api.example.com"]}),
            serde_json::json!({"capabilities": ["kv:read", "kv:write"]}),
            serde_json::json!({"lexicons": [record(THING)]}),
            serde_json::json!({"required_secrets": [{"key": "PLUGIN_P_TOKEN", "name": "Token"}]}),
        ] {
            let other = loaded(manifest(changed.clone()));
            assert_ne!(
                digest,
                PreviewDigest::of("m", "w", &other, &held, &[]),
                "{changed}"
            );
        }
    }

    #[test]
    fn a_stored_manifest_reads_back_as_it_was_granted() {
        let m = manifest(serde_json::json!({
            "capabilities": ["kv:read", "record_scripts:shipped"],
            "lexicons": [record(THING)], "record_scripts": [THING],
        }));
        let stored: PluginManifest =
            serde_json::from_str(&serde_json::to_string(&m).unwrap()).unwrap();
        assert_eq!(
            Grants::of_manifest(&stored, &HeldElsewhere::default()),
            Grants::of_manifest(&m, &HeldElsewhere::default())
        );
    }
}
