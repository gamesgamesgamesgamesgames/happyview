mod common;

use happyview::db::now_rfc3339;
use happyview::spaces::db as spaces_db;
use happyview::spaces::notifications;
use happyview::spaces::oplog;
use happyview::spaces::types::*;
use serial_test::serial;
use uuid::Uuid;

use common::db as test_db;

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

fn new_id() -> String {
    Uuid::new_v4().to_string()
}

fn make_space(id: &str, did: &str, type_nsid: &str, skey: &str) -> Space {
    let now = now_rfc3339();
    Space {
        id: id.to_string(),
        did: did.to_string(),
        authority_did: did.to_string(),
        creator_did: did.to_string(),
        type_nsid: type_nsid.to_string(),
        skey: skey.to_string(),
        display_name: Some("Test Space".to_string()),
        description: None,
        read_policy: Policy::MemberList,
        write_policy: Policy::MemberList,
        app_access: AppAccess::Open,
        config: SpaceConfig::default(),
        revision: None,
        created_at: now.clone(),
        updated_at: now,
    }
}

// ---------------------------------------------------------------------------
// Space CRUD
// ---------------------------------------------------------------------------

#[tokio::test]
#[serial]
async fn create_and_get_space_roundtrip() {
    common::require_db!();
    let pool = test_db::test_pool().await;
    let backend = test_db::test_backend();
    test_db::truncate_all(&pool).await;

    let id = new_id();
    let did = "did:plc:spaces-test-owner";
    let space = make_space(&id, did, "com.example.test", "myspace");

    spaces_db::create_space(&pool, backend, &space)
        .await
        .expect("create_space failed");

    let fetched = spaces_db::get_space(&pool, backend, &id)
        .await
        .expect("get_space failed")
        .expect("space not found after creation");

    assert_eq!(fetched.id, id);
    assert_eq!(fetched.did, did);
    assert_eq!(fetched.type_nsid, "com.example.test");
    assert_eq!(fetched.skey, "myspace");
    assert_eq!(fetched.display_name, Some("Test Space".to_string()));
    assert_eq!(fetched.read_policy, Policy::MemberList);
    assert_eq!(fetched.write_policy, Policy::MemberList);
    assert!(matches!(fetched.app_access, AppAccess::Open));
}

#[tokio::test]
#[serial]
async fn get_space_by_address_roundtrip() {
    common::require_db!();
    let pool = test_db::test_pool().await;
    let backend = test_db::test_backend();
    test_db::truncate_all(&pool).await;

    let id = new_id();
    let did = "did:plc:addr-test";
    let space = make_space(&id, did, "com.example.addr", "addr-skey");
    spaces_db::create_space(&pool, backend, &space)
        .await
        .expect("create_space failed");

    let fetched =
        spaces_db::get_space_by_address(&pool, backend, did, "com.example.addr", "addr-skey")
            .await
            .expect("get_space_by_address failed")
            .expect("space not found by address");

    assert_eq!(fetched.id, id);
}

#[tokio::test]
#[serial]
async fn list_spaces_by_owner() {
    common::require_db!();
    let pool = test_db::test_pool().await;
    let backend = test_db::test_backend();
    test_db::truncate_all(&pool).await;

    let owner = "did:plc:list-owner";
    let other = "did:plc:other-owner";

    for i in 0..3 {
        let space = make_space(&new_id(), owner, "com.example.list", &format!("space-{i}"));
        spaces_db::create_space(&pool, backend, &space)
            .await
            .expect("create_space failed");
    }
    let space = make_space(&new_id(), other, "com.example.list", "other-space");
    spaces_db::create_space(&pool, backend, &space)
        .await
        .expect("create_space failed");

    let owned = spaces_db::list_spaces_by_owner(&pool, backend, owner)
        .await
        .expect("list_spaces_by_owner failed");
    assert_eq!(owned.len(), 3);

    let other_owned = spaces_db::list_spaces_by_owner(&pool, backend, other)
        .await
        .expect("list_spaces_by_owner failed");
    assert_eq!(other_owned.len(), 1);
}

#[tokio::test]
#[serial]
async fn delete_space_removes_it() {
    common::require_db!();
    let pool = test_db::test_pool().await;
    let backend = test_db::test_backend();
    test_db::truncate_all(&pool).await;

    let id = new_id();
    let space = make_space(&id, "did:plc:del-owner", "com.example.del", "del-skey");
    spaces_db::create_space(&pool, backend, &space)
        .await
        .expect("create_space failed");

    let mut conn = pool.acquire().await.expect("acquire failed");
    let deleted = spaces_db::delete_space(&mut conn, backend, &id)
        .await
        .expect("delete_space failed");
    assert!(deleted);
    drop(conn);

    let after = spaces_db::get_space(&pool, backend, &id)
        .await
        .expect("get_space failed");
    assert!(after.is_none());
}

