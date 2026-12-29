//! Checking a record against the proof `com.atproto.sync.getRecord` returns:
//! a CAR holding the repo's signed commit and the tree path down to the
//! record.

use std::collections::HashMap;

use cid::Cid;
use ipld_core::ipld::Ipld;
use serde_json::Value;

use crate::cid_verify::dag_cbor_cid;
use crate::profile::DidDocument;

/// A repo's `#atproto` signing key.
#[derive(Debug, Clone)]
pub enum RepoKey {
    K256(k256::ecdsa::VerifyingKey),
    P256(p256::ecdsa::VerifyingKey),
}

impl RepoKey {
    /// The key a `Multikey` verification method's `publicKeyMultibase` holds.
    pub fn from_multikey(multibase: &str) -> Result<Self, String> {
        let (base, bytes) = multibase::decode(multibase).map_err(|e| e.to_string())?;
        if base != multibase::Base::Base58Btc {
            return Err("a Multikey is base58btc".into());
        }
        match bytes.as_slice() {
            [0xe7, 0x01, key @ ..] => k256::ecdsa::VerifyingKey::from_sec1_bytes(key)
                .map(Self::K256)
                .map_err(|_| "not a secp256k1 public key".into()),
            [0x80, 0x24, key @ ..] => p256::ecdsa::VerifyingKey::from_sec1_bytes(key)
                .map(Self::P256)
                .map_err(|_| "not a P-256 public key".into()),
            _ => Err("neither a secp256k1 nor a P-256 key".into()),
        }
    }

    /// `did`'s `#atproto` key in its DID document.
    pub fn of(doc: &DidDocument, did: &str) -> Result<Self, String> {
        let method = doc
            .verification_method
            .iter()
            .find(|m| m.id == "#atproto" || m.id == format!("{did}#atproto"))
            .ok_or("the DID document has no #atproto key")?;
        if method.method_type != "Multikey" {
            return Err(format!(
                "the #atproto key is a {}, not a Multikey",
                method.method_type
            ));
        }
        let multibase = method
            .public_key_multibase
            .as_deref()
            .ok_or("the #atproto key has no publicKeyMultibase")?;
        Self::from_multikey(multibase)
    }

    fn verifies(&self, message: &[u8], signature: &[u8]) -> bool {
        use k256::ecdsa::signature::Verifier;
        match self {
            Self::K256(key) => k256::ecdsa::Signature::from_slice(signature)
                .is_ok_and(|s| s.normalize_s() == s && key.verify(message, &s).is_ok()),
            Self::P256(key) => p256::ecdsa::Signature::from_slice(signature)
                .is_ok_and(|s| s.normalize_s() == s && key.verify(message, &s).is_ok()),
        }
    }
}

#[derive(Debug, thiserror::Error, PartialEq)]
pub enum ProofError {
    #[error("the CAR is malformed: {0}")]
    Malformed(String),
    #[error("a block doesn't match its CID")]
    BlockMismatch,
    #[error("a block the proof needs is missing")]
    MissingBlock,
    #[error("the commit is for {0}")]
    OtherRepo(String),
    #[error("the commit's signature doesn't verify")]
    BadSignature,
    #[error("the repo doesn't hold the record")]
    Absent,
}

fn malformed(message: impl Into<String>) -> ProofError {
    ProofError::Malformed(message.into())
}

struct Car {
    root: Cid,
    blocks: HashMap<Cid, Vec<u8>>,
}

