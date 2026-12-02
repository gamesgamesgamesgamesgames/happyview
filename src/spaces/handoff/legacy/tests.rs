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
        ok(serde_json::json!({ "repos": [] })),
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