// ---------------------------------------------------------------------------
// Repo state
// ---------------------------------------------------------------------------

#[tokio::test]
#[serial]
async fn get_or_create_repo_state_creates_default() {
    common::require_db!();
    let pool = test_db::test_pool().await;
    let backend = test_db::test_backend();
    test_db::truncate_all(&pool).await;

    let space_id = new_id();
    let space = make_space(
        &space_id,
        "did:plc:repo-owner",
        "com.example.repo",
        "repo-skey",
    );
    spaces_db::create_space(&pool, backend, &space)
        .await
        .expect("create_space failed");

    let author_did = "did:plc:repo-author";
    let mut conn = pool.acquire().await.expect("acquire failed");
    let state = spaces_db::get_or_create_repo_state(&mut conn, backend, &space_id, author_did)
        .await
        .expect("get_or_create_repo_state failed");

    assert_eq!(state.space_id, space_id);
    assert_eq!(state.author_did, author_did);
    assert_eq!(state.lthash_state, vec![0u8; 2048]);
    assert!(state.rev.is_none());
    assert!(state.hash.is_none());
}

#[tokio::test]
#[serial]
async fn get_or_create_repo_state_is_idempotent() {
    common::require_db!();
    let pool = test_db::test_pool().await;
    let backend = test_db::test_backend();
    test_db::truncate_all(&pool).await;

    let space_id = new_id();
    let space = make_space(
        &space_id,
        "did:plc:idem-owner",
        "com.example.idem",
        "idem-skey",
    );
    spaces_db::create_space(&pool, backend, &space)
        .await
        .expect("create_space failed");

    let author_did = "did:plc:idem-author";
    let mut conn = pool.acquire().await.expect("acquire failed");
    let first = spaces_db::get_or_create_repo_state(&mut conn, backend, &space_id, author_did)
        .await
        .expect("first call failed");
    let second = spaces_db::get_or_create_repo_state(&mut conn, backend, &space_id, author_did)
        .await
        .expect("second call failed");

    assert_eq!(first.id, second.id);
}

// An author's first writes can arrive together, each on its own connection
// and outside any transaction, so every one of them can miss the row and try
// to create it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[serial]
async fn concurrent_first_writes_create_one_repo_state() {
    common::require_db!();
    let pool = test_db::test_pool().await;
    let backend = test_db::test_backend();
    test_db::truncate_all(&pool).await;

    const WRITERS: usize = 6;
    let author_did = "did:plc:race-author";

    for round in 0..10 {
        let space_id = new_id();
        let space = make_space(
            &space_id,
            "did:plc:race-owner",
            "com.example.race",
            &format!("race-skey-{round}"),
        );
        spaces_db::create_space(&pool, backend, &space)
            .await
            .expect("create_space failed");

        let barrier = std::sync::Arc::new(tokio::sync::Barrier::new(WRITERS));
        let writers: Vec<_> = (0..WRITERS)
            .map(|_| {
                let pool = pool.clone();
                let barrier = barrier.clone();
                let space_id = space_id.clone();
                tokio::spawn(async move {
                    let mut conn = pool.acquire().await.expect("acquire failed");
                    barrier.wait().await;
                    spaces_db::get_or_create_repo_state(&mut conn, backend, &space_id, author_did)
                        .await
                })
            })
            .collect();

        let mut ids = Vec::new();
        for writer in writers {
            let state = writer
                .await
                .expect("writer task panicked")
                .unwrap_or_else(|e| panic!("round {round}: a first write failed: {e:?}"));
            ids.push(state.id);
        }
        ids.dedup();
        assert_eq!(
            ids.len(),
            1,
            "round {round}: writers saw different rows: {ids:?}"
        );
    }
}

#[tokio::test]
#[serial]
async fn update_repo_state_persists_fields() {
    common::require_db!();
    let pool = test_db::test_pool().await;
    let backend = test_db::test_backend();
    test_db::truncate_all(&pool).await;

    let space_id = new_id();
    let space = make_space(
        &space_id,
        "did:plc:update-owner",
        "com.example.upd",
        "upd-skey",
    );
    spaces_db::create_space(&pool, backend, &space)
        .await
        .expect("create_space failed");

    let author_did = "did:plc:update-author";
    let mut conn = pool.acquire().await.expect("acquire failed");
    let mut state = spaces_db::get_or_create_repo_state(&mut conn, backend, &space_id, author_did)
        .await
        .expect("get_or_create failed");

    state.rev = Some("rev-001".to_string());
    state.hash = Some(vec![0xde, 0xad, 0xbe, 0xef]);

    spaces_db::update_repo_state(&pool, backend, &state)
        .await
        .expect("update_repo_state failed");

    let reloaded = spaces_db::get_or_create_repo_state(&mut conn, backend, &space_id, author_did)
        .await
        .expect("reload failed");

    assert_eq!(reloaded.rev, Some("rev-001".to_string()));
    assert_eq!(reloaded.hash, Some(vec![0xde, 0xad, 0xbe, 0xef]));
}