impl Car {
    fn read(mut bytes: &[u8]) -> Result<Self, ProofError> {
        let header = Self::section(&mut bytes)?;
        let header: Ipld = serde_ipld_dagcbor::from_slice(header)
            .map_err(|e| malformed(format!("header: {e}")))?;
        if field(&header, "version") != Some(&Ipld::Integer(1)) {
            return Err(malformed("not a CARv1"));
        }
        let root = match field(&header, "roots") {
            Some(Ipld::List(roots)) => match roots.as_slice() {
                [Ipld::Link(root)] => *root,
                _ => return Err(malformed("not exactly one root")),
            },
            _ => return Err(malformed("no roots")),
        };
        let mut blocks = HashMap::new();
        while !bytes.is_empty() {
            let mut section = Self::section(&mut bytes)?;
            let cid = Cid::read_bytes(&mut section).map_err(|e| malformed(e.to_string()))?;
            if dag_cbor_cid(section) != Some(cid) {
                return Err(ProofError::BlockMismatch);
            }
            blocks.insert(cid, section.to_vec());
        }
        Ok(Self { root, blocks })
    }

    fn section<'a>(bytes: &mut &'a [u8]) -> Result<&'a [u8], ProofError> {
        let len = varint(bytes)?;
        if len > bytes.len() {
            return Err(malformed("truncated"));
        }
        let (section, rest) = bytes.split_at(len);
        *bytes = rest;
        Ok(section)
    }

    fn get(&self, cid: &Cid) -> Result<&[u8], ProofError> {
        self.blocks
            .get(cid)
            .map(Vec::as_slice)
            .ok_or(ProofError::MissingBlock)
    }

    fn node(&self, cid: &Cid) -> Result<Ipld, ProofError> {
        serde_ipld_dagcbor::from_slice(self.get(cid)?).map_err(|e| malformed(e.to_string()))
    }
}

fn varint(bytes: &mut &[u8]) -> Result<usize, ProofError> {
    let mut value: u64 = 0;
    for shift in (0..64).step_by(7) {
        let (&byte, rest) = bytes.split_first().ok_or_else(|| malformed("truncated"))?;
        *bytes = rest;
        value |= u64::from(byte & 0x7f) << shift;
        if byte & 0x80 == 0 {
            return usize::try_from(value).map_err(|_| malformed("section too long"));
        }
    }
    Err(malformed("varint too long"))
}

fn field<'a>(ipld: &'a Ipld, name: &str) -> Option<&'a Ipld> {
    match ipld {
        Ipld::Map(map) => map.get(name),
        _ => None,
    }
}

fn link(ipld: &Ipld, name: &str) -> Result<Option<Cid>, ProofError> {
    match field(ipld, name) {
        None | Some(Ipld::Null) => Ok(None),
        Some(Ipld::Link(cid)) => Ok(Some(*cid)),
        Some(_) => Err(malformed(format!("'{name}' is not a link"))),
    }
}

/// The record at `collection/rkey` in `did`'s repo, as `car` proves it: the
/// commit it is rooted at is `did`'s and signed by `key`, and every block on
/// the way down is the one its CID names.
pub fn verify_record(
    car: &[u8],
    did: &str,
    key: &RepoKey,
    collection: &str,
    rkey: &str,
) -> Result<Value, ProofError> {
    let car = Car::read(car)?;
    let Ipld::Map(mut commit) = car.node(&car.root)? else {
        return Err(malformed("the root is not a commit"));
    };
    match commit.get("did") {
        Some(Ipld::String(repo)) if repo == did => {}
        Some(Ipld::String(repo)) => return Err(ProofError::OtherRepo(repo.clone())),
        _ => return Err(malformed("the commit has no did")),
    }
    if commit.get("version") != Some(&Ipld::Integer(3)) {
        return Err(malformed("not a version 3 commit"));
    }
    let Some(Ipld::Bytes(signature)) = commit.remove("sig") else {
        return Err(malformed("the commit is unsigned"));
    };
    let data = match commit.get("data") {
        Some(Ipld::Link(data)) => *data,
        _ => return Err(malformed("the commit has no data")),
    };
    let unsigned =
        serde_ipld_dagcbor::to_vec(&Ipld::Map(commit)).map_err(|e| malformed(e.to_string()))?;
    if !key.verifies(&unsigned, &signature) {
        return Err(ProofError::BadSignature);
    }

    let record = find(&car, data, format!("{collection}/{rkey}").as_bytes())?;
    crate::cid_verify::dag_cbor_to_json(car.get(&record)?).map_err(malformed)
}

