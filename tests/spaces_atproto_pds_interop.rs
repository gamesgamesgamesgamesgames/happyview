//! Interop against atproto-pds, the Rust PDS from atproto-crates.
//!
//! Ignored by default; they need the stack running:
//!
//!   docker compose -f docker-compose.atproto-pds.yml up -d --wait
//!   cargo test --test spaces_atproto_pds_interop -- --ignored --nocapture
//!   docker compose -f docker-compose.atproto-pds.yml down -v
//!
//! Runs natively, with no amd64 emulation, so these can share a run with the
//! rest of the suite. Multi-account, so every test makes its own account.

mod interop_support;

use happyview::spaces::lthash::{LtHashState, record_element};
use happyview::spaces::native_client::{
    OpAction, RepoOp, VerifiedCommit, collect_repo_ops, latest_op_per_record, verify_remote_commit,
};
use happyview::spaces::pds_support::{self, DetectionTier};
use happyview::spaces::types::Policy;
use interop_support::Sample;
use serde_json::{Value, json};
use uuid::Uuid;

const PDS: &str = "http://localhost:2590";
const PLC: &str = "http://localhost:2591";
const NOTE: &str = "com.example.note";

fn client() -> reqwest::Client {
    reqwest::Client::new()
}

async fn status_of(method: &str) -> u16 {
    client()
        .get(format!("{PDS}/xrpc/{method}"))
        .send()
        .await
        .expect("request to atproto-pds failed; is it running?")
        .status()
        .as_u16()
}

async fn post(token: Option<&str>, method: &str, body: Value) -> (u16, Value) {
    let mut req = client().post(format!("{PDS}/xrpc/{method}")).json(&body);
    if let Some(token) = token {
        req = req.bearer_auth(token);
    }
    let resp = req
        .send()
        .await
        .expect("request to atproto-pds failed; is it running?");
    let status = resp.status().as_u16();
    (status, resp.json().await.unwrap_or(Value::Null))
}

struct Account {
    did: String,
    token: String,
}

impl Account {
    async fn new() -> Self {
        // atproto-pds names each account's signing key `sk-<unix millis>`, so
        // two accounts created in the same millisecond collide on a unique
        // index and one fails with a 500. Parallel tests hit that reliably, so
        // accounts are created one at a time, a couple of milliseconds apart.
        static CREATING: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
        let _one_at_a_time = CREATING.lock().await;
        tokio::time::sleep(std::time::Duration::from_millis(2)).await;

        let handle = format!("iv{}.test", &Uuid::new_v4().simple().to_string()[..12]);
        let (status, body) = post(
            None,
            "com.atproto.server.createAccount",
            json!({
                "handle": handle,
                "email": format!("{handle}@test.com"),
                "password": "password123",
            }),
        )
        .await;
        assert!(status < 300, "createAccount failed ({status}): {body}");
        Self {
            did: body["did"].as_str().expect("did").to_string(),
            token: body["accessJwt"].as_str().expect("accessJwt").to_string(),
        }
    }

    async fn get(&self, method: &str, params: &[(&str, String)]) -> (u16, Value) {
        let resp = client()
            .get(format!("{PDS}/xrpc/{method}"))
            .query(params)
            .bearer_auth(&self.token)
            .send()
            .await
            .expect("request to atproto-pds failed");
        let status = resp.status().as_u16();
        (status, resp.json().await.unwrap_or(Value::Null))
    }

    async fn post(&self, method: &str, body: Value) -> (u16, Value) {
        post(Some(&self.token), method, body).await
    }

    /// A space in the pre-split shape this server takes: one `policy`.
    async fn new_space(&self) -> String {
        let (status, body) = self
            .post(
                "com.atproto.simplespace.createSpace",
                json!({
                    // `spaceType` and `type` to handle backwards compat.
                    "spaceType": "com.example.forum",
                    "type": "com.example.forum",
                    "skey": "self",
                    "policy": { "$type": "com.atproto.simplespace.defs#memberListPolicy" },
                    "appAccess": { "$type": "com.atproto.simplespace.defs#open" },
                }),
            )
            .await;
        assert!(status < 300, "createSpace failed ({status}): {body}");
        body["uri"].as_str().expect("space uri").to_string()
    }

    async fn write(&self, method: &str, space: &str, mut body: Value) -> Value {
        body["space"] = json!(space);
        body["repo"] = json!(self.did);
        let (status, resp) = self.post(method, body).await;
        assert!(status < 300, "{method} failed ({status}): {resp}");
        resp
    }

    async fn put_note(&self, space: &str, rkey: &str, text: &str) -> Value {
        self.write(
            "com.atproto.space.putRecord",
            space,
            json!({ "collection": NOTE, "rkey": rkey, "record": { "$type": NOTE, "text": text } }),
        )
        .await
    }

    async fn delete_note(&self, space: &str, rkey: &str) {
        self.write(
            "com.atproto.space.deleteRecord",
            space,
            json!({ "collection": NOTE, "rkey": rkey }),
        )
        .await;
    }