// ---------------------------------------------------------------------------
// Oplog
// ---------------------------------------------------------------------------

#[tokio::test]
#[serial]
async fn oplog_append_and_list() {
    common::require_db!();
    let pool = test_db::test_pool().await;
    let backend = test_db::test_backend();
    test_db::truncate_all(&pool).await;

    let space_id = new_id();
    let space = make_space(
        &space_id,
        "did:plc:oplog-owner",
        "com.example.oplog",
        "oplog-skey",
    );
    spaces_db::create_space(&pool, backend, &space)
        .await
        .expect("create_space failed");

    let author_did = "did:plc:oplog-author";

    for (i, action) in [
        OplogAction::Create,
        OplogAction::Update,
        OplogAction::Delete,
    ]
    .iter()
    .enumerate()
    {
        let entry = OplogEntry {
            id: new_id(),
            space_id: space_id.clone(),
            author_did: author_did.to_string(),
            rev: format!("rev-{:04}", i + 1),
            idx: 0,
            action: *action,
            collection: "com.example.item".to_string(),
            rkey: format!("item-{i}"),
            cid: Some(format!("bafy{i}")),
            prev: if i > 0 {
                Some(format!("rev-{:04}", i))
            } else {
                None
            },
            value: None,
            created_at: now_rfc3339(),
        };
        oplog::append_op(&pool, backend, &entry)
            .await
            .expect("append_op failed");
    }

    let (all_ops, cursor) = oplog::list_ops(&pool, backend, &space_id, author_did, None, 10)
        .await
        .expect("list_ops failed");
    assert!(
        cursor.is_none(),
        "page is not full, so there is no next page"
    );
    assert_eq!(all_ops.len(), 3);
    assert!(matches!(all_ops[0].action, OplogAction::Create));
    assert!(matches!(all_ops[1].action, OplogAction::Update));
    assert!(matches!(all_ops[2].action, OplogAction::Delete));
}

#[tokio::test]
#[serial]
async fn oplog_list_with_since_rev_cursor() {
    common::require_db!();
    let pool = test_db::test_pool().await;
    let backend = test_db::test_backend();
    test_db::truncate_all(&pool).await;

    let space_id = new_id();
    let space = make_space(
        &space_id,
        "did:plc:cursor-owner",
        "com.example.cursor",
        "cursor-skey",
    );
    spaces_db::create_space(&pool, backend, &space)
        .await
        .expect("create_space failed");

    let author_did = "did:plc:cursor-author";

    for i in 0..5 {
        let entry = OplogEntry {
            id: new_id(),
            space_id: space_id.clone(),
            author_did: author_did.to_string(),
            rev: format!("rev-{:04}", i + 1),
            idx: 0,
            action: OplogAction::Create,
            collection: "com.example.item".to_string(),
            rkey: format!("item-{i}"),
            cid: Some(format!("bafy{i}")),
            prev: None,
            value: None,
            created_at: now_rfc3339(),
        };
        oplog::append_op(&pool, backend, &entry)
            .await
            .expect("append_op failed");
    }

    let (after_rev2, _) =
        oplog::list_ops(&pool, backend, &space_id, author_did, Some("rev-0002"), 10)
            .await
            .expect("list_ops with cursor failed");

    assert_eq!(after_rev2.len(), 3);
    assert_eq!(after_rev2[0].rev, "rev-0003");

    let (after_rev2_idx, _) = oplog::list_ops(
        &pool,
        backend,
        &space_id,
        author_did,
        Some(&oplog::encode_cursor("rev-0002", -1)),
        10,
    )
    .await
    .expect("list_ops with composite cursor failed");

    assert_eq!(after_rev2_idx.len(), 4);
    assert_eq!(after_rev2_idx[0].rev, "rev-0002");
}