/// The value `key` maps to in the tree rooted at `node`.
fn find(car: &Car, mut node: Cid, key: &[u8]) -> Result<Cid, ProofError> {
    for _ in 0..=car.blocks.len() {
        let current = car.node(&node)?;
        let Some(Ipld::List(entries)) = field(&current, "e") else {
            return Err(malformed("a tree node has no entries"));
        };
        let mut next = link(&current, "l")?;
        let mut previous: Vec<u8> = Vec::new();
        for entry in entries {
            let (Some(Ipld::Integer(prefix)), Some(Ipld::Bytes(suffix))) =
                (field(entry, "p"), field(entry, "k"))
            else {
                return Err(malformed("a tree entry has no key"));
            };
            let prefix = usize::try_from(*prefix)
                .ok()
                .filter(|p| *p <= previous.len())
                .ok_or_else(|| malformed("a tree entry's prefix is too long"))?;
            let mut full = previous[..prefix].to_vec();
            full.extend_from_slice(suffix);
            match full.as_slice().cmp(key) {
                std::cmp::Ordering::Equal => {
                    return link(entry, "v")?.ok_or_else(|| malformed("a tree entry has no value"));
                }
                std::cmp::Ordering::Less => next = link(entry, "t")?,
                std::cmp::Ordering::Greater => break,
            }
            previous = full;
        }
        node = next.ok_or(ProofError::Absent)?;
    }
    Err(malformed("the tree is deeper than its blocks"))
}

/// Signed repo proofs for tests.
pub mod fixture {
    use std::collections::BTreeMap;

    use cid::Cid;
    use ipld_core::ipld::Ipld;
    use k256::ecdsa::signature::Signer as _;
    use serde_json::Value;

    use super::RepoKey;
    use crate::cid_verify::dag_cbor_cid;

    /// A repo signing key.
    pub struct Signer(k256::ecdsa::SigningKey);

    impl Signer {
        pub fn new(seed: u8) -> Self {
            Self(k256::ecdsa::SigningKey::from_slice(&[seed.max(1); 32]).expect("a valid key"))
        }

        pub fn key(&self) -> RepoKey {
            RepoKey::K256(*self.0.verifying_key())
        }

        /// `did` at `pds`, whose repo this key signs.
        pub fn authority(&self, did: &str, pds: &str) -> crate::resolve::Authority {
            crate::resolve::Authority {
                did: did.to_string(),
                pds: pds.to_string(),
                key: Some(self.key()),
            }
        }

        /// [`Self::record_car`] for the lexicon record `lexicon`, filed
        /// under its id in `did`'s repo.
        pub fn lexicon_car(&self, did: &str, lexicon: &Value) -> Vec<u8> {
            let nsid = lexicon["id"].as_str().expect("a lexicon id");
            self.record_car(did, "com.atproto.lexicon.schema", nsid, lexicon)
        }

        pub fn multikey(&self) -> String {
            let point = self.0.verifying_key().to_sec1_point(true);
            let mut bytes = vec![0xe7, 0x01];
            bytes.extend_from_slice(point.as_bytes());
            multibase::encode(multibase::Base::Base58Btc, bytes)
        }

        /// A `sync.getRecord` answer proving `record` at `collection/rkey`
        /// in `did`'s repo.
        pub fn record_car(
            &self,
            did: &str,
            collection: &str,
            rkey: &str,
            record: &Value,
        ) -> Vec<u8> {
            let record =
                crate::cid_verify::record_to_dag_cbor(record).expect("an encodable record");
            let record_cid = dag_cbor_cid(&record).expect("a CID");
            let (node_cid, node) = block(&map([
                ("l", Ipld::Null),
                (
                    "e",
                    Ipld::List(vec![map([
                        ("p", Ipld::Integer(0)),
                        (
                            "k",
                            Ipld::Bytes(format!("{collection}/{rkey}").into_bytes()),
                        ),
                        ("v", Ipld::Link(record_cid)),
                        ("t", Ipld::Null),
                    ])]),
                ),
            ]));
            self.car(did, node_cid, vec![(node_cid, node), (record_cid, record)])
        }

