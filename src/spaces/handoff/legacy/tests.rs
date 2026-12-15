//! Moving a space on its creator's own DID onto their PDS, against a fake
//! PDS and directory: each must-fix from the design reviews as a test.

use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

use super::*;
use crate::spaces::handoff::store;
use crate::spaces::types::{AppAccess, Policy};

const CREATOR: &str = "did:plc:creatorlegacyaaaaaaaaaaa";
const CLIENT: &str = "client-1";
const KEY: &str = "key-1";
const FULL_GRANT: &str = "atproto space:com.example.forum?manage=create&manage=update space:com.example.forum?collection=*&action=read&action=create&action=update&action=delete";

#[derive(Clone, Copy, Default)]
struct Pds {
    /// A space is already at the address on the PDS, with this policy.
    space_there: Option<bool>,
    /// The creator already has a repo in the space there that isn't ours.
    stray_repo: bool,
    /// The creator holds no records in the space here.
    no_records: bool,
    /// The space there lists a writer the move didn't send.
    extra_writer: bool,
}

struct World {
    state: AppState,
    pds: MockServer,
    _plc: MockServer,
    space: Space,
}

fn ok(body: serde_json::Value) -> ResponseTemplate {
    ResponseTemplate::new(200).set_body_json(body)
}

fn refused(error: &str) -> ResponseTemplate {
    ResponseTemplate::new(400)
        .set_body_json(serde_json::json!({ "error": error, "message": error }))
}

async fn on(server: &MockServer, verb: &str, nsid: &str, answer: ResponseTemplate, priority: u8) {
    Mock::given(method(verb))
        .and(path(format!("/xrpc/{nsid}")))
        .respond_with(answer)
        .with_priority(priority)
        .mount(server)
        .await;
}

async fn world(behaviour: Pds) -> World {
    let mut state = crate::test_support::test_state_with_pool(
        crate::test_support::migrated_memory_pool().await,
    );
    state.config.public_url = "https://hv.example".into();
    crate::test_support::provision_space_signing_key(&state).await;
    crate::oauth::client_keys::ensure_instance_key(
        &state.db,
        state.db_backend,
        state.config.keyring().as_ref(),
    )
    .await
    .unwrap();
    {
        let sealed = crate::plugin::encryption::encrypt(
            &crate::test_support::TEST_ENCRYPTION_KEY,
            &[0x33u8; 32],
        )
        .unwrap();
        crate::service_identity::upsert_identity(
            &state.db,
            state.db_backend,
            &crate::service_identity::IdentityMode::DidPlc,
            Some("did:plc:happyviewlegacyaaaaaaaa"),
            Some(&base64::engine::general_purpose::STANDARD.encode(sealed)),
            None,
            None,
        )
        .await
        .unwrap();
    }
    crate::admin::settings::put_setting(&state.db, SETTING, "on", state.db_backend)
        .await
        .unwrap();

    let pds = MockServer::start().await;
    let port = url::Url::parse(&pds.uri()).unwrap().port().unwrap();
    on(
        &pds,
        "GET",
        "com.atproto.server.describeServer",
        ok(serde_json::json!({ "did": format!("did:web:127.0.0.1%3a{port}"), "availableUserDomains": [".test"] })),
        5,
    )
    .await;
    on(
        &pds,
        "GET",
        "com.atproto.space.exportSpaceMeta",
        refused("InvalidRequest"),
        5,
    )
    .await;
    on(
        &pds,
        "POST",
        "com.atproto.space.importSpaceMeta",
        ok(serde_json::json!({})),
        5,
    )
    .await;
    on(
        &pds,
        "POST",
        "com.atproto.space.importRepo",
        ok(serde_json::json!({})),
        5,
    )
    .await;
    on(
        &pds,
        "POST",
        "com.atproto.space.deleteSpace",
        ok(serde_json::json!({})),
        5,
    )
    .await;
    on(
        &pds,
        "POST",
        "com.atproto.space.removeWriter",
        ok(serde_json::json!({})),
        5,
    )
    .await;
    on(
        &pds,
        "POST",
        "com.atproto.space.authorizeSpaceSync",
        ok(serde_json::json!({
            "credential": "c",
            "expiresAt": (chrono::Utc::now() + chrono::Duration::hours(1)).to_rfc3339(),
        })),
        5,
    )
    .await;
    on(
        &pds,
        "GET",
        "com.atproto.space.listWriters",
        ok(if behaviour.extra_writer {
            serde_json::json!({ "repos": [{ "repo": "did:plc:someoneelse", "repoRev": "3a", "spaceRev": "3a" }] })
        } else {
            serde_json::json!({ "repos": [] })
        }),
        5,
    )
    .await;
    on(
        &pds,
        "GET",
        "com.atproto.space.getDelegationToken",
        ok(serde_json::json!({ "token": "t" })),
        5,
    )
    .await;

    let plc = MockServer::start().await;
    state.config.plc_url = plc.uri();
    Mock::given(method("GET"))
        .and(path(format!("/{CREATOR}")))
        .respond_with(ok(serde_json::json!({
            "id": CREATOR,
            "service": [{ "id": "#atproto_pds", "type": "AtprotoPersonalDataServer", "serviceEndpoint": pds.uri() }],
        })))
        .mount(&plc)
        .await;

    let now = crate::db::now_rfc3339();
    let space = Space {
        id: uuid::Uuid::new_v4().to_string(),
        did: CREATOR.into(),
        authority_did: CREATOR.into(),
        creator_did: CREATOR.into(),
        type_nsid: "com.example.forum".into(),
        skey: "general".into(),
        display_name: None,
        description: None,
        read_policy: Policy::MemberList,
        write_policy: Policy::MemberList,
        app_access: AppAccess::Open,
        config: Default::default(),
        revision: None,
        created_at: now.clone(),
        updated_at: now.clone(),
    };
    crate::spaces::db::create_space(&state.db, state.db_backend, &space)
        .await
        .unwrap();
    // The creator holds one record in the space, hosted here.
    let record = serde_json::json!({ "$type": "com.example.note", "text": "hi" });
    let cbor = crate::cid_verify::record_to_dag_cbor(&record).unwrap();
    let cid = crate::cid_verify::dag_cbor_cid(&cbor).unwrap().to_string();
    if !behaviour.no_records {
        crate::db::query(
            "INSERT INTO happyview_space_records (uri, space_id, author_did, collection, rkey, record, cid, indexed_at) VALUES (?, ?, ?, 'com.example.note', 'r1', ?, ?, ?)",
        )
        .bind(format!("at://{CREATOR}/com.example.note/r1"))
        .bind(&space.id)
        .bind(CREATOR)
        .bind(record.to_string())
        .bind(&cid)
        .bind(&now)
        .execute(&state.db)
        .await
        .unwrap();
    }
    {
        let mut conn = state.db.acquire().await.unwrap();
        crate::spaces::db::get_or_create_repo_state(
            &mut conn,
            state.db_backend,
            &space.id,
            CREATOR,
        )
        .await
        .unwrap();
    }

    let policy = crate::spaces::handoff::job::target_policy(&state, &space)
        .await
        .unwrap();
    match behaviour.space_there {
        // Not there for the start's check and the import's re-check; ours
        // once imported.
        None => {
            Mock::given(method("GET"))
                .and(path("/xrpc/com.atproto.space.getSpace"))
                .respond_with(refused("SpaceNotFound"))
                .with_priority(2)
                .up_to_n_times(2)
                .mount(&pds)
                .await;
            on(
                &pds,
                "GET",
                "com.atproto.space.getSpace",
                ok(serde_json::json!({ "policy": policy.clone() })),
                3,
            )
            .await
        }
        Some(ours) => {
            let shown = if ours {
                policy.clone()
            } else {
                serde_json::json!({ "$type": "com.atproto.memberspace.policy" })
            };
            on(
                &pds,
                "GET",
                "com.atproto.space.getSpace",
                ok(serde_json::json!({ "policy": shown })),
                5,
            )
            .await
        }
    }
    if behaviour.stray_repo {
        on(
            &pds,
            "GET",
            "com.atproto.space.getLatestCommit",
            ok(serde_json::json!({ "commit": { "rev": "3zzz", "data": { "$bytes": "AAAA" } } })),
            5,
        )
        .await;
    } else {
        // None before the import; ours after it.
        let mut fold = crate::spaces::lthash::LtHashState::new();
        fold.add(&crate::spaces::lthash::record_element(
            "com.example.note",
            "r1",
            &cid,
        ));
        Mock::given(method("GET"))
            .and(path("/xrpc/com.atproto.space.getLatestCommit"))
            .respond_with(refused("RepoNotFound"))
            .with_priority(1)
            .up_to_n_times(1)
            .mount(&pds)
            .await;
        on(
            &pds,
            "GET",
            "com.atproto.space.getLatestCommit",
            ok(serde_json::json!({ "commit": {
                "rev": "3pdsrev",
                "data": { "$bytes": base64::engine::general_purpose::STANDARD_NO_PAD.encode(fold.hash()) },
            } })),
            5,
        )
        .await;
    }
    FAKE_SESSIONS.insert(
        (format!("{CLIENT}{}", space.id), KEY.into()),
        (CREATOR.into(), pds.uri(), FULL_GRANT.into()),
    );
    World {
        state,
        pds,
        _plc: plc,
        space,
    }
}