#[tokio::test]
#[serial]
async fn oplog_paginates_within_a_single_rev() {
    common::require_db!();
    let pool = test_db::test_pool().await;
    let backend = test_db::test_backend();
    test_db::truncate_all(&pool).await;

    let space_id = new_id();
    let space = make_space(
        &space_id,
        "did:plc:batch-owner",
        "com.example.batch",
        "batch-skey",
    );
    spaces_db::create_space(&pool, backend, &space)
        .await
        .expect("create_space failed");

    let author_did = "did:plc:batch-author";

    for i in 0..5 {
        let entry = OplogEntry {
            id: new_id(),
            space_id: space_id.clone(),
            author_did: author_did.to_string(),
            rev: "rev-batch".to_string(),
            idx: i,
            action: OplogAction::Create,
            collection: "com.example.item".to_string(),
            rkey: format!("item-{i}"),
            cid: Some(format!("bafy{i}")),
            prev: None,
            value: None,
            created_at: now_rfc3339(),
        };
        oplog::append_op(&pool, backend, &entry)
            .await
            .expect("append_op failed");
    }

    let (page1, cursor) = oplog::list_ops(&pool, backend, &space_id, author_did, None, 2)
        .await
        .expect("page 1 failed");
    assert_eq!(page1.len(), 2);
    assert_eq!(page1[0].idx, 0);
    assert_eq!(page1[1].idx, 1);
    let cursor = cursor.expect("expected a next-page cursor");

    let (page2, cursor2) = oplog::list_ops(&pool, backend, &space_id, author_did, Some(&cursor), 2)
        .await
        .expect("page 2 failed");
    assert_eq!(page2.len(), 2);
    assert_eq!(page2[0].idx, 2);
    assert_eq!(page2[1].idx, 3);

    let (page3, cursor3) = oplog::list_ops(
        &pool,
        backend,
        &space_id,
        author_did,
        Some(&cursor2.expect("expected a second cursor")),
        2,
    )
    .await
    .expect("page 3 failed");
    assert_eq!(page3.len(), 1, "the tail op must not be dropped");
    assert_eq!(page3[0].idx, 4);
    assert!(cursor3.is_none());
}

// ---------------------------------------------------------------------------
// Notification registrations
// ---------------------------------------------------------------------------

#[tokio::test]
#[serial]
async fn register_and_list_notify_registrations() {
    common::require_db!();
    let pool = test_db::test_pool().await;
    let backend = test_db::test_backend();
    test_db::truncate_all(&pool).await;

    let space_id = new_id();
    let space = make_space(
        &space_id,
        "did:plc:notify-owner",
        "com.example.notify",
        "notify-skey",
    );
    spaces_db::create_space(&pool, backend, &space)
        .await
        .expect("create_space failed");

    let service_did = "did:plc:notify-service";
    let endpoint = "https://service.example.com/notify";
    let registered_by = "did:plc:notify-owner";

    let (reg_id, _) = notifications::register(
        &pool,
        backend,
        &space_id,
        service_did,
        endpoint,
        registered_by,
        NotifyDelivery::Webhook,
    )
    .await
    .expect("register failed");
    assert!(!reg_id.is_empty());

    let all_regs = spaces_db::list_notify_registrations(&pool, backend, &space_id)
        .await
        .expect("list_notify_registrations failed");
    assert_eq!(all_regs.len(), 1);
    assert_eq!(all_regs[0].id, reg_id);
    assert_eq!(all_regs[0].endpoint, endpoint);
    assert_eq!(all_regs[0].service, service_did);
}

#[tokio::test]
#[serial]
async fn delete_notify_registration_removes_it() {
    common::require_db!();
    let pool = test_db::test_pool().await;
    let backend = test_db::test_backend();
    test_db::truncate_all(&pool).await;

    let space_id = new_id();
    let space = make_space(
        &space_id,
        "did:plc:del-notify-owner",
        "com.example.delnotify",
        "dn-skey",
    );
    spaces_db::create_space(&pool, backend, &space)
        .await
        .expect("create_space failed");

    let (reg_id, _) = notifications::register(
        &pool,
        backend,
        &space_id,
        "did:plc:svc",
        "https://svc.example.com/n",
        "did:plc:del-notify-owner",
        NotifyDelivery::Webhook,
    )
    .await
    .expect("register failed");

    let deleted = spaces_db::delete_notify_registration(&pool, backend, &reg_id)
        .await
        .expect("delete_notify_registration failed");
    assert!(deleted);

    let remaining = spaces_db::list_notify_registrations(&pool, backend, &space_id)
        .await
        .expect("list after delete failed");
    assert!(remaining.is_empty());
}