        /// A CAR rooted at a commit by this key, for `did`, over the tree at
        /// `data`, with `blocks` after it.
        pub fn car(&self, did: &str, data: Cid, blocks: Vec<(Cid, Vec<u8>)>) -> Vec<u8> {
            let mut commit = BTreeMap::from([
                ("did".to_string(), Ipld::String(did.to_string())),
                ("version".to_string(), Ipld::Integer(3)),
                ("data".to_string(), Ipld::Link(data)),
                ("rev".to_string(), Ipld::String("3lbtt4xbs2c2a".to_string())),
                ("prev".to_string(), Ipld::Null),
            ]);
            let unsigned = serde_ipld_dagcbor::to_vec(&Ipld::Map(commit.clone())).expect("encodes");
            let signature: k256::ecdsa::Signature = self.0.sign(&unsigned);
            commit.insert(
                "sig".to_string(),
                Ipld::Bytes(signature.to_bytes().to_vec()),
            );
            let (commit_cid, commit) = block(&Ipld::Map(commit));
            car(
                commit_cid,
                std::iter::once((commit_cid, commit)).chain(blocks),
            )
        }
    }

    pub fn map<const N: usize>(fields: [(&str, Ipld); N]) -> Ipld {
        Ipld::Map(
            fields
                .into_iter()
                .map(|(k, v)| (k.to_string(), v))
                .collect(),
        )
    }

    pub fn block(ipld: &Ipld) -> (Cid, Vec<u8>) {
        let bytes = serde_ipld_dagcbor::to_vec(ipld).expect("encodes");
        (dag_cbor_cid(&bytes).expect("a CID"), bytes)
    }

    pub fn car(root: Cid, blocks: impl IntoIterator<Item = (Cid, Vec<u8>)>) -> Vec<u8> {
        let header = serde_ipld_dagcbor::to_vec(&map([
            ("version", Ipld::Integer(1)),
            ("roots", Ipld::List(vec![Ipld::Link(root)])),
        ]))
        .expect("encodes");
        let mut out = Vec::new();
        push_section(&mut out, &header);
        for (cid, bytes) in blocks {
            let mut section = cid.to_bytes();
            section.extend_from_slice(&bytes);
            push_section(&mut out, &section);
        }
        out
    }

    fn push_section(out: &mut Vec<u8>, section: &[u8]) {
        let mut len = section.len();
        while len >= 0x80 {
            out.push((len as u8 & 0x7f) | 0x80);
            len >>= 7;
        }
        out.push(len as u8);
        out.extend_from_slice(section);
    }
}

#[cfg(test)]
mod tests {
    use super::fixture::{Signer, block, car, map};
    use super::*;

    const DID: &str = "did:plc:authority";
    const SCHEMA: &str = "com.atproto.lexicon.schema";
    const NSID: &str = "com.example.thing";

    fn lexicon() -> Value {
        serde_json::json!({"$type": SCHEMA, "lexicon": 1, "id": NSID, "defs": {}})
    }

    fn verify(car: &[u8], key: &RepoKey) -> Result<Value, ProofError> {
        verify_record(car, DID, key, SCHEMA, NSID)
    }

    #[test]
    fn a_signed_record_verifies() {
        let signer = Signer::new(7);
        let car = signer.record_car(DID, SCHEMA, NSID, &lexicon());
        assert_eq!(verify(&car, &signer.key()), Ok(lexicon()));
    }

    #[test]
    fn the_atproto_key_is_read_from_a_did_document() {
        let signer = Signer::new(7);
        let doc = |id: &str, kind: &str| -> DidDocument {
            serde_json::from_value(serde_json::json!({
                "verificationMethod": [{"id": id, "type": kind, "publicKeyMultibase": signer.multikey()}],
            }))
            .unwrap()
        };
        assert!(RepoKey::of(&doc(&format!("{DID}#atproto"), "Multikey"), DID).is_ok());
        assert!(RepoKey::of(&doc("#atproto", "Multikey"), DID).is_ok());
        assert!(RepoKey::of(&doc("#other", "Multikey"), DID).is_err());
        assert!(RepoKey::of(&doc("#atproto", "JsonWebKey2020"), DID).is_err());
    }