    /// The latest commit, fetched and authenticated as native sync does.
    async fn verified_commit(&self, space: &str) -> VerifiedCommit {
        interop_support::verified_latest_commit(PDS, PLC, &self.token, space, &self.did).await
    }

    async fn oplog(&self, space: &str, since: Option<&str>, page_size: u32) -> Vec<RepoOp> {
        collect_repo_ops(space, &self.did, since, |mut params| async move {
            params.push(("limit", page_size.to_string()));
            let (status, body) = self.get("com.atproto.space.listRepoOps", &params).await;
            assert_eq!(status, 200, "listRepoOps failed: {body}");
            Ok(body)
        })
        .await
        .expect("the oplog collects")
    }
}

fn fold_latest(ops: &[RepoOp]) -> LtHashState {
    let mut fold = LtHashState::new();
    for op in latest_op_per_record(ops) {
        if op.action != OpAction::Delete {
            assert!(
                op.value.is_some(),
                "a record's final op must carry its value: {op:?}"
            );
            fold.add(&record_element(
                &op.collection,
                &op.rkey,
                op.cid.as_deref().unwrap(),
            ));
        }
    }
    fold
}

// ---------------------------------------------------------------------------
// Capability detection
// ---------------------------------------------------------------------------

#[tokio::test]
#[ignore]
async fn detection_reports_atproto_pds_as_supported() {
    let got = pds_support::probe(&client(), PDS).await;
    assert!(got.supported, "missing: {:?}", got.missing);
    assert_eq!(got.tier, DetectionTier::Descriptor);
}

#[tokio::test]
#[ignore]
async fn the_probe_tier_would_reach_the_same_answer() {
    // The descriptor answers first; the probe must still agree if the
    // descriptor fails to parse.
    let real = status_of("com.atproto.space.listSpaces").await;
    let control = status_of("com.atproto.space.thisMethodDoesNotExist").await;
    assert_eq!(real, 401);
    assert_ne!(real, control);
}

// ---------------------------------------------------------------------------
// Commits, the oplog, and the migration handoff
// ---------------------------------------------------------------------------

#[tokio::test]
#[ignore]
async fn a_commit_written_by_atproto_pds_verifies_and_agrees_with_our_set_hash() {
    let account = Account::new().await;
    let space = account.new_space().await;

    account.put_note(&space, "a", "a").await;
    account.put_note(&space, "b", "b").await;
    let b2 = account.put_note(&space, "b", "b2").await;
    account.delete_note(&space, "a").await;

    let mut expected = LtHashState::new();
    expected.add(&record_element(NOTE, "b", b2["cid"].as_str().unwrap()));

    let commit = account.verified_commit(&space).await;
    assert_eq!(*commit.hash(), expected.hash());
}

#[tokio::test]
#[ignore]
async fn a_commit_from_another_repo_does_not_verify_as_ours() {
    let alice = Account::new().await;
    let bob = Account::new().await;
    let space = alice.new_space().await;
    alice.put_note(&space, "a", "a").await;

    let alice_doc = interop_support::did_doc(PLC, &alice.did).await;
    let bob_doc = interop_support::did_doc(PLC, &bob.did).await;
    let verify = |fetched: &interop_support::FetchedCommit, repo: &str, doc| {
        verify_remote_commit(
            &fetched.json,
            &space,
            repo,
            doc,
            fetched.exchange.as_ref(),
            &fetched.headers,
        )
    };

    // Alice's commit, presented as Bob's.
    let fetched =
        interop_support::fetch_latest_commit(PDS, &alice.token, &space, &alice.did, &alice_doc)
            .await;
    assert!(verify(&fetched, &alice.did, &alice_doc).is_ok());
    assert!(verify(&fetched, &bob.did, &bob_doc).is_err());

    // Alice's commit, checked against Bob's keys: his signing key for a signed
    // commit, and a MAC keyed to his KEM key for a 0016 one.
    let fetched =
        interop_support::fetch_latest_commit(PDS, &alice.token, &space, &alice.did, &bob_doc).await;
    assert!(verify(&fetched, &alice.did, &bob_doc).is_err());
}

#[tokio::test]
#[ignore]
async fn replaying_the_atproto_pds_oplog_across_pages_reproduces_its_commit() {
    let account = Account::new().await;
    let space = account.new_space().await;

    account.put_note(&space, "a", "a").await;
    account.put_note(&space, "b", "b").await;
    account.put_note(&space, "b", "b2").await;
    account.delete_note(&space, "a").await;
    account.put_note(&space, "c", "c").await;

    let ops = account.oplog(&space, None, 2).await;
    let actions: Vec<OpAction> = ops.iter().map(|o| o.action).collect();
    assert_eq!(
        actions,
        [
            OpAction::Create,
            OpAction::Create,
            OpAction::Update,
            OpAction::Delete,
            OpAction::Create
        ]
    );

    let commit = account.verified_commit(&space).await;
    assert_eq!(fold_latest(&ops).hash(), *commit.hash());

    let cursor = ops.last().unwrap().rev.clone();
    account.put_note(&space, "d", "d").await;
    let later = account.oplog(&space, Some(&cursor), 2).await;
    assert_eq!(later.len(), 1);
    assert_eq!(later[0].rkey, "d");
}

