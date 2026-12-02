//! A space authority's host-side state for one space, as a STAR archive:
//! Proposal 0016's `atproto-space-meta` profile, which
//! `com.atproto.space.exportSpaceMeta` serves and `importSpaceMeta` takes
//! when the authority's account moves to another host.
//!
//! The metadata is `{ $type: "atproto-space-meta", ver: 1, space }`. Three
//! sections follow, in this order, each in strict byte order of its keys:
//!
//! 1. `policy`: the space's policy object.
//! 2. Policy state: anything else the policy keeps (a member list, say),
//!    keyed like record paths (`{nsid}/{rkey}`).
//! 3. `writer/{did}`: one entry per repo in the writer set, holding what
//!    `listWriters` needs: `repoRev`, `data` and `spaceRev`.
//!
//! Every value is DRISL-encoded.

use std::collections::BTreeMap;

use ipld_core::ipld::Ipld;

use crate::error::AppError;
use crate::spaces::writers::Writer;

/// The profile named by the archive's `$type`.
pub const PROFILE: &str = "atproto-space-meta";

/// The profile's version.
pub const VERSION: i64 = 1;

const POLICY_KEY: &str = "policy";
const WRITER_KEY_PREFIX: &str = "writer/";

/// One entry of a policy's state: its key (`{nsid}/{rkey}`) and value.
pub struct PolicyStateEntry {
    pub key: String,
    pub value: serde_json::Value,
}

fn encode_json(what: &str, value: &serde_json::Value) -> Result<Vec<u8>, AppError> {
    if !value.is_object() {
        return Err(AppError::Internal(format!("{what} must be a map")));
    }
    crate::cid_verify::record_to_dag_cbor(value)
        .ok_or_else(|| AppError::Internal(format!("{what} cannot be encoded as DRISL")))
}

/// The archive for `space` (an `at:space/…` space reference) under `policy`,
/// with `policy_state` and the writer set `writers`.
pub fn serialize_space_meta(
    space: &str,
    policy: &serde_json::Value,
    policy_state: &[PolicyStateEntry],
    writers: &[Writer],
) -> Result<Vec<u8>, AppError> {
    if policy["$type"].as_str().is_none() {
        return Err(AppError::Internal("a policy needs its $type".into()));
    }
    let mut pairs: Vec<(Vec<u8>, Vec<u8>)> = vec![(
        POLICY_KEY.as_bytes().to_vec(),
        encode_json("policy", policy)?,
    )];

    let mut state = policy_state
        .iter()
        .map(|entry| {
            if entry.key == POLICY_KEY || entry.key.starts_with(WRITER_KEY_PREFIX) {
                return Err(AppError::Internal(format!(
                    "policy state can't use the key {}",
                    entry.key
                )));
            }
            Ok((
                entry.key.as_bytes().to_vec(),
                encode_json(&entry.key, &entry.value)?,
            ))
        })
        .collect::<Result<Vec<_>, AppError>>()?;
    state.sort_by(|a, b| a.0.cmp(&b.0));

    let mut writer_pairs = writers
        .iter()
        .map(|w| {
            let value = Ipld::Map(BTreeMap::from([
                ("repoRev".to_string(), Ipld::String(w.rev.clone())),
                ("data".to_string(), Ipld::Bytes(w.hash.clone())),
                ("spaceRev".to_string(), Ipld::String(w.space_rev.clone())),
            ]));
            let bytes = serde_ipld_dagcbor::to_vec(&value).map_err(|e| {
                AppError::Internal(format!("failed to encode writer {}: {e}", w.repo_did))
            })?;
            Ok((
                format!("{WRITER_KEY_PREFIX}{}", w.repo_did).into_bytes(),
                bytes,
            ))
        })
        .collect::<Result<Vec<_>, AppError>>()?;
    writer_pairs.sort_by(|a, b| a.0.cmp(&b.0));

    for section in [&state, &writer_pairs] {
        if let Some(dup) = section.windows(2).find(|w| w[0].0 == w[1].0) {
            return Err(AppError::Internal(format!(
                "space meta holds {} twice",
                String::from_utf8_lossy(&dup[0].0)
            )));
        }
    }
    pairs.extend(state);
    pairs.extend(writer_pairs);

    let meta = BTreeMap::from([
        ("$type".to_string(), Ipld::String(PROFILE.into())),
        ("ver".to_string(), Ipld::Integer(VERSION.into())),
        ("space".to_string(), Ipld::String(space.to_string())),
    ]);
    happyview_star::write_star(
        &meta,
        pairs.iter().map(|(k, v)| (k.as_slice(), v.as_slice())),
    )
    .map_err(|e| AppError::Internal(format!("failed to write the space meta archive: {e}")))
}