    #[test]
    fn a_multikey_round_trips() {
        let signer = Signer::new(7);
        let key = RepoKey::from_multikey(&signer.multikey()).unwrap();
        let car = signer.record_car(DID, SCHEMA, NSID, &lexicon());
        assert_eq!(verify(&car, &key), Ok(lexicon()));
    }

    #[test]
    fn another_key_or_repo_is_refused() {
        let signer = Signer::new(7);
        let car = signer.record_car(DID, SCHEMA, NSID, &lexicon());
        assert_eq!(
            verify(&car, &Signer::new(8).key()),
            Err(ProofError::BadSignature)
        );
        let other = signer.record_car("did:plc:other", SCHEMA, NSID, &lexicon());
        assert_eq!(
            verify(&other, &signer.key()),
            Err(ProofError::OtherRepo("did:plc:other".into()))
        );
    }

    #[test]
    fn another_key_in_the_repo_is_absent() {
        let signer = Signer::new(7);
        let car = signer.record_car(DID, SCHEMA, "com.example.other", &lexicon());
        assert_eq!(verify(&car, &signer.key()), Err(ProofError::Absent));
    }

    #[test]
    fn a_changed_block_is_refused() {
        let signer = Signer::new(7);
        let mut car = signer.record_car(DID, SCHEMA, NSID, &lexicon());
        let at = car
            .windows(NSID.len())
            .rposition(|w| w == NSID.as_bytes())
            .unwrap();
        car[at] ^= 1;
        assert_eq!(verify(&car, &signer.key()), Err(ProofError::BlockMismatch));
    }

    #[test]
    fn a_record_deeper_in_the_tree_is_found_and_a_missing_node_refused() {
        let signer = Signer::new(7);
        let record = crate::cid_verify::record_to_dag_cbor(&lexicon()).unwrap();
        let record_cid = dag_cbor_cid(&record).unwrap();
        let entry = |key: &str, prefix: i128, t: Ipld| {
            map([
                ("p", Ipld::Integer(prefix)),
                ("k", Ipld::Bytes(key.as_bytes().to_vec())),
                ("v", Ipld::Link(record_cid)),
                ("t", t),
            ])
        };
        let (leaf_cid, leaf) = block(&map([
            ("l", Ipld::Null),
            (
                "e",
                Ipld::List(vec![
                    entry("com.atproto.lexicon.schema/com.example.a", 0, Ipld::Null),
                    entry("thing", 39, Ipld::Null),
                ]),
            ),
        ]));
        let (root_cid, root) = block(&map([
            ("l", Ipld::Null),
            (
                "e",
                Ipld::List(vec![
                    entry("app.bsky.feed.post/1", 0, Ipld::Link(leaf_cid)),
                    entry("com.zzz/1", 0, Ipld::Null),
                ]),
            ),
        ]));
        let full = signer.car(
            DID,
            root_cid,
            vec![
                (root_cid, root.clone()),
                (leaf_cid, leaf),
                (record_cid, record.clone()),
            ],
        );
        assert_eq!(verify(&full, &signer.key()), Ok(lexicon()));
        let short = signer.car(DID, root_cid, vec![(root_cid, root), (record_cid, record)]);
        assert_eq!(verify(&short, &signer.key()), Err(ProofError::MissingBlock));
    }

    #[test]
    fn a_car_whose_root_is_not_a_commit_is_refused() {
        let (cid, bytes) = block(&Ipld::String("hello".into()));
        let car = car(cid, [(cid, bytes)]);
        assert!(matches!(
            verify(&car, &Signer::new(7).key()),
            Err(ProofError::Malformed(_))
        ));
    }
}