impl World {
    fn client(&self) -> String {
        format!("{CLIENT}{}", self.space.id)
    }

    async fn start(&self) -> Result<String, AppError> {
        let checked = check(&self.state, &self.space, CREATOR, &self.client(), KEY).await?;
        start(&self.state, &self.space, checked).await
    }

    async fn job(&self) -> Job {
        let (id,): (String,) =
            crate::db::query_as("SELECT id FROM happyview_jobs ORDER BY created_at DESC LIMIT 1")
                .fetch_one(&self.state.db)
                .await
                .unwrap();
        crate::jobs::db::get_job(&self.state, &id)
            .await
            .unwrap()
            .unwrap()
    }

    async fn hosting(&self) -> Hosting {
        crate::spaces::hosting::of(&self.state.db, self.state.db_backend, &self.space.id)
            .await
            .unwrap()
    }

    async fn calls(&self, nsid: &str) -> usize {
        let wanted = format!("/xrpc/{nsid}");
        self.pds
            .received_requests()
            .await
            .unwrap()
            .iter()
            .filter(|r| r.url.path() == wanted)
            .count()
    }
}

#[tokio::test]
async fn a_space_on_its_creators_did_moves_to_their_pds() {
    let w = world(Pds::default()).await;
    let id = w.start().await.unwrap();
    let outcome = run(&w.state, &w.job().await, &id).await;
    assert!(
        matches!(outcome, NativeOutcome::Completed(_)),
        "{:?}",
        store::get(&w.state, &id).await.unwrap()
    );
    assert_eq!(w.hosting().await, Hosting::Delegated);
    assert_eq!(w.calls("com.atproto.space.importSpaceMeta").await, 1);
    assert_eq!(w.calls("com.atproto.space.importRepo").await, 1);
    // Must-fix 5: the creator's repo is read from their PDS now, at the rev
    // the PDS gave it.
    let mut conn = w.state.db.acquire().await.unwrap();
    let row =
        crate::spaces::db::read_repo_state(&mut conn, w.state.db_backend, &w.space.id, CREATOR)
            .await
            .unwrap()
            .unwrap();
    assert_eq!(row.host_mode.as_str(), "native");
    assert_eq!(row.rev.as_deref(), Some("3pdsrev"));
    drop(conn);
    let moved = store::user_move(&w.state, &id).await.unwrap();
    assert!(moved.import_started_at.is_some() && moved.imported_at.is_some());
    // The old per-space credentials are no longer issued or honoured.
    assert!(
        crate::spaces::auth::space_verifying_key(
            &w.state.db,
            w.state.db_backend,
            &w.state.config.keyring().unwrap(),
            &w.state.config.public_url,
            &w.space,
        )
        .await
        .is_err()
    );
}

/// Hosting is per space: moving one of a creator's spaces leaves the
/// others hosted here.
#[tokio::test]
async fn another_space_of_the_same_creator_stays_hosted() {
    let w = world(Pds::default()).await;
    let mut other = w.space.clone();
    other.id = uuid::Uuid::new_v4().to_string();
    other.skey = "other".into();
    crate::spaces::db::create_space(&w.state.db, w.state.db_backend, &other)
        .await
        .unwrap();
    let id = w.start().await.unwrap();
    run(&w.state, &w.job().await, &id).await;
    assert_eq!(w.hosting().await, Hosting::Delegated);
    assert_eq!(
        crate::spaces::hosting::of(&w.state.db, w.state.db_backend, &other.id)
            .await
            .unwrap(),
        Hosting::Hosted
    );
}

/// Must-fix 2 (resume): a space already at the address that this move
/// didn't send is never touched; the move stops before importing anything.
#[tokio::test]
async fn a_space_someone_else_made_there_stops_the_move() {
    let w = world(Pds {
        space_there: Some(false),
        ..Default::default()
    })
    .await;
    assert!(w.start().await.is_err(), "refused before it starts");

    // Found only once the move is under way (made in between): stopped, not
    // overwritten, and the space is hosted here again.
    let w = world(Pds::default()).await;
    let id = w.start().await.unwrap();
    on(
        &w.pds,
        "GET",
        "com.atproto.space.getSpace",
        ok(serde_json::json!({ "policy": { "$type": "com.atproto.memberspace.policy" } })),
        1,
    )
    .await;
    assert!(matches!(
        run(&w.state, &w.job().await, &id).await,
        NativeOutcome::Failed(_)
    ));
    assert_eq!(w.calls("com.atproto.space.importSpaceMeta").await, 0);
    assert_eq!(
        w.calls("com.atproto.space.deleteSpace").await,
        0,
        "not ours to delete"
    );
    assert_eq!(w.hosting().await, Hosting::Hosted);
}

