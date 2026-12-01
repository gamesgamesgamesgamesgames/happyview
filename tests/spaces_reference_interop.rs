//! Interop against the Bluesky reference PDS with permissioned-data support.
//!
//! Ignored by default; they need the stack running:
//!
//!   docker compose -f docker-compose.spaces-alpha.yml up -d --wait
//!   cargo test --test spaces_reference_interop -- --ignored --nocapture
//!   docker compose -f docker-compose.spaces-alpha.yml down -v
//!
//! Run these on their own. The image is amd64-only and runs under emulation on
//! Apple Silicon, which starves the machine enough to time out the Postgres pool
//! the rest of the suite uses.
//!
//! This image is the spec-current reference, so it is where HappyView's own
//! wire shapes (split policies, `putMember`, the oplog) are checked. ZDS runs
//! the same simplespace checks; pds.js predates the 2026-09-10 renames. It
//! serves no capability descriptor, so
//! it is the only real host that exercises the probe tier of detection.

mod interop_support;

use happyview::spaces::lthash::{LtHashState, record_element};
use happyview::spaces::native_client::{
    OpAction, VerifiedCommit, collect_repo_ops, latest_op_per_record, verify_remote_commit,
};
use happyview::spaces::pds_support::{self, DetectionTier};
use happyview::spaces::types::{AppAccess, MemberAccess, Policy, ResolvedMember};
use serde_json::{Value, json};
use uuid::Uuid;

const PDS: &str = "http://localhost:2583";
const PLC: &str = "http://localhost:2584";
const NOTE: &str = "com.example.note";

fn client() -> reqwest::Client {
    reqwest::Client::new()
}

async fn status(path: &str) -> u16 {
    client()
        .get(format!("{PDS}/xrpc/{path}"))
        .send()
        .await
        .expect("request to the alpha PDS failed; is it running?")
        .status()
        .as_u16()
}

async fn get_json(method: &str, token: &str, params: &[(&str, String)]) -> (u16, Value) {
    let resp = client()
        .get(format!("{PDS}/xrpc/{method}"))
        .query(params)
        .bearer_auth(token)
        .send()
        .await
        .expect("request to the alpha PDS failed; is it running?");
    let status = resp.status().as_u16();
    (status, resp.json().await.unwrap_or(Value::Null))
}

async fn post_json(method: &str, token: Option<&str>, body: Value) -> (u16, Value) {
    let mut req = client().post(format!("{PDS}/xrpc/{method}")).json(&body);
    if let Some(token) = token {
        req = req.bearer_auth(token);
    }
    let resp = req
        .send()
        .await
        .expect("request to the alpha PDS failed; is it running?");
    let status = resp.status().as_u16();
    (status, resp.json().await.unwrap_or(Value::Null))
}

/// A signed-in account on the reference PDS.
struct Account {
    did: String,
    token: String,
}

