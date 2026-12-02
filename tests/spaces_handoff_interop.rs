//! Handing a space's DID to the Bluesky reference PDS, and bringing it back.
//!
//! Ignored by default; it needs the stack running:
//!
//!   docker compose --env-file interop/images.env -f docker-compose.spaces-ga.yml up -d --wait
//!   cargo test --test spaces_handoff_interop -- --ignored --nocapture
//!   docker compose -f docker-compose.spaces-ga.yml down -v
//!
//! `HANDOFF_INTEROP_PDS` and `HANDOFF_INTEROP_PLC` point it at another stack.
//!
//! The new host asks HappyView's checkAccess before it gives HappyView a
//! sync credential, and this test serves no HappyView for it to reach, so the
//! hand-off stops at its last step, retrying. Everything up to it is real:
//! the account, the imported space, the PLC operation and activation.

use happyview::spaces::authority::Hosting;
use happyview::spaces::handoff::{control, job, store};
use happyview::spaces::types::{AppAccess, MemberAccess, Policy, Space, SpaceMember};
use uuid::Uuid;

const ADMIN: &str = "did:plc:interopadmin";
const MEMBER: &str = "did:plc:interopmember";
const PUBLIC_URL: &str = "https://happyview.interop.test";

fn pds() -> String {
    std::env::var("HANDOFF_INTEROP_PDS").unwrap_or_else(|_| "http://localhost:2595".into())
}

fn plc() -> String {
    std::env::var("HANDOFF_INTEROP_PLC").unwrap_or_else(|_| "http://localhost:2596".into())
}

async fn pds_endpoint(did: &str) -> String {
    let doc: serde_json::Value = reqwest::get(format!("{}/{did}/data", plc()))
        .await
        .expect("the PLC directory answers")
        .json()
        .await
        .unwrap();
    doc["services"]["atproto_pds"]["endpoint"]
        .as_str()
        .unwrap()
        .to_string()
}

async fn hosting(state: &happyview::AppState, space: &Space) -> Hosting {
    happyview::spaces::authority::space_hosting(&state.db, state.db_backend, space)
        .await
        .unwrap()
}

#[tokio::test]
#[ignore]
async fn a_space_moves_to_the_reference_pds_and_comes_back() {
    let mut state = happyview::test_support::test_state_with_pool(
        happyview::test_support::migrated_memory_pool().await,
    );
    state.config.plc_url = plc();
    state.config.public_url = PUBLIC_URL.into();
    state.config.space_handoff_mailbox = Some("ops@happyview.interop.test".into());
    happyview::test_support::provision_space_signing_key(&state).await;
    // The instance's identity, which manages the space once it has moved.
    {
        use base64::Engine;
        let sealed = happyview::plugin::encryption::encrypt(
            &happyview::test_support::TEST_ENCRYPTION_KEY,
            &[0x33u8; 32],
        )
        .unwrap();
        happyview::service_identity::upsert_identity(
            &state.db,
            state.db_backend,
            &happyview::service_identity::IdentityMode::DidPlc,
            Some("did:plc:happyviewinteropaaaaaaaa"),
            Some(&base64::engine::general_purpose::STANDARD.encode(sealed)),
            None,
            None,
        )
        .await
        .unwrap();
    }

    let skey = format!("k{}", &Uuid::new_v4().simple().to_string()[..10]);
    let did = happyview::spaces::authority::create(&state, ADMIN, "com.example.forum", &skey, None)
        .await
        .expect("the space DID is published");
    let now = happyview::db::now_rfc3339();
    let space = Space {
        id: Uuid::new_v4().to_string(),
        did: did.clone(),
        authority_did: did.clone(),
        creator_did: ADMIN.into(),
        type_nsid: "com.example.forum".into(),
        skey,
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
    happyview::spaces::db::create_space(&state.db, state.db_backend, &space)
        .await
        .unwrap();
    happyview::spaces::db::add_member(
        &state.db,
        state.db_backend,
        &SpaceMember {
            id: Uuid::new_v4().to_string(),
            space_id: space.id.clone(),
            did: MEMBER.into(),
            access: MemberAccess::WRITE,
            is_delegation: false,
            granted_by: Some(ADMIN.into()),
            created_at: now,
        },
    )
    .await
    .unwrap();

    // Start, as the admin route does once the reauth token is spent.
    let request = control::StartRequest {
        target_pds: pds(),
        invite_code: None,
        confirm_did: Some(did.clone()),
        confirm_drop_published_members: false,
        confirm_new_members_need_spaces_pds: true,
    };
    let checked = match control::check_start(&state, &space, &request).await {
        Ok(checked) => checked,
        // A stack pinned to a PDS from before space migration has nothing to
        // hand a space to. The refusal is the behaviour under test there.
        Err(e) if e.to_string().contains("importSpaceMeta") => {
            println!("skipped: the stack's PDS can't take a space ({e})");
            return;
        }
        Err(e) => panic!("the reference PDS is a target: {e:?}"),
    };
    let id = control::start(&state, ADMIN, &space, &request, checked)
        .await
        .unwrap();

    // Run the job's steps here rather than through a worker.
    let advanced = job::advance(&state, &id).await;
    let handoff = store::get(&state, &id).await.unwrap().unwrap();
    println!("advanced to {} ({advanced:?})", handoff.step);
    assert!(
        matches!(handoff.step.as_str(), "active" | "done"),
        "{advanced:?}"
    );
    assert_eq!(hosting(&state, &space).await, Hosting::Delegated);
    assert_eq!(pds_endpoint(&did).await, pds());

    // The new host has the space, managed by this instance.
    let target = happyview::spaces::handoff::target::Target::open(&pds(), "happyview-interop")
        .await
        .unwrap();
    let (password, _) = store::secrets(&state, &id).await.unwrap();
    let session = target.create_session(&did, &password).await.unwrap();
    let policy = target
        .get_space(&session, &job::space_ref(&space))
        .await
        .unwrap()
        .expect("the space was imported");
    assert_eq!(policy, job::target_policy(&state, &space).await.unwrap());

    // Bring it back.
    control::undelegate(&state, ADMIN, &space).await.unwrap();
    assert_eq!(hosting(&state, &space).await, Hosting::Hosted);
    assert_eq!(pds_endpoint(&did).await, PUBLIC_URL);
}