/// Must-fix 1: an import whose answer was lost is recognised on resume by
/// its marker, and not sent again.
#[tokio::test]
async fn a_lost_import_answer_resumes_without_importing_again() {
    let w = world(Pds::default()).await;
    let id = w.start().await.unwrap();
    // The import was sent and landed, but its answer never came back.
    store::mark_import(&w.state, &id, false).await.unwrap();
    let policy = crate::spaces::handoff::job::target_policy(&w.state, &w.space)
        .await
        .unwrap();
    on(
        &w.pds,
        "GET",
        "com.atproto.space.getSpace",
        ok(serde_json::json!({ "policy": policy })),
        1,
    )
    .await;
    let outcome = run(&w.state, &w.job().await, &id).await;
    assert!(
        matches!(outcome, NativeOutcome::Completed(_)),
        "{outcome:?}"
    );
    assert_eq!(w.calls("com.atproto.space.importSpaceMeta").await, 0);
    assert_eq!(w.hosting().await, Hosting::Delegated);
}

/// Must-fix 3: an import replaces whatever repo is there, so it is never
/// sent over one. The move is held, frozen, for an admin.
#[tokio::test]
async fn a_repo_already_there_is_never_imported_over_and_holds_the_move() {
    let w = world(Pds {
        stray_repo: true,
        ..Default::default()
    })
    .await;
    let id = w.start().await.unwrap();
    let outcome = run(&w.state, &w.job().await, &id).await;
    assert!(
        matches!(outcome, NativeOutcome::Completed(_)),
        "{outcome:?}"
    );
    assert_eq!(w.calls("com.atproto.space.importSpaceMeta").await, 1);
    assert_eq!(
        w.calls("com.atproto.space.importRepo").await,
        0,
        "never over a repo"
    );
    assert_eq!(w.calls("com.atproto.space.deleteSpace").await, 0);
    assert!(
        store::user_move(&w.state, &id)
            .await
            .unwrap()
            .held_at
            .is_some()
    );
    assert_eq!(
        store::get(&w.state, &id).await.unwrap().unwrap().state,
        store::ACTIVE
    );
    assert_eq!(w.hosting().await, Hosting::HandingOff, "still frozen");
    let shown = serde_json::to_value(
        store::view(&w.state, store::get(&w.state, &id).await.unwrap().unwrap())
            .await
            .unwrap(),
    )
    .unwrap();
    assert_eq!(shown["id"], id);
    assert_eq!(shown["kind"], "user_authority");
    assert!(shown["move"]["heldAt"].is_string(), "{shown}");
    assert!(shown["move"]["importStartedAt"].is_string(), "{shown}");
    // A run while held does nothing.
    run(&w.state, &w.job().await, &id).await;
    assert_eq!(w.calls("com.atproto.space.importSpaceMeta").await, 1);
}

/// An admin abandons a held move: the copy it made is deleted, and the
/// space is hosted here again.
#[tokio::test]
async fn an_admin_abandons_a_held_move() {
    let w = world(Pds {
        stray_repo: true,
        ..Default::default()
    })
    .await;
    let id = w.start().await.unwrap();
    run(&w.state, &w.job().await, &id).await;
    let guard = crate::spaces::handoff::control::lock(&w.space.id).await;
    abandon_held(&w.state, "did:plc:admin", &w.space, guard)
        .await
        .unwrap();
    assert_eq!(
        w.calls("com.atproto.space.deleteSpace").await,
        1,
        "our copy is removed"
    );
    assert_eq!(
        store::get(&w.state, &id).await.unwrap().unwrap().state,
        store::FAILED
    );
    assert_eq!(w.hosting().await, Hosting::Hosted);
}

/// An admin finishes a held move: the PDS's repo is taken as it is, and
/// what the creator held here is kept, stranded, for recovery.
#[tokio::test]
async fn an_admin_finishes_a_held_move_keeping_the_records_stranded() {
    let w = world(Pds {
        stray_repo: true,
        ..Default::default()
    })
    .await;
    let id = w.start().await.unwrap();
    run(&w.state, &w.job().await, &id).await;
    let guard = crate::spaces::handoff::control::lock(&w.space.id).await;
    finish_held(&w.state, "did:plc:admin", &w.space, guard)
        .await
        .unwrap();
    assert_eq!(w.hosting().await, Hosting::Delegated);
    assert_eq!(
        store::get(&w.state, &id).await.unwrap().unwrap().state,
        store::COMPLETED
    );
    let (stranded,): (i64,) = crate::db::query_as(
        "SELECT COUNT(*) FROM happyview_space_stranded_records WHERE handoff_id = ?",
    )
    .bind(&id)
    .fetch_one(&w.state.db)
    .await
    .unwrap();
    assert_eq!(stranded, 1);
    let mut conn = w.state.db.acquire().await.unwrap();
    let row =
        crate::spaces::db::read_repo_state(&mut conn, w.state.db_backend, &w.space.id, CREATOR)
            .await
            .unwrap()
            .unwrap();
    assert_eq!(row.host_mode.as_str(), "native");
    assert_eq!(row.rev.as_deref(), Some("3zzz"), "the PDS's repo, as it is");
    // The first sync rebuilds the creator's index from the PDS's repo.
    assert_eq!(row.sync_cursor, None);
    assert_eq!(
        row.lthash_state,
        crate::spaces::lthash::LtHashState::new()
            .as_bytes()
            .to_vec()
    );
    drop(conn);
    let left = crate::spaces::db::list_all_space_records(
        &w.state.db,
        w.state.db_backend,
        &w.space.id,
        CREATOR,
    )
    .await
    .unwrap();
    assert!(left.is_empty(), "kept only as stranded records");
}

/// Neither admin action applies to a move that isn't held.
#[tokio::test]
async fn only_a_held_move_can_be_finished_or_abandoned() {
    let w = world(Pds::default()).await;
    w.start().await.unwrap();
    assert!(check_held(&w.state, &w.space).await.is_err());
}