#[tokio::test]
#[serial]
async fn a_registered_syncer_is_notified_of_every_writer() {
    use wiremock::matchers::method;
    use wiremock::{Mock, MockServer, ResponseTemplate};

    common::require_db!();
    let pool = test_db::test_pool().await;
    let backend = test_db::test_backend();
    test_db::truncate_all(&pool).await;

    let space_id = new_id();
    let space = make_space(
        &space_id,
        "did:plc:fanout-owner",
        "com.example.fanout",
        "fo-skey",
    );
    spaces_db::create_space(&pool, backend, &space)
        .await
        .expect("create_space failed");

    let syncer = MockServer::start().await;
    Mock::given(method("POST"))
        .respond_with(ResponseTemplate::new(200))
        .expect(2)
        .mount(&syncer)
        .await;

    notifications::register(
        &pool,
        backend,
        &space_id,
        "did:web:syncer.example",
        &syncer.uri(),
        "did:web:syncer.example",
        NotifyDelivery::Webhook,
    )
    .await
    .expect("register failed");

    let http = reqwest::Client::new();
    for author in ["did:plc:alice", "did:plc:bob"] {
        notifications::dispatch_write_notifications(
            &pool,
            backend,
            &http,
            None,
            &space_id,
            author,
            &[notifications::WebhookWrite {
                collection: "com.example.post".into(),
                rkey: "rk".into(),
                cid: None,
            }],
        )
        .await
        .expect("dispatch failed");
    }
}

#[tokio::test]
#[serial]
async fn registering_again_replaces_the_earlier_registration() {
    common::require_db!();
    let pool = test_db::test_pool().await;
    let backend = test_db::test_backend();
    test_db::truncate_all(&pool).await;

    let space_id = new_id();
    let space = make_space(&space_id, "did:plc:rereg-owner", "com.example.rereg", "rr");
    spaces_db::create_space(&pool, backend, &space)
        .await
        .expect("create_space failed");

    for endpoint in ["https://old.example/n", "https://new.example/n"] {
        notifications::register(
            &pool,
            backend,
            &space_id,
            "did:web:syncer.example",
            endpoint,
            "did:web:syncer.example",
            NotifyDelivery::Webhook,
        )
        .await
        .expect("register failed");
    }

    let regs = spaces_db::list_notify_registrations(&pool, backend, &space_id)
        .await
        .expect("list failed");
    assert_eq!(regs.len(), 1);
    assert_eq!(regs[0].endpoint, "https://new.example/n");
}

#[tokio::test]
#[serial]
async fn expired_registrations_are_not_listed() {
    common::require_db!();
    let pool = test_db::test_pool().await;
    let backend = test_db::test_backend();
    test_db::truncate_all(&pool).await;

    let space_id = new_id();
    let space = make_space(
        &space_id,
        "did:plc:expiry-owner",
        "com.example.expiry",
        "ex",
    );
    spaces_db::create_space(&pool, backend, &space)
        .await
        .expect("create_space failed");

    spaces_db::register_notify(
        &pool,
        backend,
        &NotifyRegistration {
            id: new_id(),
            space_id: space_id.clone(),
            service: "did:web:lapsed.example".into(),
            endpoint: "https://lapsed.example/n".into(),
            registered_by: "did:web:lapsed.example".into(),
            expires_at: "2020-01-01T00:00:00+00:00".into(),
            created_at: now_rfc3339(),
            delivery: NotifyDelivery::Webhook,
        },
    )
    .await
    .expect("register_notify failed");

    let regs = spaces_db::list_notify_registrations(&pool, backend, &space_id)
        .await
        .expect("list failed");
    assert!(regs.is_empty());
}

// ---------------------------------------------------------------------------
// Space members
// ---------------------------------------------------------------------------

#[tokio::test]
#[serial]
async fn add_and_get_member() {
    common::require_db!();
    let pool = test_db::test_pool().await;
    let backend = test_db::test_backend();
    test_db::truncate_all(&pool).await;

    let space_id = new_id();
    let space = make_space(
        &space_id,
        "did:plc:member-owner",
        "com.example.member",
        "member-skey",
    );
    spaces_db::create_space(&pool, backend, &space)
        .await
        .expect("create_space failed");

    let member_did = "did:plc:new-member";
    let member = SpaceMember {
        id: new_id(),
        space_id: space_id.clone(),
        did: member_did.to_string(),
        access: MemberAccess::READ,
        is_delegation: false,
        granted_by: Some("did:plc:member-owner".to_string()),
        created_at: now_rfc3339(),
    };
    spaces_db::add_member(&pool, backend, &member)
        .await
        .expect("add_member failed");

    let fetched = spaces_db::get_member(&pool, backend, &space_id, member_did)
        .await
        .expect("get_member failed")
        .expect("member not found");

    assert_eq!(fetched.did, member_did);
    assert_eq!(fetched.access, MemberAccess::READ);
    assert!(!fetched.is_delegation);
}

