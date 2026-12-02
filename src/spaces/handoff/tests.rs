//! Behaviour of a space as it is handed to another PDS, across the code that
//! must change with it.

use crate::AppState;
use crate::spaces::authority::Hosting;
use crate::spaces::types::{AppAccess, Policy, Space, SpaceConfig};

const DID: &str = "did:plc:handedoffspace00000000";
const MEMBER: &str = "did:plc:member";

/// A space on its own DID, as if this instance had created it, with
/// `publishMembers` on, in `hosting`.
async fn space_in(hosting: Hosting) -> (AppState, Space) {
    let state = crate::test_support::test_state_with_pool(
        crate::test_support::migrated_memory_pool().await,
    );
    let now = crate::db::now_rfc3339();
    crate::db::query(
        "INSERT INTO happyview_space_authorities (did, signing_key_enc, kem_key_enc, rotation_key_enc, creator_rotation_key, genesis_op, plc_state, created_by, space_type, skey, created_at, updated_at, hosting) \
         VALUES (?, X'00', X'00', X'00', NULL, '{}', 'published', 'did:plc:creator', 'com.example.forum', 'general', ?, ?, ?)",
    )
    .bind(DID)
    .bind(&now)
    .bind(&now)
    .bind(hosting.as_str())
    .execute(&state.db)
    .await
    .unwrap();
    let mut config = SpaceConfig::default();
    config
        .extra
        .insert("publishMembers".into(), serde_json::Value::Bool(true));
    let space = Space {
        id: uuid::Uuid::new_v4().to_string(),
        did: DID.into(),
        authority_did: DID.into(),
        creator_did: "did:plc:creator".into(),
        type_nsid: "com.example.forum".into(),
        skey: "general".into(),
        display_name: None,
        description: None,
        read_policy: Policy::MemberList,
        write_policy: Policy::MemberList,
        app_access: AppAccess::Open,
        config,
        revision: None,
        created_at: now.clone(),
        updated_at: now,
    };
    crate::spaces::db::create_space(&state.db, state.db_backend, &space)
        .await
        .unwrap();
    (state, space)
}

async fn set_hosting(state: &AppState, hosting: Hosting) {
    crate::db::query("UPDATE happyview_space_authorities SET hosting = ?")
        .bind(hosting.as_str())
        .execute(&state.db)
        .await
        .unwrap();
}

async fn host_mode(state: &AppState, space: &Space, did: &str) -> Option<String> {
    let mut conn = state.db.acquire().await.unwrap();
    crate::spaces::db::read_repo_state(&mut conn, state.db_backend, &space.id, did)
        .await
        .unwrap()
        .map(|r| r.host_mode.as_str().to_string())
}

/// Must-fix 4: only the insert path refuses. A space this instance doesn't
/// host never gains a repo hosted here, but its existing rows still read.
#[tokio::test]
async fn a_space_not_hosted_here_gains_no_hosted_repo_but_keeps_its_rows() {
    let (state, space) = space_in(Hosting::Hosted).await;
    {
        let mut conn = state.db.acquire().await.unwrap();
        let row = crate::spaces::db::get_or_create_repo_state(
            &mut conn,
            state.db_backend,
            &space.id,
            DID,
        )
        .await
        .unwrap();
        assert_eq!(row.host_mode.as_str(), "polyfill");
    }
    for hosting in [Hosting::HandingOff, Hosting::Delegated] {
        set_hosting(&state, hosting).await;
        let mut conn = state.db.acquire().await.unwrap();
        // The existing row still reads.
        crate::spaces::db::get_or_create_repo_state(&mut conn, state.db_backend, &space.id, DID)
            .await
            .unwrap();
        // A new one is refused.
        let err = crate::spaces::db::get_or_create_repo_state(
            &mut conn,
            state.db_backend,
            &space.id,
            MEMBER,
        )
        .await
        .unwrap_err();
        assert!(
            matches!(&err, crate::error::AppError::XrpcError { code, .. } if *code == "SpaceMoved"),
            "{hosting:?}: {err:?}"
        );
    }
    assert_eq!(host_mode(&state, &space, MEMBER).await, None);
}

/// Must-fix 1 (H4): a new writer the index catches up on after the switch
/// gets a native row, and an existing row's mode is never changed.
#[tokio::test]
async fn catch_up_creates_native_rows_and_leaves_existing_ones_alone() {
    let (state, space) = space_in(Hosting::Hosted).await;
    {
        let mut conn = state.db.acquire().await.unwrap();
        crate::spaces::db::get_or_create_repo_state(&mut conn, state.db_backend, &space.id, DID)
            .await
            .unwrap();
    }
    set_hosting(&state, Hosting::Delegated).await;
    let mut conn = state.db.acquire().await.unwrap();
    let row = crate::spaces::db::get_or_create_native_repo_state(
        &mut conn,
        state.db_backend,
        &space.id,
        MEMBER,
    )
    .await
    .unwrap();
    assert_eq!(row.host_mode.as_str(), "native");
    let authority = crate::spaces::db::get_or_create_native_repo_state(
        &mut conn,
        state.db_backend,
        &space.id,
        DID,
    )
    .await
    .unwrap();
    assert_eq!(authority.host_mode.as_str(), "polyfill");
}

/// Must-fix 2: a space this instance doesn't host publishes nothing, so a
/// member change commits nothing to the authority's repo.
#[tokio::test]
async fn a_space_not_hosted_here_publishes_nothing() {
    let (state, space) = space_in(Hosting::Hosted).await;
    assert!(
        crate::spaces::publish::may_touch(&state, &space, crate::spaces::publish::Scope::All)
            .await
            .unwrap()
    );
    for hosting in [Hosting::HandingOff, Hosting::Delegated] {
        set_hosting(&state, hosting).await;
        assert!(
            !crate::spaces::publish::may_touch(&state, &space, crate::spaces::publish::Scope::All)
                .await
                .unwrap(),
            "{hosting:?}"
        );
        crate::spaces::publish::sync(&state, &space.id, crate::spaces::publish::Scope::All)
            .await
            .unwrap();
        let records = crate::spaces::db::repo_collection_records(
            &state.db,
            state.db_backend,
            &space.id,
            DID,
            "com.atproto.memberspace.member",
            None,
        )
        .await
        .unwrap();
        assert!(records.is_empty(), "{hosting:?}");
    }
}