/// Must-fix 4: while a space on its creator's DID moves, every write waits,
/// including a DPoP write the table would forward to the caller's PDS.
#[test]
fn every_write_waits_while_a_creators_space_moves() {
    use crate::spaces::forward::{Decision, MethodClass, decide_for};
    let mut space = Space {
        id: "s".into(),
        did: CREATOR.into(),
        authority_did: CREATOR.into(),
        creator_did: CREATOR.into(),
        type_nsid: "com.example.forum".into(),
        skey: "k".into(),
        display_name: None,
        description: None,
        read_policy: Policy::MemberList,
        write_policy: Policy::MemberList,
        app_access: AppAccess::Open,
        config: Default::default(),
        revision: None,
        created_at: String::new(),
        updated_at: String::new(),
    };
    assert_eq!(
        decide_for(&space, MethodClass::Write, Hosting::HandingOff),
        Decision::TryLater
    );
    // A space on a DID of its own still forwards a member's DPoP write.
    space.did = "did:plc:spacedid".into();
    space.authority_did = space.did.clone();
    assert_eq!(
        decide_for(&space, MethodClass::Write, Hosting::HandingOff),
        Decision::ForwardOrRefuse
    );
}

/// Must-fix 6: the destination is the PDS the creator's DID names now, and
/// the session must be with it.
#[tokio::test]
async fn the_destination_is_the_pds_the_did_names() {
    let w = world(Pds::default()).await;
    FAKE_SESSIONS.insert(
        (w.client(), KEY.into()),
        (
            CREATOR.into(),
            "http://127.0.0.1:9".into(),
            FULL_GRANT.into(),
        ),
    );
    let e = w.start().await.unwrap_err();
    assert!(e.to_string().contains("names"), "{e}");
}

#[tokio::test]
async fn a_move_needs_the_creator_the_setting_and_the_scopes() {
    let w = world(Pds::default()).await;
    assert!(
        check(&w.state, &w.space, "did:plc:someoneelse", &w.client(), KEY)
            .await
            .is_err()
    );
    FAKE_SESSIONS.insert(
        (w.client(), KEY.into()),
        (CREATOR.into(), w.pds.uri(), "atproto".into()),
    );
    assert!(w.start().await.is_err(), "no space scopes");
    FAKE_SESSIONS.insert(
        (w.client(), KEY.into()),
        (CREATOR.into(), w.pds.uri(), FULL_GRANT.into()),
    );
    crate::admin::settings::put_setting(&w.state.db, SETTING, "off", w.state.db_backend)
        .await
        .unwrap();
    assert!(w.start().await.is_err(), "off");
    crate::admin::settings::put_setting(&w.state.db, SETTING, "on", w.state.db_backend)
        .await
        .unwrap();
    // A member repo still hosted here.
    {
        let mut conn = w.state.db.acquire().await.unwrap();
        crate::spaces::db::get_or_create_repo_state(
            &mut conn,
            w.state.db_backend,
            &w.space.id,
            "did:plc:member",
        )
        .await
        .unwrap();
    }
    assert!(w.start().await.is_err(), "a member repo hosted here");
}

/// H1: a copy is recognised as ours by what it names and holds, not by an
/// exact match of a policy the PDS may normalise.
#[tokio::test]
async fn a_normalised_policy_is_still_our_copy() {
    let w = world(Pds::default()).await;
    let id = w.start().await.unwrap();
    store::mark_import(&w.state, &id, false).await.unwrap();
    let app = crate::spaces::managing_app::managing_app(&w.state)
        .await
        .unwrap();
    // The PDS drops the default publishPolicy and adds a field of its own.
    on(
        &w.pds,
        "GET",
        "com.atproto.space.getSpace",
        ok(serde_json::json!({ "policy": { "managingApp": app, "$type": "com.atproto.managedspace.policy", "extra": 1 } })),
        1,
    )
    .await;
    let outcome = run(&w.state, &w.job().await, &id).await;
    assert!(
        matches!(outcome, NativeOutcome::Completed(_)),
        "{outcome:?}"
    );
    assert_eq!(w.calls("com.atproto.space.importSpaceMeta").await, 0);
    assert_eq!(w.hosting().await, Hosting::Delegated);
}

/// H1/M4: a copy whose writers aren't the ones sent isn't shown to be ours:
/// it is never deleted, and the move is held, frozen.
#[tokio::test]
async fn a_copy_with_other_writers_is_held_not_deleted() {
    let w = world(Pds {
        stray_repo: true,
        extra_writer: true,
        ..Default::default()
    })
    .await;
    let id = w.start().await.unwrap();
    run(&w.state, &w.job().await, &id).await;
    let guard = crate::spaces::handoff::control::lock(&w.space.id).await;
    let e = abandon_held(&w.state, "did:plc:admin", &w.space, guard)
        .await
        .unwrap_err();
    assert!(is_held(&e), "{e:?}");
    assert_eq!(w.calls("com.atproto.space.deleteSpace").await, 0);
    assert_eq!(w.hosting().await, Hosting::HandingOff);
    assert_eq!(
        store::get(&w.state, &id).await.unwrap().unwrap().state,
        store::ACTIVE
    );
}

/// H1: a copy that can't be deleted (the creator's session is gone) keeps
/// the space frozen, held for an admin.
#[tokio::test]
async fn a_copy_that_cant_be_deleted_keeps_the_space_frozen() {
    let w = world(Pds {
        stray_repo: true,
        ..Default::default()
    })
    .await;
    let id = w.start().await.unwrap();
    run(&w.state, &w.job().await, &id).await;
    FAKE_SESSIONS.remove(&(w.client(), KEY.to_string()));
    let guard = crate::spaces::handoff::control::lock(&w.space.id).await;
    assert!(
        abandon_held(&w.state, "did:plc:admin", &w.space, guard)
            .await
            .is_err()
    );
    assert_eq!(w.hosting().await, Hosting::HandingOff);
    assert!(
        store::user_move(&w.state, &id)
            .await
            .unwrap()
            .held_at
            .is_some()
    );
}

/// H2: an import the PDS refuses outright ends the move, hosted here again.
#[tokio::test]
async fn an_import_the_pds_refuses_ends_the_move() {
    let w = world(Pds::default()).await;
    on(
        &w.pds,
        "POST",
        "com.atproto.space.importSpaceMeta",
        refused("InvalidRequest"),
        1,
    )
    .await;
    let id = w.start().await.unwrap();
    // Nothing there after the refusal.
    on(
        &w.pds,
        "GET",
        "com.atproto.space.getSpace",
        refused("SpaceNotFound"),
        1,
    )
    .await;
    let outcome = run(&w.state, &w.job().await, &id).await;
    assert!(matches!(outcome, NativeOutcome::Failed(_)), "{outcome:?}");
    assert_eq!(w.hosting().await, Hosting::Hosted);
    assert_eq!(
        store::get(&w.state, &id).await.unwrap().unwrap().state,
        store::FAILED
    );
}