#[tokio::test]
#[serial]
async fn resolve_members_preserves_read_self() {
    common::require_db!();
    let pool = test_db::test_pool().await;
    let backend = test_db::test_backend();
    test_db::truncate_all(&pool).await;

    let space_id = new_id();
    let space = make_space(
        &space_id,
        "did:plc:rs-owner",
        "com.example.readself",
        "rs-skey",
    );
    spaces_db::create_space(&pool, backend, &space)
        .await
        .expect("create_space failed");

    let member_did = "did:plc:rs-member";
    spaces_db::add_member(
        &pool,
        backend,
        &SpaceMember {
            id: new_id(),
            space_id: space_id.clone(),
            did: member_did.to_string(),
            access: MemberAccess::READ_SELF,
            is_delegation: false,
            granted_by: Some("did:plc:rs-owner".to_string()),
            created_at: now_rfc3339(),
        },
    )
    .await
    .expect("add_member failed");

    // Resolution must not promote read_self to full read.
    let access = happyview::spaces::members::is_member(&pool, backend, &space_id, member_did)
        .await
        .expect("is_member failed");
    assert_eq!(access, Some(MemberAccess::READ_SELF));
}

#[tokio::test]
#[serial]
async fn space_credential_revocation_round_trip() {
    common::require_db!();
    let pool = test_db::test_pool().await;
    let backend = test_db::test_backend();
    test_db::truncate_all(&pool).await;

    let space_id = new_id();
    let space = make_space(&space_id, "did:plc:cred-owner", "com.example.cred", "cred");
    spaces_db::create_space(&pool, backend, &space)
        .await
        .expect("create_space failed");

    let member = "did:plc:cred-member";
    let token_hash = "abc123hash";
    let sql = happyview::db::adapt_sql(
        "INSERT INTO happyview_space_credentials (id, space_id, issued_to, token_hash, expires_at, created_at) VALUES (?, ?, ?, ?, ?, ?)",
        backend,
    );
    happyview::db::query(&sql)
        .bind(new_id())
        .bind(&space_id)
        .bind(member)
        .bind(token_hash)
        .bind(now_rfc3339())
        .bind(now_rfc3339())
        .execute(&pool)
        .await
        .expect("insert credential row");

    assert!(
        !spaces_db::is_space_credential_revoked(&pool, backend, token_hash)
            .await
            .unwrap()
    );

    let revoked = spaces_db::revoke_space_credentials_for_member(&pool, backend, &space_id, member)
        .await
        .unwrap();
    assert_eq!(revoked, 1);

    assert!(
        spaces_db::is_space_credential_revoked(&pool, backend, token_hash)
            .await
            .unwrap()
    );
}

#[tokio::test]
#[serial]
async fn remove_member() {
    common::require_db!();
    let pool = test_db::test_pool().await;
    let backend = test_db::test_backend();
    test_db::truncate_all(&pool).await;

    let space_id = new_id();
    let space = make_space(&space_id, "did:plc:rm-owner", "com.example.rm", "rm-skey");
    spaces_db::create_space(&pool, backend, &space)
        .await
        .expect("create_space failed");

    let member_did = "did:plc:rm-member";
    let member = SpaceMember {
        id: new_id(),
        space_id: space_id.clone(),
        did: member_did.to_string(),
        access: MemberAccess::WRITE,
        is_delegation: false,
        granted_by: None,
        created_at: now_rfc3339(),
    };
    spaces_db::add_member(&pool, backend, &member)
        .await
        .expect("add_member failed");

    let removed = spaces_db::remove_member(&pool, backend, &space_id, member_did)
        .await
        .expect("remove_member failed");
    assert!(removed);

    let after = spaces_db::get_member(&pool, backend, &space_id, member_did)
        .await
        .expect("get_member after remove failed");
    assert!(after.is_none());
}

// ---------------------------------------------------------------------------
// Space records
// ---------------------------------------------------------------------------

#[tokio::test]
#[serial]
async fn upsert_and_get_space_record() {
    common::require_db!();
    let pool = test_db::test_pool().await;
    let backend = test_db::test_backend();
    test_db::truncate_all(&pool).await;

    let space_id = new_id();
    let space = make_space(
        &space_id,
        "did:plc:rec-owner",
        "com.example.rec",
        "rec-skey",
    );
    spaces_db::create_space(&pool, backend, &space)
        .await
        .expect("create_space failed");

    let author_did = "did:plc:rec-author";
    let uri = format!("at://{author_did}/com.example.item/rec001");
    let record = SpaceRecord {
        uri: uri.clone(),
        space_id: space_id.clone(),
        author_did: author_did.to_string(),
        collection: "com.example.item".to_string(),
        rkey: "rec001".to_string(),
        record: serde_json::json!({"title": "hello"}),
        cid: "bafycid001".to_string(),
        indexed_at: now_rfc3339(),
    };

    spaces_db::upsert_space_record(&mut pool.acquire().await.unwrap(), backend, &record)
        .await
        .expect("upsert_space_record failed");

    let fetched = spaces_db::get_space_record(&pool, backend, &uri)
        .await
        .expect("get_space_record failed")
        .expect("record not found");

    assert_eq!(fetched.uri, uri);
    assert_eq!(fetched.record["title"], "hello");
    assert_eq!(fetched.cid, "bafycid001");
}