#[tokio::test]
#[ignore]
async fn a_page_ending_inside_a_batch_loses_nothing() {
    // The case pds.js gets wrong; see
    // `pdsjs_drops_ops_when_a_page_ends_inside_a_batch`.
    let account = Account::new().await;
    let space = account.new_space().await;

    let writes: Vec<Value> = ["a", "b", "c"]
        .iter()
        .map(|rkey| {
            json!({
                "$type": "com.atproto.space.applyWrites#create",
                "collection": NOTE,
                "rkey": rkey,
                "value": { "$type": NOTE, "text": rkey },
            })
        })
        .collect();
    account
        .write(
            "com.atproto.space.applyWrites",
            &space,
            json!({ "writes": writes }),
        )
        .await;

    let ops = account.oplog(&space, None, 2).await;
    assert_eq!(ops.len(), 3);
    let commit = account.verified_commit(&space).await;
    assert_eq!(fold_latest(&ops).hash(), *commit.hash());
}

#[tokio::test]
#[ignore]
async fn the_migration_replay_lands_on_atproto_pds_with_the_hash_it_expects() {
    let account = Account::new().await;
    let space = account.new_space().await;

    let records = interop_support::records_awaiting_migration(&space, &account.did, Sample::Full);
    interop_support::replay_as_migration(PDS, &account.token, &space, &account.did, &records).await;

    let disagreements =
        interop_support::cid_disagreements(PDS, &account.token, &space, &account.did, &records)
            .await;
    assert!(disagreements.is_empty(), "{disagreements:#?}");

    let commit = account.verified_commit(&space).await;
    assert_eq!(*commit.hash(), interop_support::migration_expects(&records));
}

#[tokio::test]
#[ignore]
async fn the_migrations_catch_up_lands_on_atproto_pds_with_the_hash_it_expects() {
    let account = Account::new().await;
    let space = account.new_space().await;

    let records = interop_support::records_awaiting_migration(&space, &account.did, Sample::Full);
    interop_support::replay_as_migration(PDS, &account.token, &space, &account.did, &records).await;
    let after = interop_support::changed_while_migrating(&records);
    interop_support::catch_up_as_migration(
        PDS,
        &account.token,
        &space,
        &account.did,
        &records,
        &after,
    )
    .await;

    let disagreements =
        interop_support::cid_disagreements(PDS, &account.token, &space, &account.did, &after).await;
    assert!(disagreements.is_empty(), "{disagreements:#?}");
    let commit = account.verified_commit(&space).await;
    assert_eq!(*commit.hash(), interop_support::migration_expects(&after));
}

// ---------------------------------------------------------------------------
// The member method and the read/write policy split
//
// HappyView sends a PDS no simplespace calls, so none of this reaches it.
// Pinned so a change in atproto-pds is noticed.
// ---------------------------------------------------------------------------

#[tokio::test]
#[ignore]
async fn atproto_pds_serves_only_the_canonical_member_method() {
    // pds.js serves both spellings; this server serves the canonical one alone,
    // so the alternate spelling REQUIRED_METHODS accepts is not what matches it.
    let body: Value = client()
        .get(format!("{PDS}/xrpc/community.lexicon.service.describe"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let methods: Vec<&str> = body["methods"]
        .as_array()
        .expect("methods")
        .iter()
        .filter_map(|m| m["value"].as_str())
        .collect();
    assert!(methods.contains(&"com.atproto.simplespace.putMember"));
    assert!(!methods.contains(&"com.atproto.simplespace.addMember"));
}

#[tokio::test]
#[ignore]
async fn atproto_pds_stores_split_read_and_write_policies() {
    // A space carrying only the split fields keeps them, and getSpace answers
    // with the split alone: the single `policy` field is not echoed back, where
    // pds.js mirrors one into it.
    let account = Account::new().await;
    let (status, body) = account
        .post(
            "com.atproto.simplespace.createSpace",
            json!({
                // `spaceType` and `type` to handle backwards compat.
                "spaceType": "com.example.forum",
                "type": "com.example.forum",
                "skey": "self",
                "readPolicy": Policy::Public,
                "writePolicy": Policy::Public,
                "appAccess": { "$type": "com.atproto.simplespace.defs#open" },
            }),
        )
        .await;
    assert_eq!(status, 200, "createSpace failed: {body}");

    let space = body["uri"].as_str().expect("space uri").to_string();
    let (status, body) = account
        .get("com.atproto.simplespace.getSpace", &[("space", space)])
        .await;
    assert_eq!(status, 200, "getSpace failed: {body}");

    let read: Policy = serde_json::from_value(body["readPolicy"].clone()).expect("readPolicy");
    let write: Policy = serde_json::from_value(body["writePolicy"].clone()).expect("writePolicy");
    assert_eq!(read, Policy::Public, "{body}");
    assert_eq!(write, Policy::Public, "{body}");
    assert!(body.get("policy").is_none(), "{body}");
}