/// H2: the freeze limit applies after the import too: a move stuck past it
/// gives up, deleting the copy it shows to be its own.
#[tokio::test]
async fn a_move_frozen_too_long_after_its_import_gives_up() {
    let w = world(Pds::default()).await;
    // The repo import keeps failing in a way worth retrying, so no repo
    // ever lands there.
    on(
        &w.pds,
        "GET",
        "com.atproto.space.getLatestCommit",
        refused("RepoNotFound"),
        1,
    )
    .await;
    on(
        &w.pds,
        "POST",
        "com.atproto.space.importRepo",
        ResponseTemplate::new(502).set_body_json(serde_json::json!({ "error": "Upstream" })),
        1,
    )
    .await;
    let id = w.start().await.unwrap();
    assert!(matches!(
        run(&w.state, &w.job().await, &id).await,
        NativeOutcome::RetryAt { .. }
    ));
    assert_eq!(w.hosting().await, Hosting::HandingOff);
    let long_ago = (chrono::Utc::now() - chrono::Duration::hours(2)).to_rfc3339();
    crate::db::query("UPDATE happyview_space_handoffs SET created_at = ? WHERE id = ?")
        .bind(&long_ago)
        .bind(&id)
        .execute(&w.state.db)
        .await
        .unwrap();
    let outcome = run(&w.state, &w.job().await, &id).await;
    assert!(matches!(outcome, NativeOutcome::Failed(_)), "{outcome:?}");
    assert_eq!(w.calls("com.atproto.space.deleteSpace").await, 1);
    assert_eq!(w.hosting().await, Hosting::Hosted);
}

/// H3: before its import a move can be cancelled; after, it can't.
#[tokio::test]
async fn a_move_is_cancelled_only_before_its_import() {
    let w = world(Pds::default()).await;
    let id = w.start().await.unwrap();
    // Frozen, as the job's first step leaves it.
    crate::spaces::publish::withdraw_and_freeze(&w.state, &w.space.id)
        .await
        .unwrap();
    let guard = crate::spaces::handoff::control::lock(&w.space.id).await;
    cancel(&w.state, CREATOR, &w.space, guard).await.unwrap();
    assert_eq!(w.hosting().await, Hosting::Hosted);
    assert_eq!(
        store::get(&w.state, &id).await.unwrap().unwrap().state,
        store::CANCELLED
    );

    let w = world(Pds::default()).await;
    let id = w.start().await.unwrap();
    store::mark_import(&w.state, &id, false).await.unwrap();
    assert!(check_cancel(&w.state, &w.space).await.is_err());
    // An admin can abandon it instead.
    check_abandon(&w.state, &w.space).await.unwrap();
}

/// M1: a session that can't be checked right now is tried again, not given
/// up on.
#[tokio::test]
async fn a_session_that_cant_be_checked_now_is_retried() {
    let w = world(Pds::default()).await;
    let id = w.start().await.unwrap();
    FAKE_SESSIONS.insert(
        (w.client(), KEY.into()),
        (CREATOR.into(), w.pds.uri(), "!unreachable".into()),
    );
    let outcome = run(&w.state, &w.job().await, &id).await;
    assert!(
        matches!(outcome, NativeOutcome::RetryAt { .. }),
        "{outcome:?}"
    );
    assert_eq!(
        store::get(&w.state, &id).await.unwrap().unwrap().state,
        store::ACTIVE
    );
}

/// M2: no step past the freeze runs on a space that isn't frozen, and the
/// switch rolls back unless it is.
#[tokio::test]
async fn steps_run_only_on_a_frozen_space() {
    let w = world(Pds::default()).await;
    let id = w.start().await.unwrap();
    store::set_step(&w.state, &id, Step::Meta).await.unwrap();
    // Hosted, not frozen.
    let _ = run(&w.state, &w.job().await, &id).await;
    assert_ne!(w.hosting().await, Hosting::Delegated);
    assert!(
        crate::spaces::managing_app::delegation(&w.state.db, w.state.db_backend, &w.space.id)
            .await
            .unwrap()
            .is_none()
    );
}

/// M3: only an `rpc:` scope naming the method counts as consent.
#[test]
fn a_blanket_grant_isnt_consent_to_move() {
    let aud = "did:web:hv.example#happyview_spaces";
    assert!(!consents_by_name("atproto transition:generic", METHOD, aud));
    assert!(consents_by_name(
        &format!("atproto rpc:{METHOD}?aud={}", aud.replace('#', "%23")),
        METHOD,
        aud
    ));
}

/// L1: with nothing of the creator's to send, a repo of theirs already there
/// still holds the move.
#[tokio::test]
async fn a_stray_repo_holds_the_move_even_with_nothing_to_send() {
    let w = world(Pds {
        stray_repo: true,
        no_records: true,
        ..Default::default()
    })
    .await;
    let id = w.start().await.unwrap();
    run(&w.state, &w.job().await, &id).await;
    assert!(
        store::user_move(&w.state, &id)
            .await
            .unwrap()
            .held_at
            .is_some()
    );
    assert_eq!(w.hosting().await, Hosting::HandingOff);
}

/// Through the router: a write to a creator's space that is moving waits.
#[tokio::test]
async fn a_write_through_the_router_waits_while_the_space_moves() {
    use axum::body::Body;
    use axum::http::{Request, StatusCode};
    use tower::ServiceExt;
    let w = world(Pds::default()).await;
    crate::admin::settings::put_setting(
        &w.state.db,
        "feature.spaces_enabled",
        "true",
        w.state.db_backend,
    )
    .await
    .unwrap();
    w.state
        .domain_cache
        .insert(crate::domain::Domain {
            id: "primary".into(),
            url: "http://127.0.0.1".into(),
            is_primary: true,
            created_at: crate::db::now_rfc3339(),
            updated_at: crate::db::now_rfc3339(),
        })
        .await;
    crate::spaces::hosting::set_all(&w.state.db, w.state.db_backend, Hosting::HandingOff).await;
    let req = Request::builder()
        .method("POST")
        .uri("/xrpc/com.atproto.space.createRecord")
        .header("host", "127.0.0.1")
        .header("content-type", "application/json")
        .body(Body::from(
            serde_json::json!({
                "space": space_ref(&w.space),
                "collection": "com.example.note",
                "record": {},
            })
            .to_string(),
        ))
        .unwrap();
    let resp = crate::testkit::app::router(&w.state)
        .oneshot(req)
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::SERVICE_UNAVAILABLE);
}

/// N1: an admin finishes only a move whose import landed. One held before
/// it can only be abandoned.
#[tokio::test]
async fn a_move_held_before_its_import_landed_cant_be_finished() {
    let w = world(Pds::default()).await;
    let id = w.start().await.unwrap();
    store::set_held(&w.state, &id, true, Some("held"))
        .await
        .unwrap();
    let guard = crate::spaces::handoff::control::lock(&w.space.id).await;
    let e = finish_held(&w.state, "did:plc:admin", &w.space, guard)
        .await
        .unwrap_err();
    assert!(matches!(e, AppError::Conflict(_)), "{e:?}");
    assert_ne!(w.hosting().await, Hosting::Delegated);
}