#[tokio::test]
#[serial]
async fn upsert_space_record_overwrites_existing() {
    common::require_db!();
    let pool = test_db::test_pool().await;
    let backend = test_db::test_backend();
    test_db::truncate_all(&pool).await;

    let space_id = new_id();
    let space = make_space(
        &space_id,
        "did:plc:upsert-owner",
        "com.example.upsert",
        "upsert-skey",
    );
    spaces_db::create_space(&pool, backend, &space)
        .await
        .expect("create_space failed");

    let uri = "at://did:plc:upsert-author/com.example.item/upd001";
    let first = SpaceRecord {
        uri: uri.to_string(),
        space_id: space_id.clone(),
        author_did: "did:plc:upsert-author".to_string(),
        collection: "com.example.item".to_string(),
        rkey: "upd001".to_string(),
        record: serde_json::json!({"v": 1}),
        cid: "cid-v1".to_string(),
        indexed_at: now_rfc3339(),
    };
    spaces_db::upsert_space_record(&mut pool.acquire().await.unwrap(), backend, &first)
        .await
        .expect("first upsert failed");

    let second = SpaceRecord {
        record: serde_json::json!({"v": 2}),
        cid: "cid-v2".to_string(),
        ..first
    };
    spaces_db::upsert_space_record(&mut pool.acquire().await.unwrap(), backend, &second)
        .await
        .expect("second upsert failed");

    let fetched = spaces_db::get_space_record(&pool, backend, uri)
        .await
        .expect("get_space_record failed")
        .expect("record not found");
    assert_eq!(fetched.record["v"], 2);
    assert_eq!(fetched.cid, "cid-v2");
}

// ---------------------------------------------------------------------------
// find_blob_author_did — LIKE wildcard safety (L8)
// ---------------------------------------------------------------------------

#[tokio::test]
#[serial]
async fn find_blob_author_did_treats_cid_wildcards_literally() {
    common::require_db!();
    let pool = test_db::test_pool().await;
    let backend = test_db::test_backend();
    test_db::truncate_all(&pool).await;

    let space_id = new_id();
    let did = "did:plc:blob-space-owner";
    let space = make_space(&space_id, did, "com.example.test", "blobspace");
    spaces_db::create_space(&pool, backend, &space)
        .await
        .expect("create_space failed");

    let author = "did:plc:blob-author";
    let blob_cid = "bafyrealcid";
    let record = SpaceRecord {
        uri: format!("at://{did}/space/com.example.test/blobspace/{author}/com.example.post/rk1"),
        space_id: space_id.clone(),
        author_did: author.to_string(),
        collection: "com.example.post".to_string(),
        rkey: "rk1".to_string(),
        record: serde_json::json!({ "image": { "$link": blob_cid } }),
        cid: "bafyrecordcid".to_string(),
        indexed_at: now_rfc3339(),
    };
    spaces_db::insert_space_record(&mut pool.acquire().await.unwrap(), backend, &record)
        .await
        .expect("insert_space_record failed");

    // A genuine CID still resolves to the author (escaping must not break lookups).
    let found = spaces_db::find_blob_author_did(&pool, backend, &space_id, blob_cid)
        .await
        .unwrap();
    assert_eq!(found.as_deref(), Some(author));

    // `%` must be matched literally, not as a wildcard that leaks any blob ref.
    let wildcard = spaces_db::find_blob_author_did(&pool, backend, &space_id, "%")
        .await
        .unwrap();
    assert_eq!(wildcard, None, "'%' leaked a record via a LIKE wildcard");

    // `_` must not match the single differing character of a real CID.
    let underscore = spaces_db::find_blob_author_did(&pool, backend, &space_id, "bafyreal_id")
        .await
        .unwrap();
    assert_eq!(underscore, None, "'_' leaked a record via a LIKE wildcard");
}

// ---------------------------------------------------------------------------
// Read and write policies
// ---------------------------------------------------------------------------

#[tokio::test]
#[serial]
async fn managing_app_policy_survives_the_round_trip_with_its_app() {
    common::require_db!();
    let pool = test_db::test_pool().await;
    let backend = test_db::test_backend();
    test_db::truncate_all(&pool).await;

    let mut space = make_space("s-policy-1", "did:plc:auth", "com.example.forum", "main");
    space.read_policy = Policy::ManagingApp {
        managing_app: "did:web:app#forum".into(),
    };
    space.write_policy = Policy::ManagingApp {
        managing_app: "did:web:app#forum".into(),
    };
    spaces_db::create_space(&pool, backend, &space)
        .await
        .unwrap();

    let mut conn = pool.acquire().await.unwrap();
    let back = spaces_db::get_space(&mut *conn, backend, "s-policy-1")
        .await
        .unwrap()
        .expect("space exists");

    // The app is stored inside the policy value, so a round-trip that loses it
    // would disable managing-app gating.
    assert_eq!(back.read_policy.managing_app(), Some("did:web:app#forum"));
    assert_eq!(back.write_policy.managing_app(), Some("did:web:app#forum"));
}