#[cfg(test)]
mod tests {
    use super::*;

    const SPACE: &str = "at:space/did:plc:space/com.example.forum/general";

    fn writer(did: &str, rev: &str, space_rev: &str) -> Writer {
        Writer {
            repo_did: did.into(),
            rev: rev.into(),
            hash: vec![1, 2, 3],
            space_rev: space_rev.into(),
        }
    }

    fn read(archive: &[u8]) -> (BTreeMap<String, Ipld>, Vec<(String, Ipld)>) {
        let mut reader =
            happyview_star::StarReader::open(archive, happyview_star::Limits::default()).unwrap();
        let meta = reader.meta().clone();
        let mut pairs = Vec::new();
        while let Some(pair) = reader.next_pair().unwrap() {
            pairs.push((
                String::from_utf8(pair.key).unwrap(),
                serde_ipld_dagcbor::from_slice::<Ipld>(&pair.value).unwrap(),
            ));
        }
        (meta, pairs)
    }

    #[test]
    fn the_archive_has_its_sections_in_order_and_each_in_key_order() {
        let policy = serde_json::json!({
            "$type": "com.atproto.managedspace.policy",
            "managingApp": "did:plc:abcdefghijklmnopqrstuvwx#happyview_spaces",
            "publishPolicy": false,
        });
        let state = [
            PolicyStateEntry {
                key: "com.atproto.memberspace.member/did:plc:bob".into(),
                value: serde_json::json!({ "read": true, "write": false }),
            },
            PolicyStateEntry {
                key: "com.atproto.memberspace.member/did:plc:alice".into(),
                value: serde_json::json!({ "read": true, "write": true }),
            },
        ];
        let writers = [
            writer("did:plc:zed", "3a", "3c"),
            writer("did:plc:alice", "3b", "3d"),
        ];
        let archive = serialize_space_meta(SPACE, &policy, &state, &writers).unwrap();
        let (meta, pairs) = read(&archive);

        assert_eq!(meta["$type"], Ipld::String(PROFILE.into()));
        assert_eq!(meta["ver"], Ipld::Integer(1));
        assert_eq!(meta["space"], Ipld::String(SPACE.into()));
        let keys: Vec<&str> = pairs.iter().map(|(k, _)| k.as_str()).collect();
        assert_eq!(
            keys,
            vec![
                "policy",
                "com.atproto.memberspace.member/did:plc:alice",
                "com.atproto.memberspace.member/did:plc:bob",
                "writer/did:plc:alice",
                "writer/did:plc:zed",
            ]
        );
        let Ipld::Map(alice) = &pairs[3].1 else {
            panic!("a writer is a map")
        };
        assert_eq!(alice["repoRev"], Ipld::String("3b".into()));
        assert_eq!(alice["spaceRev"], Ipld::String("3d".into()));
        assert_eq!(alice["data"], Ipld::Bytes(vec![1, 2, 3]));
        let Ipld::Map(policy) = &pairs[0].1 else {
            panic!("the policy is a map")
        };
        assert_eq!(
            policy["$type"],
            Ipld::String("com.atproto.managedspace.policy".into())
        );
    }

    #[test]
    fn a_policy_without_a_type_or_a_clashing_state_key_is_refused() {
        assert!(serialize_space_meta(SPACE, &serde_json::json!({}), &[], &[]).is_err());
        let policy = serde_json::json!({ "$type": "com.atproto.managedspace.policy" });
        for key in ["policy", "writer/did:plc:x"] {
            let state = [PolicyStateEntry {
                key: key.into(),
                value: serde_json::json!({}),
            }];
            assert!(
                serialize_space_meta(SPACE, &policy, &state, &[]).is_err(),
                "{key}"
            );
        }
    }

    #[test]
    fn a_writer_listed_twice_is_refused() {
        let policy = serde_json::json!({ "$type": "com.atproto.managedspace.policy" });
        let writers = [writer("did:plc:a", "1", "1"), writer("did:plc:a", "2", "2")];
        assert!(serialize_space_meta(SPACE, &policy, &[], &writers).is_err());
    }
}