/// N1: nor one whose space there can't be shown to be the copy it made.
#[tokio::test]
async fn a_held_move_whose_copy_isnt_ours_cant_be_finished() {
    let w = world(Pds {
        stray_repo: true,
        extra_writer: true,
        ..Default::default()
    })
    .await;
    let id = w.start().await.unwrap();
    run(&w.state, &w.job().await, &id).await;
    assert!(
        store::user_move(&w.state, &id)
            .await
            .unwrap()
            .held_at
            .is_some()
    );
    let guard = crate::spaces::handoff::control::lock(&w.space.id).await;
    let e = finish_held(&w.state, "did:plc:admin", &w.space, guard)
        .await
        .unwrap_err();
    assert!(matches!(e, AppError::Conflict(_)), "{e:?}");
    assert_eq!(w.hosting().await, Hosting::HandingOff);
    let (stranded,): (i64,) = crate::db::query_as(
        "SELECT COUNT(*) FROM happyview_space_stranded_records WHERE handoff_id = ?",
    )
    .bind(&id)
    .fetch_one(&w.state.db)
    .await
    .unwrap();
    assert_eq!(stranded, 0);
}

/// N4: a finished move whose sync fails at once is left to its job.
#[tokio::test]
async fn a_finished_move_that_cant_sync_yet_is_left_to_its_job() {
    let w = world(Pds {
        stray_repo: true,
        ..Default::default()
    })
    .await;
    let id = w.start().await.unwrap();
    run(&w.state, &w.job().await, &id).await;
    // The finish's own check gets its credential; the sync after it doesn't.
    Mock::given(method("POST"))
        .and(path("/xrpc/com.atproto.space.authorizeSpaceSync"))
        .respond_with(ok(serde_json::json!({
            "credential": "c",
            "expiresAt": (chrono::Utc::now() + chrono::Duration::hours(1)).to_rfc3339(),
        })))
        .with_priority(1)
        .up_to_n_times(1)
        .mount(&w.pds)
        .await;
    on(
        &w.pds,
        "POST",
        "com.atproto.space.authorizeSpaceSync",
        ResponseTemplate::new(502).set_body_json(serde_json::json!({ "error": "Upstream" })),
        2,
    )
    .await;
    let guard = crate::spaces::handoff::control::lock(&w.space.id).await;
    finish_held(&w.state, "did:plc:admin", &w.space, guard)
        .await
        .unwrap();
    assert_eq!(w.hosting().await, Hosting::Delegated);
    let handoff = store::get(&w.state, &id).await.unwrap().unwrap();
    assert_eq!(handoff.state, store::ACTIVE);
    assert_eq!(Step::parse(&handoff.step), Step::Switched);
    let (jobs,): (i64,) = crate::db::query_as("SELECT COUNT(*) FROM happyview_jobs")
        .fetch_one(&w.state.db)
        .await
        .unwrap();
    assert_eq!(jobs, 2, "a job is queued to sync it");
}

/// N5: a writer added here after the import doesn't make the move's own
/// copy look like someone else's.
#[tokio::test]
async fn a_writer_added_after_the_import_still_finds_our_copy() {
    let w = world(Pds {
        stray_repo: true,
        ..Default::default()
    })
    .await;
    let id = w.start().await.unwrap();
    run(&w.state, &w.job().await, &id).await;
    {
        let mut conn = w.state.db.acquire().await.unwrap();
        crate::spaces::writers::record(
            &mut conn,
            w.state.db_backend,
            &w.space.id,
            "did:plc:newmemberaaaaaaaaaaaaa",
            &crate::tid::generate_tid(),
            &[1u8; 32],
        )
        .await
        .unwrap();
    }
    let guard = crate::spaces::handoff::control::lock(&w.space.id).await;
    finish_held(&w.state, "did:plc:admin", &w.space, guard)
        .await
        .unwrap();
    assert_eq!(w.hosting().await, Hosting::Delegated);
}

/// N3: a move that can't check its copy is retried for a while, then held
/// for an admin, never retried forever.
#[tokio::test]
async fn a_copy_that_cant_be_checked_is_held_in_the_end() {
    let w = world(Pds::default()).await;
    on(
        &w.pds,
        "GET",
        "com.atproto.space.getLatestCommit",
        refused("RepoNotFound"),
        1,
    )
    .await;
    on(
        &w.pds,
        "POST",
        "com.atproto.space.importRepo",
        ResponseTemplate::new(502).set_body_json(serde_json::json!({ "error": "Upstream" })),
        1,
    )
    .await;
    on(
        &w.pds,
        "GET",
        "com.atproto.space.listWriters",
        ResponseTemplate::new(502).set_body_json(serde_json::json!({ "error": "Upstream" })),
        1,
    )
    .await;
    let id = w.start().await.unwrap();
    run(&w.state, &w.job().await, &id).await;
    let frozen_since = |minutes: i64| {
        let state = w.state.clone();
        let id = id.clone();
        async move {
            let at = (chrono::Utc::now() - chrono::Duration::minutes(minutes)).to_rfc3339();
            crate::db::query("UPDATE happyview_space_handoffs SET created_at = ? WHERE id = ?")
                .bind(&at)
                .bind(&id)
                .execute(&state.db)
                .await
                .unwrap();
        }
    };
    // Past the freeze limit, it gives up, but can't check its copy yet.
    frozen_since(FREEZE_LIMIT_MINUTES + 10).await;
    let outcome = run(&w.state, &w.job().await, &id).await;
    assert!(
        matches!(outcome, NativeOutcome::RetryAt { .. }),
        "{outcome:?}"
    );
    assert!(
        store::user_move(&w.state, &id)
            .await
            .unwrap()
            .held_at
            .is_none()
    );
    // Long past it, it is held.
    frozen_since(2 * FREEZE_LIMIT_MINUTES + 10).await;
    let outcome = run(&w.state, &w.job().await, &id).await;
    assert!(
        matches!(outcome, NativeOutcome::Completed(_)),
        "{outcome:?}"
    );
    assert!(
        store::user_move(&w.state, &id)
            .await
            .unwrap()
            .held_at
            .is_some()
    );
    assert_eq!(w.calls("com.atproto.space.deleteSpace").await, 0);
    assert_eq!(w.hosting().await, Hosting::HandingOff);
}

/// Release a held move as the admin route does: checked, then released,
/// under one hold of the lock.
async fn release(w: &World, checked_by_admin: Option<&str>) -> Release {
    let guard = crate::spaces::handoff::control::lock(&w.space.id).await;
    let found = what_remains(&w.state, &w.space, checked_by_admin)
        .await
        .unwrap();
    if matches!(found, Release::Gone { .. }) {
        release_now(&w.state, "did:plc:admin", &w.space, &found, &guard)
            .await
            .unwrap();
    }
    found
}