impl Account {
    /// A fresh account. The reference PDS accepts a password session as well as
    /// OAuth, so no OAuth client is needed to drive it.
    async fn new() -> Self {
        let handle = format!("iv{}.test", &Uuid::new_v4().simple().to_string()[..12]);
        let (status, body) = post_json(
            "com.atproto.server.createAccount",
            None,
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

    async fn create_space(&self, read: &Policy, write: &Policy, app: &AppAccess) -> String {
        let (status, body) = post_json(
            "com.atproto.simplespace.createSpace",
            Some(&self.token),
            json!({
                // `spaceType` for the October 2026 alpha and later, `type` for
                // the image before it. Each ignores the other.
                "spaceType": "com.example.forum",
                "type": "com.example.forum",
                "skey": "self",
                // Serialized from HappyView's own types, so acceptance here is a
                // check on how we encode the unions, not just on the host.
                "readPolicy": read,
                "writePolicy": write,
                "appAccess": app,
            }),
        )
        .await;
        assert!(status < 300, "createSpace failed ({status}): {body}");
        body["uri"].as_str().expect("space uri").to_string()
    }

    async fn default_space(&self) -> String {
        self.create_space(&Policy::MemberList, &Policy::MemberList, &AppAccess::Open)
            .await
    }

    async fn write(&self, method: &str, space: &str, mut body: Value) -> Value {
        body["space"] = json!(space);
        body["repo"] = json!(self.did);
        let (status, resp) = post_json(method, Some(&self.token), body).await;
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

    /// Every op since `since`, paged with `page_size` through HappyView's own
    /// collector.
    async fn oplog(
        &self,
        space: &str,
        since: Option<&str>,
        page_size: u32,
    ) -> Vec<happyview::spaces::native_client::RepoOp> {
        collect_repo_ops(space, &self.did, since, |mut params| async move {
            params.push(("limit", page_size.to_string()));
            let (status, body) =
                get_json("com.atproto.space.listRepoOps", &self.token, &params).await;
            assert_eq!(status, 200, "listRepoOps failed: {body}");
            Ok(body)
        })
        .await
        .expect("the oplog collects")
    }
}

// ---------------------------------------------------------------------------
// Capability detection
// ---------------------------------------------------------------------------

#[tokio::test]
#[ignore]
async fn detection_reports_the_reference_pds_as_supported_by_probing() {
    // With no descriptor to read, detection must still recognise this host by
    // probing.
    let got = pds_support::probe(&client(), PDS).await;
    assert!(got.supported, "missing: {:?}", got.missing);
    assert_eq!(got.tier, DetectionTier::Probe);
}

#[tokio::test]
#[ignore]
async fn reference_pds_does_not_serve_the_capability_descriptor() {
    // The reference PDS implements no `community.lexicon.service.describe`, so
    // describe-only detection would report "no spaces" for it. This is why
    // detection has the XRPC probe fallback.
    //
    // The status is 400, not 404, so detection must treat any non-200 as "no
    // answer, fall through" rather than special-casing 404.
    let code = status("community.lexicon.service.describe").await;
    assert_ne!(
        code, 200,
        "the alpha PDS now serves a descriptor; detection can prefer tier 1 for it"
    );
}

#[tokio::test]
#[ignore]
async fn unauthenticated_space_method_proves_the_route_exists() {
    // A spaces method that requires auth answers 401 when present. That is the
    // positive signal the fallback probe reads.
    let code = status("com.atproto.space.listSpaces").await;
    assert_eq!(
        code, 401,
        "expected AuthMissing from a present-but-protected spaces route"
    );
}

#[tokio::test]
#[ignore]
async fn control_probe_distinguishes_a_missing_route() {
    // A method that cannot exist must answer differently from a real one, or the
    // probe says nothing about whether the feature is present.
    let real = status("com.atproto.space.listSpaces").await;
    let control = status("com.atproto.space.thisMethodDoesNotExist").await;

    assert_ne!(
        real, control,
        "control probe matched the real probe; capability detection would be unreliable"
    );
    assert_eq!(control, 400, "missing routes answer InvalidRequest");
}

#[tokio::test]
#[ignore]
async fn probe_must_use_an_auth_gated_method() {
    // A missing route answers 400, and so does a present route that rejects
    // missing query params. `simplespace.getSpace` is therefore indistinguishable
    // from a route that does not exist and cannot serve as a probe. Only an
    // auth-gated method (401) gives an unambiguous signal.
    let get_space = status("com.atproto.simplespace.getSpace").await;
    let control = status("com.atproto.space.thisMethodDoesNotExist").await;

    assert_eq!(
        get_space, control,
        "if these ever differ, getSpace becomes usable as a probe and this test can go"
    );
}

// ---------------------------------------------------------------------------
// Commits
// ---------------------------------------------------------------------------

#[tokio::test]
#[ignore]
async fn a_commit_written_by_the_reference_pds_verifies_and_agrees_with_our_set_hash() {
    let account = Account::new().await;
    let space = account.default_space().await;

    // Creates, an overwrite and a delete, so the hash covers every transition
    // rather than only additions.
    account.put_note(&space, "a", "a").await;
    account.put_note(&space, "b", "b").await;
    let b2 = account.put_note(&space, "b", "b2").await;
    account.delete_note(&space, "a").await;

    let mut expected = LtHashState::new();
    expected.add(&record_element(NOTE, "b", b2["cid"].as_str().unwrap()));

    let commit = account.verified_commit(&space).await;
    assert_eq!(
        *commit.hash(),
        expected.hash(),
        "our set hash disagrees with the reference PDS over the same records"
    );
}

#[tokio::test]
#[ignore]
async fn a_commit_from_another_repo_does_not_verify_as_ours() {
    // Verification binds the commit to its space and author. A commit lifted
    // from one account's repo must not pass as another's, or a host could
    // replay a stale or foreign state during migration.
    let alice = Account::new().await;
    let bob = Account::new().await;
    let space = alice.default_space().await;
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
async fn the_migration_replay_lands_on_the_reference_pds_with_the_hash_it_expects() {
    let account = Account::new().await;
    let space = account.default_space().await;
    let (did, token) = (account.did.clone(), account.token.clone());

    let records =
        interop_support::records_awaiting_migration(&space, &did, interop_support::Sample::Full);
    interop_support::replay_as_migration(PDS, &token, &space, &did, &records).await;

    let disagreements =
        interop_support::cid_disagreements(PDS, &token, &space, &did, &records).await;
    assert!(disagreements.is_empty(), "{disagreements:#?}");

    let commit = account.verified_commit(&space).await;
    assert_eq!(*commit.hash(), interop_support::migration_expects(&records));
}

#[tokio::test]
#[ignore]
async fn the_migrations_catch_up_lands_on_the_reference_pds_with_the_hash_it_expects() {
    let account = Account::new().await;
    let space = account.default_space().await;
    let (did, token) = (account.did.clone(), account.token.clone());

    let records =
        interop_support::records_awaiting_migration(&space, &did, interop_support::Sample::Full);
    interop_support::replay_as_migration(PDS, &token, &space, &did, &records).await;
    let after = interop_support::changed_while_migrating(&records);
    interop_support::catch_up_as_migration(PDS, &token, &space, &did, &records, &after).await;

    let disagreements = interop_support::cid_disagreements(PDS, &token, &space, &did, &after).await;
    assert!(disagreements.is_empty(), "{disagreements:#?}");
    let commit = account.verified_commit(&space).await;
    assert_eq!(*commit.hash(), interop_support::migration_expects(&after));
}

// ---------------------------------------------------------------------------
// The oplog, which native sync reads
// ---------------------------------------------------------------------------

/// Fold the records that survive an op window, the way native sync applies it.
fn fold_latest(ops: &[happyview::spaces::native_client::RepoOp]) -> LtHashState {
    let mut fold = LtHashState::new();
    for op in latest_op_per_record(ops) {
        match op.action {
            OpAction::Delete => {}
            OpAction::Create | OpAction::Update => {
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
    }
    fold
}

#[tokio::test]
#[ignore]
async fn replaying_the_oplog_reproduces_the_hosts_commit() {
    // Native sync's correctness condition: our reading of the ops (actions
    // implied by null CIDs, superseded values withheld) must rebuild the state
    // the host signed.
    let account = Account::new().await;
    let space = account.default_space().await;

    account.put_note(&space, "a", "a").await;
    account.put_note(&space, "b", "b").await;
    account.put_note(&space, "b", "b2").await;
    account.delete_note(&space, "a").await;
    account.put_note(&space, "c", "c").await;

    let ops = account.oplog(&space, None, 100).await;
    let actions: Vec<OpAction> = ops.iter().map(|o| o.action).collect();
    assert_eq!(
        actions,
        [
            OpAction::Create,
            OpAction::Create,
            OpAction::Update,
            OpAction::Delete,
            OpAction::Create
        ],
        "the host sends no action; each must be inferred from its CIDs"
    );

    let commit = account.verified_commit(&space).await;
    assert_eq!(fold_latest(&ops).hash(), *commit.hash());
}

#[tokio::test]
#[ignore]
async fn a_repo_longer_than_one_page_is_collected_in_full() {
    // With a page size far below the op count, stopping at the first page would
    // leave the fold short and the sync permanently diverged.
    let account = Account::new().await;
    let space = account.default_space().await;
    for i in 0..7 {
        account.put_note(&space, &format!("r{i}"), "x").await;
    }

    let ops = account.oplog(&space, None, 2).await;
    assert_eq!(ops.len(), 7, "every page must be followed");

    let commit = account.verified_commit(&space).await;
    assert_eq!(fold_latest(&ops).hash(), *commit.hash());
}

#[tokio::test]
#[ignore]
async fn syncing_from_a_cursor_returns_only_later_ops() {
    // Native sync resumes from the last rev it applied. The host must treat
    // `since` as exclusive, or every sync re-applies its final op.
    let account = Account::new().await;
    let space = account.default_space().await;
    account.put_note(&space, "a", "a").await;
    let cursor = account
        .oplog(&space, None, 100)
        .await
        .last()
        .unwrap()
        .rev
        .clone();

    account.put_note(&space, "b", "b").await;
    let later = account.oplog(&space, Some(&cursor), 100).await;
    assert_eq!(later.len(), 1);
    assert_eq!(later[0].rkey, "b");
}

// ---------------------------------------------------------------------------
// simplespace: HappyView's types against the reference encoding
// ---------------------------------------------------------------------------

#[tokio::test]
#[ignore]
async fn our_policy_and_app_access_unions_round_trip_through_the_reference_pds() {
    let account = Account::new().await;
    let read = Policy::Public;
    let write = Policy::ManagingApp {
        managing_app: "did:web:app.example#atproto_space".into(),
    };
    let app = AppAccess::AllowList {
        allowed: vec!["https://app.example/client-metadata.json".into()],
    };
    let space = account.create_space(&read, &write, &app).await;

    let (status, body) = get_json(
        "com.atproto.simplespace.getSpace",
        &account.token,
        &[("space", space.clone())],
    )
    .await;
    assert_eq!(status, 200, "getSpace failed: {body}");

    let got_read: Policy = serde_json::from_value(body["readPolicy"].clone()).expect("readPolicy");
    let got_write: Policy =
        serde_json::from_value(body["writePolicy"].clone()).expect("writePolicy");
    let got_app: AppAccess = serde_json::from_value(body["appAccess"].clone()).expect("appAccess");
    assert_eq!(got_read, read);
    assert_eq!(got_write, write);
    assert_eq!(got_app, app);
}

#[tokio::test]
#[ignore]
async fn our_member_shape_round_trips_through_put_member_and_list_members() {
    let account = Account::new().await;
    let space = account.default_space().await;
    let other = Account::new().await;

    let member = ResolvedMember {
        did: other.did.clone(),
        access: MemberAccess::READ,
    };
    let mut body = serde_json::to_value(&member).unwrap();
    body["space"] = json!(space);
    let (status, resp) = post_json(
        "com.atproto.simplespace.putMember",
        Some(&account.token),
        body,
    )
    .await;
    assert!(status < 300, "putMember failed ({status}): {resp}");

    // putMember is an upsert: granting write afterwards must replace, not
    // duplicate or reject.
    let mut body = serde_json::to_value(ResolvedMember {
        did: other.did.clone(),
        access: MemberAccess {
            read: true,
            write: true,
            read_self: false,
        },
    })
    .unwrap();
    body["space"] = json!(space);
    let (status, resp) = post_json(
        "com.atproto.simplespace.putMember",
        Some(&account.token),
        body,
    )
    .await;
    assert!(status < 300, "second putMember failed ({status}): {resp}");

    let (status, body) = get_json(
        "com.atproto.simplespace.listMembers",
        &account.token,
        &[("space", space)],
    )
    .await;
    assert_eq!(status, 200, "listMembers failed: {body}");

    let members: Vec<ResolvedMember> =
        serde_json::from_value(body["members"].clone()).expect("members parse as ours");
    let found: Vec<_> = members.iter().filter(|m| m.did == other.did).collect();
    assert_eq!(found.len(), 1, "putMember must upsert");
    assert!(found[0].access.read && found[0].access.write);
}

// ---------------------------------------------------------------------------
// Space blobs
// ---------------------------------------------------------------------------

/// An XRPC client authenticated with the account's password session, so
/// HappyView's own blob fetch can be driven against the reference PDS without
/// an OAuth grant.
struct BearerClient {
    token: String,
}

impl atrium_xrpc::HttpClient for BearerClient {
    async fn send_http(
        &self,
        request: atrium_xrpc::http::Request<Vec<u8>>,
    ) -> Result<
        atrium_xrpc::http::Response<Vec<u8>>,
        Box<dyn std::error::Error + Send + Sync + 'static>,
    > {
        happyview::http_retry::HappyViewHttpClient::new(client())
            .send_http(request)
            .await
    }
}

impl atrium_xrpc::XrpcClient for BearerClient {
    fn base_uri(&self) -> String {
        PDS.to_string()
    }

    async fn authorization_token(
        &self,
        _is_refresh: bool,
    ) -> Option<atrium_xrpc::types::AuthorizationToken> {
        Some(atrium_xrpc::types::AuthorizationToken::Bearer(
            self.token.clone(),
        ))
    }
}

/// A blob that only a space record references: the reference PDS refuses it
/// through public `sync.getBlob` and serves it through `space.getBlob`, which
/// is the call HappyView now makes for a native repo.
#[tokio::test]
#[ignore]
async fn a_space_only_blob_is_served_by_space_get_blob_and_not_by_sync() {
    let account = Account::new().await;
    let space = account.default_space().await;

    let bytes: Vec<u8> = b"\x89PNG space-only blob "
        .iter()
        .copied()
        .chain(Uuid::new_v4().as_bytes().iter().copied())
        .collect();
    let resp = client()
        .post(format!("{PDS}/xrpc/com.atproto.repo.uploadBlob"))
        .bearer_auth(&account.token)
        .header("content-type", "image/png")
        .body(bytes.clone())
        .send()
        .await
        .expect("uploadBlob");
    assert!(
        resp.status().is_success(),
        "uploadBlob failed: {}",
        resp.status()
    );
    let uploaded: Value = resp.json().await.expect("uploadBlob json");
    let blob = uploaded["blob"].clone();
    let cid = blob["ref"]["$link"].as_str().expect("blob cid").to_string();

    account
        .write(
            "com.atproto.space.putRecord",
            &space,
            json!({
                "collection": NOTE,
                "rkey": "with-blob",
                "record": { "$type": NOTE, "text": "has a blob", "image": blob },
            }),
        )
        .await;

    let public = client()
        .get(format!("{PDS}/xrpc/com.atproto.sync.getBlob"))
        .query(&[("did", account.did.as_str()), ("cid", cid.as_str())])
        .send()
        .await
        .expect("sync.getBlob");
    assert!(
        !public.status().is_success(),
        "public sync.getBlob served a space-only blob"
    );

    let state = happyview::test_support::test_state_with_pool(
        happyview::test_support::migrated_memory_pool().await,
    );
    let session = BearerClient {
        token: account.token.clone(),
    };
    let (got, content_type) =
        happyview::spaces::native_client::get_blob(&state, &session, &space, &account.did, &cid)
            .await
            .expect("space.getBlob serves the blob");
    assert_eq!(got.to_vec(), bytes);
    assert_eq!(content_type, "image/png");

    // A CID no record in the space references is not served, so the endpoint
    // reveals nothing about blobs outside the space.
    let other = happyview::cid_verify::raw_cid(b"never uploaded")
        .unwrap()
        .to_string();
    happyview::spaces::native_client::get_blob(&state, &session, &space, &account.did, &other)
        .await
        .expect_err("an unreferenced blob is not served");
}

/// A blob the reference PDS serves to HappyView with a space credential
/// HappyView issues itself, as the authority of a space on a DID of its own:
/// what `getBlob` does for a native repo when HappyView holds no OAuth session
/// for the author. The space's DID is published to the stack's PLC directory,
/// where the PDS resolves the key that signed the credential.
#[tokio::test]
#[ignore]
async fn the_reference_pds_accepts_a_space_credential_happyview_issues_itself() {
    let account = Account::new().await;

    let mut state = happyview::test_support::test_state_with_pool(
        happyview::test_support::migrated_memory_pool().await,
    );
    state.config.plc_url = PLC.to_string();
    state.config.public_url = "https://happyview.interop.test".to_string();
    let skey = format!("k{}", &Uuid::new_v4().simple().to_string()[..10]);
    let space_did = happyview::spaces::authority::create(
        &state,
        &account.did,
        "com.example.forum",
        &skey,
        None,
    )
    .await
    .expect("the space DID is published");
    let now = happyview::db::now_rfc3339();
    let space = happyview::spaces::types::Space {
        id: Uuid::new_v4().to_string(),
        did: space_did.clone(),
        authority_did: space_did.clone(),
        creator_did: account.did.clone(),
        type_nsid: "com.example.forum".into(),
        skey: skey.clone(),
        display_name: None,
        description: None,
        read_policy: Policy::MemberList,
        write_policy: Policy::MemberList,
        app_access: AppAccess::Open,
        config: Default::default(),
        revision: None,
        created_at: now.clone(),
        updated_at: now,
    };
    // The `at://` form, which every image of the reference PDS takes; the
    // fetch names the space in whichever form the PDS turns out to take.
    let space_uri = format!("at://{space_did}/space/com.example.forum/{skey}");

    let bytes: Vec<u8> = b"\x89PNG host-credential blob "
        .iter()
        .copied()
        .chain(Uuid::new_v4().as_bytes().iter().copied())
        .collect();
    let resp = client()
        .post(format!("{PDS}/xrpc/com.atproto.repo.uploadBlob"))
        .bearer_auth(&account.token)
        .header("content-type", "image/png")
        .body(bytes.clone())
        .send()
        .await
        .expect("uploadBlob");
    assert!(
        resp.status().is_success(),
        "uploadBlob failed: {}",
        resp.status()
    );
    let blob = resp.json::<Value>().await.expect("uploadBlob json")["blob"].clone();
    let cid = blob["ref"]["$link"].as_str().expect("blob cid").to_string();
    account
        .write(
            "com.atproto.space.putRecord",
            &space_uri,
            json!({
                "collection": NOTE,
                "rkey": "with-blob",
                "record": { "$type": NOTE, "text": "has a blob", "image": blob },
            }),
        )
        .await;

    let (got, content_type) =
        // The account's DID document names the PDS's address inside its own
        // network; the test reaches it on the published port.
        happyview::spaces::native_client::get_blob_as_host_via(
            &state,
            &space,
            &account.did,
            &cid,
            Some(PDS),
        )
        .await
        .expect("the reference PDS accepts HappyView's credential");
    assert_eq!(got.to_vec(), bytes);
    assert_eq!(content_type, "image/png");
}