#[tokio::test]
#[serial]
async fn read_and_write_policies_are_independent() {
    common::require_db!();
    let pool = test_db::test_pool().await;
    let backend = test_db::test_backend();
    test_db::truncate_all(&pool).await;

    // A space anyone may read but only members may write.
    let mut space = make_space("s-policy-2", "did:plc:auth", "com.example.forum", "main");
    space.read_policy = Policy::Public;
    space.write_policy = Policy::MemberList;
    spaces_db::create_space(&pool, backend, &space)
        .await
        .unwrap();

    let mut conn = pool.acquire().await.unwrap();
    let back = spaces_db::get_space(&mut *conn, backend, "s-policy-2")
        .await
        .unwrap()
        .expect("space exists");

    assert_eq!(back.read_policy, Policy::Public);
    assert_eq!(back.write_policy, Policy::MemberList);
}

#[tokio::test]
#[serial]
async fn an_unreadable_policy_column_falls_back_to_member_list() {
    common::require_db!();
    let pool = test_db::test_pool().await;
    let backend = test_db::test_backend();
    test_db::truncate_all(&pool).await;

    let space = make_space("s-policy-3", "did:plc:auth", "com.example.forum", "main");
    spaces_db::create_space(&pool, backend, &space)
        .await
        .unwrap();

    // Corrupt the stored policy directly.
    let sql = happyview::db::adapt_sql(
        "UPDATE happyview_spaces SET read_policy = ? WHERE id = ?",
        backend,
    );
    happyview::db::query(&sql)
        .bind("{not valid json")
        .bind("s-policy-3")
        .execute(&pool)
        .await
        .unwrap();

    let mut conn = pool.acquire().await.unwrap();
    let back = spaces_db::get_space(&mut *conn, backend, "s-policy-3")
        .await
        .unwrap()
        .expect("a corrupt policy must not make the space unreadable");

    // An unreadable policy must not open the space up, so it falls back to the
    // restrictive policy rather than Public.
    assert_eq!(back.read_policy, Policy::MemberList);
}

/// A member insert reads the policy under the space's row lock. One that
/// starts while a migration to a managedspace holds the row waits for it,
/// then sees the managedspace and stores nothing, rather than reading the old
/// policy and landing a member after the list was discarded.
#[tokio::test]
#[serial]
async fn a_member_insert_waits_for_a_migration_holding_the_space() {
    common::require_db!();
    let pool = test_db::test_pool().await;
    let backend = test_db::test_backend();
    test_db::truncate_all(&pool).await;

    let space = make_space(&new_id(), "did:plc:lock-owner", "com.example.lock", "main");
    spaces_db::create_space(&pool, backend, &space)
        .await
        .expect("create_space failed");

    let mut migration = happyview::db::begin_write(&pool, backend)
        .await
        .expect("begin failed");
    let mut managed = space.clone();
    let managing_app = Policy::ManagingApp {
        managing_app: "did:plc:app".into(),
    };
    managed.read_policy = managing_app.clone();
    managed.write_policy = managing_app;
    spaces_db::update_space(&mut *migration, backend, &managed)
        .await
        .expect("update_space failed");
    spaces_db::remove_all_members(&mut *migration, backend, &space.id)
        .await
        .expect("remove_all_members failed");

    let member = SpaceMember {
        id: new_id(),
        space_id: space.id.clone(),
        did: "did:plc:lock-member".into(),
        access: MemberAccess::WRITE,
        is_delegation: false,
        granted_by: None,
        created_at: now_rfc3339(),
    };
    let insert = {
        let (pool, member) = (pool.clone(), member.clone());
        tokio::spawn(
            async move { spaces_db::insert_member_if_allowed(&pool, backend, &member).await },
        )
    };
    tokio::time::sleep(std::time::Duration::from_millis(300)).await;
    assert!(
        !insert.is_finished(),
        "the insert did not wait for the migration holding the space"
    );

    migration.commit().await.expect("commit failed");
    let stored = insert.await.unwrap().expect("insert failed");
    assert!(!stored, "a member was stored on the managedspace");
    assert!(
        spaces_db::get_member(&pool, backend, &space.id, &member.did)
            .await
            .unwrap()
            .is_none()
    );
}