/// N2: a held move whose copy isn't ours is released only once the space is
/// gone from the creator's PDS; until then nothing changes and what's there
/// comes back.
#[tokio::test]
async fn a_move_is_released_only_once_its_copy_is_gone() {
    let w = world(Pds {
        stray_repo: true,
        extra_writer: true,
        ..Default::default()
    })
    .await;
    let id = w.start().await.unwrap();
    run(&w.state, &w.job().await, &id).await;
    // Abandon can't delete a copy that isn't shown to be ours.
    let guard = crate::spaces::handoff::control::lock(&w.space.id).await;
    assert!(is_held(
        &abandon_held(&w.state, "did:plc:admin", &w.space, guard)
            .await
            .unwrap_err()
    ));
    match release(&w, None).await {
        Release::CopyRemains(found) => {
            assert!(found["found"]["policy"].is_object(), "{found}");
            assert!(found["remove"].as_str().unwrap().contains("deleteSpace"));
        }
        other => panic!("released while a copy is there: {other:?}"),
    }
    assert_eq!(w.hosting().await, Hosting::HandingOff);

    // The creator deletes it at their PDS.
    on(
        &w.pds,
        "GET",
        "com.atproto.space.getSpace",
        refused("SpaceDeleted"),
        1,
    )
    .await;
    assert!(matches!(release(&w, None).await, Release::Gone { .. }));
    assert_eq!(w.hosting().await, Hosting::Hosted);
    assert_eq!(
        store::get(&w.state, &id).await.unwrap().unwrap().state,
        store::FAILED
    );
    assert_eq!(w.calls("com.atproto.space.deleteSpace").await, 0);
}

/// N2: without the creator's session, a PDS's anonymous "no such space" is
/// taken only with the admin's confirmation, and any other answer is a copy
/// that may be there.
#[tokio::test]
async fn a_release_without_a_session_needs_the_admins_word() {
    let w = world(Pds {
        stray_repo: true,
        ..Default::default()
    })
    .await;
    let id = w.start().await.unwrap();
    run(&w.state, &w.job().await, &id).await;
    FAKE_SESSIONS.remove(&(w.client(), KEY.to_string()));
    on(
        &w.pds,
        "GET",
        "com.atproto.space.getSpace",
        ResponseTemplate::new(401).set_body_json(serde_json::json!({ "error": "AuthRequired" })),
        1,
    )
    .await;
    assert!(matches!(
        release(
            &w,
            Some("getSpace as the creator in the PDS admin UI: none")
        )
        .await,
        Release::CopyRemains(_)
    ));
    assert_eq!(w.hosting().await, Hosting::HandingOff);
    w.pds.reset().await;
    on(
        &w.pds,
        "GET",
        "com.atproto.space.getSpace",
        refused("SpaceNotFound"),
        1,
    )
    .await;
    assert!(matches!(release(&w, None).await, Release::CopyRemains(_)));
    assert_eq!(w.hosting().await, Hosting::HandingOff);
    assert!(matches!(
        release(
            &w,
            Some("getSpace as the creator in the PDS admin UI: none")
        )
        .await,
        Release::Gone { .. }
    ));
    assert_eq!(w.hosting().await, Hosting::Hosted);
    assert_eq!(
        store::get(&w.state, &id).await.unwrap().unwrap().state,
        store::FAILED
    );
}

/// N2: an import sent and never answered may still land, so a release
/// waits it out.
#[tokio::test]
async fn a_release_waits_out_an_unanswered_import() {
    let w = world(Pds::default()).await;
    let id = w.start().await.unwrap();
    store::mark_import(&w.state, &id, false).await.unwrap();
    store::set_held(&w.state, &id, true, Some("held"))
        .await
        .unwrap();
    on(
        &w.pds,
        "GET",
        "com.atproto.space.getSpace",
        refused("SpaceNotFound"),
        1,
    )
    .await;
    let e = what_remains(&w.state, &w.space, None).await.unwrap_err();
    assert!(matches!(e, AppError::Conflict(_)), "{e:?}");
    let long_ago =
        (chrono::Utc::now() - chrono::Duration::minutes(IMPORT_IN_FLIGHT_MINUTES + 1)).to_rfc3339();
    crate::db::query("UPDATE happyview_space_handoffs SET import_started_at = ? WHERE id = ?")
        .bind(&long_ago)
        .bind(&id)
        .execute(&w.state.db)
        .await
        .unwrap();
    assert!(matches!(release(&w, None).await, Release::Gone { .. }));
}

/// N2: only a held move can be released.
#[tokio::test]
async fn only_a_held_move_can_be_released() {
    let w = world(Pds::default()).await;
    w.start().await.unwrap();
    assert!(check_release(&w.state, &w.space).await.is_err());
}

/// N3: a copy that can't be deleted is held in the end too, not retried
/// forever.
#[tokio::test]
async fn a_copy_that_keeps_refusing_deletion_is_held_in_the_end() {
    let w = world(Pds::default()).await;
    on(
        &w.pds,
        "GET",
        "com.atproto.space.getLatestCommit",
        refused("RepoNotFound"),
        1,
    )
    .await;
    on(
        &w.pds,
        "POST",
        "com.atproto.space.importRepo",
        ResponseTemplate::new(502).set_body_json(serde_json::json!({ "error": "Upstream" })),
        1,
    )
    .await;
    on(
        &w.pds,
        "POST",
        "com.atproto.space.deleteSpace",
        ResponseTemplate::new(502).set_body_json(serde_json::json!({ "error": "Upstream" })),
        1,
    )
    .await;
    let id = w.start().await.unwrap();
    run(&w.state, &w.job().await, &id).await;
    let at = (chrono::Utc::now() - chrono::Duration::minutes(2 * FREEZE_LIMIT_MINUTES + 10))
        .to_rfc3339();
    crate::db::query("UPDATE happyview_space_handoffs SET created_at = ? WHERE id = ?")
        .bind(&at)
        .bind(&id)
        .execute(&w.state.db)
        .await
        .unwrap();
    let outcome = run(&w.state, &w.job().await, &id).await;
    assert!(
        matches!(outcome, NativeOutcome::Completed(_)),
        "{outcome:?}"
    );
    assert!(
        store::user_move(&w.state, &id)
            .await
            .unwrap()
            .held_at
            .is_some()
    );
    assert_eq!(w.hosting().await, Hosting::HandingOff);
}

/// N3: a writer is removed from the list only by a typed removal, or, with
/// no type, by a missing rev.
#[tokio::test]
async fn only_a_removal_drops_a_writer_from_the_list() {
    let w = world(Pds::default()).await;
    on(
        &w.pds,
        "GET",
        "com.atproto.space.listWriters",
        ok(serde_json::json!({ "repos": [
            { "$type": "com.atproto.space.defs#repoWrite", "repo": "did:plc:typedlive" },
            { "$type": "com.atproto.space.defs#repoRemoved", "repo": "did:plc:typedgone", "repoRev": "3a" },
            { "repo": "did:plc:untypedlive", "repoRev": "3a" },
            { "repo": "did:plc:untypedgone" },
        ] })),
        1,
    )
    .await;
    let (session, _) = AppSession::load(&w.state, &w.client(), KEY, CREATOR)
        .await
        .unwrap()
        .unwrap();
    let listed = writers_there(&w.state, &session, &w.space).await.unwrap();
    assert_eq!(
        listed,
        ["did:plc:typedlive", "did:plc:untypedlive"]
            .into_iter()
            .map(String::from)
            .collect()
    );
}

/// Recorded writers that can't be read show no copy to be ours.
#[tokio::test]
async fn unreadable_recorded_writers_show_no_copy_ours() {
    let w = world(Pds::default()).await;
    let id = w.start().await.unwrap();
    store::mark_import(&w.state, &id, false).await.unwrap();
    crate::db::query("UPDATE happyview_space_handoffs SET writers_sent = 'not json' WHERE id = ?")
        .bind(&id)
        .execute(&w.state.db)
        .await
        .unwrap();
    let moved = store::user_move(&w.state, &id).await.unwrap();
    assert!(moved.writers_sent_unreadable);
    on(
        &w.pds,
        "GET",
        "com.atproto.space.getSpace",
        ok(serde_json::json!({ "policy": crate::spaces::handoff::job::target_policy(&w.state, &w.space).await.unwrap() })),
        1,
    )
    .await;
    let (session, _) = AppSession::load(&w.state, &w.client(), KEY, CREATOR)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        copy_is_ours(&w.state, &session, &w.space, &moved)
            .await
            .unwrap(),
        Some(false)
    );
}

/// A hand-off whose kind can't be read is retried, never run as another
/// kind; one that is gone fails.
#[tokio::test]
async fn a_handoff_whose_kind_cant_be_read_is_retried() {
    let w = world(Pds::default()).await;
    w.start().await.unwrap();
    let job = w.job().await;

    let mut gone = job.clone();
    gone.input = serde_json::json!({ "handoff_id": "no-such-handoff" });
    let outcome = crate::spaces::handoff::job::run(&w.state, &gone).await;
    assert!(matches!(outcome, NativeOutcome::Failed(_)), "{outcome:?}");

    crate::db::query(
        "ALTER TABLE happyview_space_handoffs RENAME TO happyview_space_handoffs_away",
    )
    .execute(&w.state.db)
    .await
    .unwrap();
    let outcome = crate::spaces::handoff::job::run(&w.state, &job).await;
    assert!(
        matches!(outcome, NativeOutcome::RetryAt { .. }),
        "{outcome:?}"
    );
}

/// A move already ended leaves its space as it is: a stale give-up can't
/// unfreeze a space a newer move has frozen.
#[tokio::test]
async fn ending_a_move_no_longer_under_way_changes_nothing() {
    let w = world(Pds::default()).await;
    let id = w.start().await.unwrap();
    crate::spaces::publish::withdraw_and_freeze(&w.state, &w.space.id)
        .await
        .unwrap();
    let stale = store::get(&w.state, &id).await.unwrap().unwrap();
    let guard = crate::spaces::handoff::control::lock(&w.space.id).await;
    cancel(&w.state, CREATOR, &w.space, guard).await.unwrap();
    crate::spaces::publish::withdraw_and_freeze(&w.state, &w.space.id)
        .await
        .unwrap();
    assert!(!unfreeze_failed(&w.state, &stale, "stale").await.unwrap());
    assert_eq!(w.hosting().await, Hosting::HandingOff);
    let ended = store::get(&w.state, &id).await.unwrap().unwrap();
    assert_eq!(ended.state, store::CANCELLED);
    assert_eq!(ended.error.as_deref(), Some("cancelled"));
}

async fn queue_removal(w: &World, did: &str) {
    crate::db::query(
        "INSERT INTO happyview_space_writer_revocations (space_id, did, created_at) VALUES (?, ?, ?)",
    )
    .bind(&w.space.id)
    .bind(did)
    .bind(crate::db::now_rfc3339())
    .execute(&w.state.db)
    .await
    .unwrap();
}

async fn queued_removals(w: &World) -> i64 {
    let (n,): (i64,) = crate::db::query_as(
        "SELECT COUNT(*) FROM happyview_space_writer_revocations WHERE space_id = ?",
    )
    .bind(&w.space.id)
    .fetch_one(&w.state.db)
    .await
    .unwrap();
    n
}

/// After the move, a writer who loses access here is removed on the
/// creator's PDS with the creator's app session; once that session lapses,
/// the removal waits in the queue.
#[tokio::test]
async fn a_moved_spaces_writers_are_removed_with_the_creators_session() {
    let w = world(Pds::default()).await;
    let id = w.start().await.unwrap();
    run(&w.state, &w.job().await, &id).await;
    assert_eq!(w.hosting().await, Hosting::Delegated);

    queue_removal(&w, "did:plc:leaver").await;
    crate::spaces::handoff::writers::drain(&w.state).await;
    assert_eq!(w.calls("com.atproto.space.removeWriter").await, 1);
    assert_eq!(queued_removals(&w).await, 0);

    FAKE_SESSIONS.remove(&(w.client(), KEY.to_string()));
    queue_removal(&w, "did:plc:leaver2").await;
    crate::spaces::handoff::writers::drain(&w.state).await;
    assert_eq!(w.calls("com.atproto.space.removeWriter").await, 1);
    assert_eq!(
        queued_removals(&w).await,
        1,
        "kept for when the creator signs in again"
    );
}

/// A moved space follows its creator: once their DID names another PDS,
/// the background pass syncs from there.
#[tokio::test]
async fn a_moved_space_is_synced_from_where_the_creators_did_points_now() {
    let w = world(Pds::default()).await;
    let id = w.start().await.unwrap();
    run(&w.state, &w.job().await, &id).await;
    let handoff = store::get(&w.state, &id).await.unwrap().unwrap();

    let elsewhere = MockServer::start().await;
    Mock::given(wiremock::matchers::any())
        .respond_with(ResponseTemplate::new(503))
        .mount(&elsewhere)
        .await;
    Mock::given(method("GET"))
        .and(path(format!("/{CREATOR}")))
        .respond_with(ok(serde_json::json!({
            "id": CREATOR,
            "service": [{ "id": "#atproto_pds", "type": "AtprotoPersonalDataServer", "serviceEndpoint": elsewhere.uri() }],
        })))
        .with_priority(1)
        .mount(&w._plc)
        .await;

    let _ = crate::spaces::handoff::syncer::poll(&w.state, &handoff, &w.space).await;
    assert!(
        !elsewhere.received_requests().await.unwrap().is_empty(),
        "the creator's new PDS is asked"
    );
}
