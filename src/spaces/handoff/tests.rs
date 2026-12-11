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

/// Only the insert path refuses. A space this instance doesn't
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

/// A new writer the index catches up on after the switch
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

/// A space this instance doesn't host publishes nothing, so a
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

/// The routing table, cell by cell.
#[test]
fn the_routing_table_by_state() {
    use crate::spaces::forward::{Decision::*, classify, decide};
    let cases = [
        (
            "com.atproto.space.createRecord",
            ForwardOrRefuse,
            ForwardOrRefuse,
        ),
        (
            "dev.happyview.space.putRecord",
            ForwardOrRefuse,
            ForwardOrRefuse,
        ),
        (
            "com.atproto.space.getDelegationToken",
            Serve,
            ForwardOrRefuse,
        ),
        ("dev.happyview.space.getMemberGrant", Serve, ForwardOrRefuse),
        ("dev.happyview.space.listRecords", Serve, Serve),
        ("dev.happyview.space.getBlob", Serve, Serve),
        ("com.atproto.space.listRecords", Serve, ForwardOrRefuse),
        ("com.atproto.space.getRepo", Serve, ForwardOrRefuse),
        ("com.atproto.space.authorizeSpaceSync", Serve, Moved),
        ("com.atproto.space.listWriters", Serve, Moved),
        ("com.atproto.space.registerNotify", Serve, Moved),
        ("com.atproto.space.notifyRepoUpdate", TryLater, TryLater),
        ("com.atproto.space.notifyWrite", TryLater, TryLater),
        ("com.atproto.memberspace.putMembers", Serve, Serve),
        ("dev.happyview.space.removeMember", Serve, Serve),
        ("com.atproto.space.updateSpace", TryLater, Moved),
        ("com.atproto.space.deleteSpace", TryLater, Moved),
        ("com.atproto.space.removeWriter", TryLater, Moved),
    ];
    for (nsid, handing_off, delegated) in cases {
        let class = classify(nsid).unwrap_or_else(|| panic!("{nsid} unclassified"));
        assert_eq!(
            decide(class, Hosting::HandingOff),
            handing_off,
            "{nsid} handing off"
        );
        assert_eq!(
            decide(class, Hosting::Delegated),
            delegated,
            "{nsid} delegated"
        );
        assert_eq!(decide(class, Hosting::Hosted), Serve, "{nsid} hosted");
    }
    // Checked by the managing app's own route, never routed by host state.
    assert_eq!(classify("com.atproto.managedspace.checkAccess"), None);
    assert_eq!(classify("com.atproto.space.listSpaces"), None);
    assert_eq!(classify("com.atproto.space.importSpaceMeta"), None);
}

/// Through the router: a delegated space's host methods answer as moved, its
/// notifications wait, and its index is still served.
#[tokio::test]
async fn a_delegated_space_is_routed_by_the_table() {
    use axum::body::Body;
    use axum::http::{Request, StatusCode};
    use tower::ServiceExt;
    let (mut state, space) = space_in(Hosting::Delegated).await;
    state.config.public_url = "https://hv.example".into();
    crate::admin::settings::put_setting(
        &state.db,
        "feature.spaces_enabled",
        "true",
        state.db_backend,
    )
    .await
    .unwrap();
    let space_ref = urlencoding::encode(&format!(
        "at:space/{}/{}/{}",
        space.did, space.type_nsid, space.skey
    ))
    .into_owned();
    let call = |method: &str, uri: String, body: Option<serde_json::Value>| {
        let mut req = Request::builder()
            .method(method)
            .uri(uri)
            .header("host", "127.0.0.1");
        if body.is_some() {
            req = req.header("content-type", "application/json");
        }
        req.body(
            body.map(|b| Body::from(b.to_string()))
                .unwrap_or_else(Body::empty),
        )
        .unwrap()
    };
    state
        .domain_cache
        .insert(crate::domain::Domain {
            id: "primary".into(),
            url: "http://127.0.0.1".into(),
            is_primary: true,
            created_at: crate::db::now_rfc3339(),
            updated_at: crate::db::now_rfc3339(),
        })
        .await;
    let router = crate::testkit::app::router(&state);
    let resp = router
        .clone()
        .oneshot(call(
            "GET",
            format!("/xrpc/com.atproto.space.listWriters?space={space_ref}"),
            None,
        ))
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::BAD_REQUEST);
    let body = axum::body::to_bytes(resp.into_body(), 1 << 16)
        .await
        .unwrap();
    assert!(String::from_utf8_lossy(&body).contains("SpaceMoved"));

    let resp = router
        .clone()
        .oneshot(call(
            "POST",
            "/xrpc/com.atproto.space.notifyRepoUpdate".into(),
            Some(serde_json::json!({ "space": format!("at:space/{}/{}/{}", space.did, space.type_nsid, space.skey) })),
        ))
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::SERVICE_UNAVAILABLE);
    assert!(resp.headers().contains_key("retry-after"));

    // Not refused by the table: the handler answers (here, for want of auth).
    let resp = router
        .clone()
        .oneshot(call(
            "GET",
            format!("/xrpc/dev.happyview.space.listRecords?space={space_ref}"),
            None,
        ))
        .await
        .unwrap();
    let body = axum::body::to_bytes(resp.into_body(), 1 << 16)
        .await
        .unwrap();
    assert!(
        !String::from_utf8_lossy(&body).contains("SpaceMoved"),
        "{}",
        String::from_utf8_lossy(&body)
    );

    // A write without the caller's own PDS session to forward it with is
    // refused: as moved once delegated, and as try-again while handing off.
    let write = || {
        call(
            "POST",
            "/xrpc/com.atproto.space.createRecord".into(),
            Some(serde_json::json!({
                "space": format!("at:space/{}/{}/{}", space.did, space.type_nsid, space.skey),
                "collection": "com.example.note",
                "record": {},
            })),
        )
    };
    let resp = router.clone().oneshot(write()).await.unwrap();
    assert_eq!(resp.status(), StatusCode::BAD_REQUEST);
    set_hosting(&state, Hosting::HandingOff).await;
    let resp = router.clone().oneshot(write()).await.unwrap();
    assert_eq!(resp.status(), StatusCode::SERVICE_UNAVAILABLE);
}

/// The sync credential reads in the form it names, whatever form the caller
/// used; a host that refuses that form isn't asked again in another; and an
/// expired credential isn't used.
#[tokio::test]
async fn the_sync_credential_reads_in_its_own_form() {
    use crate::spaces::handoff::store;
    use crate::spaces::repo_access::RepoAccess;
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};
    let (state, space) = space_in(Hosting::Delegated).await;
    let pds = MockServer::start().await;
    let at_space = format!("at:space/{}/{}/{}", space.did, space.type_nsid, space.skey);
    let legacy = crate::spaces::UriForm::Legacy.write(&at_space);
    Mock::given(method("GET"))
        .and(path("/xrpc/com.atproto.space.getRecord"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({ "value": {} })))
        .mount(&pds)
        .await;
    let syncer = RepoAccess::Syncer {
        pds: pds.uri(),
        credential: zeroize::Zeroizing::new("credential".into()),
        key: crate::spaces::authority::random_key().unwrap(),
    };
    syncer
        .get_json(
            &state,
            &space,
            MEMBER,
            "com.atproto.space.getRecord",
            &[("space", legacy.clone()), ("rkey", "r".into())],
            vec![],
        )
        .await
        .unwrap();
    let sent = pds.received_requests().await.unwrap();
    let query: std::collections::HashMap<_, _> = sent[0].url.query_pairs().into_owned().collect();
    assert_eq!(query["space"], at_space);

    let refusing = MockServer::start().await;
    Mock::given(method("GET"))
        .respond_with(ResponseTemplate::new(400).set_body_json(serde_json::json!({
            "error": "InvalidSpaceUri", "message": "InvalidSpaceUri",
        })))
        .mount(&refusing)
        .await;
    let syncer = RepoAccess::Syncer {
        pds: refusing.uri(),
        credential: zeroize::Zeroizing::new("credential".into()),
        key: crate::spaces::authority::random_key().unwrap(),
    };
    let e = syncer
        .get_json(
            &state,
            &space,
            MEMBER,
            "com.atproto.space.getRecord",
            &[("space", at_space.clone())],
            vec![],
        )
        .await
        .unwrap_err();
    assert!(
        !crate::spaces::pds_support::refuses_space_uri_form(&e),
        "no other-form retry: {e:?}"
    );

    // No hand-off, no credential; an expired one, none either.
    assert!(
        crate::spaces::repo_access::readers(&state, &space, MEMBER)
            .await
            .is_empty()
    );
    let id = store::insert(
        &state,
        &store::NewHandoff {
            space_id: &space.id,
            did: DID,
            target_pds: "https://pds.example",
            target_did: "did:web:pds.example",
            handle: "space-x.pds.example",
            password: "pw",
            email: None,
            invite_code: None,
            legacy_entries: "repoint",
            started_by: "did:plc:admin",
        },
    )
    .await
    .unwrap();
    let past = (chrono::Utc::now() - chrono::Duration::minutes(1)).to_rfc3339();
    store::store_sync_credential(
        &state,
        &id,
        "credential",
        &crate::spaces::authority::random_key().unwrap(),
        Some(&past),
    )
    .await
    .unwrap();
    assert!(
        crate::spaces::repo_access::readers(&state, &space, MEMBER)
            .await
            .is_empty()
    );
}

mod cancel {
    use super::*;
    use crate::spaces::handoff::{control, store};
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    const TARGET: &str = "http://127.0.0.1:1";

    /// A space on a DID this instance created against a fake directory, which
    /// accepts every operation, mid hand-off in `hosting`.
    async fn handed(hosting: Hosting) -> (AppState, MockServer, Space, String, serde_json::Value) {
        handed_with(hosting, 200).await
    }

    /// [`handed`], with the directory answering updates with `submit_status`.
    async fn handed_with(
        hosting: Hosting,
        submit_status: u16,
    ) -> (AppState, MockServer, Space, String, serde_json::Value) {
        let mut state = crate::test_support::test_state_with_pool(
            crate::test_support::migrated_memory_pool().await,
        );
        let plc = MockServer::start().await;
        state.config.plc_url = plc.uri();
        state.config.public_url = "https://hv.example".into();
        crate::test_support::provision_space_signing_key(&state).await;
        Mock::given(method("POST"))
            .respond_with(ResponseTemplate::new(200))
            .up_to_n_times(1)
            .mount(&plc)
            .await;
        let did = crate::spaces::authority::create(
            &state,
            "did:plc:creator",
            "com.example.forum",
            "general",
            None,
        )
        .await
        .unwrap();
        let genesis: serde_json::Value = plc.received_requests().await.unwrap()[0]
            .body_json()
            .unwrap();
        Mock::given(method("POST"))
            .respond_with(
                ResponseTemplate::new(submit_status)
                    .set_body_json(serde_json::json!({ "message": "refused" })),
            )
            .mount(&plc)
            .await;
        let now = crate::db::now_rfc3339();
        let space = Space {
            id: uuid::Uuid::new_v4().to_string(),
            did: did.clone(),
            authority_did: did.clone(),
            creator_did: "did:plc:creator".into(),
            type_nsid: "com.example.forum".into(),
            skey: "general".into(),
            display_name: None,
            description: None,
            read_policy: Policy::MemberList,
            write_policy: Policy::MemberList,
            app_access: AppAccess::Open,
            config: SpaceConfig::default(),
            revision: None,
            created_at: now.clone(),
            updated_at: now,
        };
        crate::spaces::db::create_space(&state.db, state.db_backend, &space)
            .await
            .unwrap();
        set_hosting(&state, hosting).await;
        let id = store::insert(
            &state,
            &store::NewHandoff {
                space_id: &space.id,
                did: &did,
                target_pds: TARGET,
                target_did: "did:web:127.0.0.1%3a1",
                handle: "space-x.test",
                password: "pw",
                email: None,
                invite_code: None,
                legacy_entries: "repoint",
                started_by: "did:plc:admin",
            },
        )
        .await
        .unwrap();
        (state, plc, space, id, genesis)
    }

    async fn log_is(plc: &MockServer, did: &str, ops: Vec<(&str, serde_json::Value)>) {
        let entries: Vec<serde_json::Value> = ops
            .into_iter()
            .map(|(cid, op)| {
                serde_json::json!({
                    "did": did, "cid": cid, "nullified": false,
                    "createdAt": "2026-12-01T00:00:00.000Z", "operation": op,
                })
            })
            .collect();
        Mock::given(method("GET"))
            .and(path(format!("/{did}/log/audit")))
            .respond_with(ResponseTemplate::new(200).set_body_json(entries))
            .mount(plc)
            .await;
    }

    async fn updates(plc: &MockServer) -> Vec<serde_json::Value> {
        plc.received_requests()
            .await
            .unwrap()
            .into_iter()
            .filter(|r| r.method.as_str() == "POST")
            .map(|r| r.body_json::<serde_json::Value>().unwrap())
            .filter(|op| !op["prev"].is_null())
            .collect()
    }

    async fn hosting_of(state: &AppState, space: &Space) -> Hosting {
        crate::spaces::authority::space_hosting(&state.db, state.db_backend, space)
            .await
            .unwrap()
    }

    /// Before the operation is live, a cancel signs nothing and the space is
    /// hosted here again.
    #[tokio::test]
    async fn a_cancel_before_the_switch_signs_nothing_and_hosts_the_space_again() {
        let (state, plc, space, id, genesis) = handed(Hosting::HandingOff).await;
        log_is(&plc, &space.did, vec![("bafyreigenesis", genesis)]).await;
        control::cancel(&state, "did:plc:admin", &space, &id)
            .await
            .unwrap();
        assert!(updates(&plc).await.is_empty());
        assert_eq!(hosting_of(&state, &space).await, Hosting::Hosted);
        let h = store::get(&state, &id).await.unwrap().unwrap();
        assert_eq!(h.state, store::CANCELLED);
    }

    /// Once the directory has the operation, whatever step the job recorded,
    /// a cancel brings the DID back: it signs the restoring operation.
    #[tokio::test]
    async fn a_cancel_after_the_switch_brings_the_did_back() {
        // The job has not recorded the switch: the step says `meta`.
        let (state, plc, space, id, genesis) = handed(Hosting::HandingOff).await;
        store::set_step(&state, &id, store::Step::Meta)
            .await
            .unwrap();
        let mut switched = genesis.clone();
        switched["prev"] = "bafyreigenesis".into();
        switched["services"]["atproto_pds"]["endpoint"] = TARGET.into();
        switched["rotationKeys"].as_array_mut().unwrap().push(
            happyview_plc::private_key_to_did_key(&[7u8; 32])
                .unwrap()
                .into(),
        );
        log_is(
            &plc,
            &space.did,
            vec![
                ("bafyreigenesis", genesis.clone()),
                ("bafyreiswitch", switched),
            ],
        )
        .await;
        // The local switch hasn't happened either: the space is still
        // handing off here, though the DID already points at the target.
        control::cancel(&state, "did:plc:admin", &space, &id)
            .await
            .unwrap();
        let ops = updates(&plc).await;
        assert_eq!(ops.len(), 1);
        assert_eq!(ops[0]["prev"], "bafyreiswitch");
        assert_eq!(
            ops[0]["services"]["atproto_pds"]["endpoint"],
            "https://hv.example"
        );
        assert_eq!(ops[0]["rotationKeys"], genesis["rotationKeys"]);
        assert_eq!(
            ops[0]["verificationMethods"]["atproto"],
            genesis["verificationMethods"]["atproto"]
        );
        assert_eq!(hosting_of(&state, &space).await, Hosting::Hosted);
        let h = store::get(&state, &id).await.unwrap().unwrap();
        assert_eq!(h.state, store::CANCELLED);
    }

    /// A cancel that finds the DID moved but can't bring it back leaves the
    /// hand-off cancelling, to cancel again; nothing is stranded.
    #[tokio::test]
    async fn a_cancel_that_cant_bring_the_did_back_leaves_the_hand_off_active() {
        let (state, plc, space, id, genesis) = handed_with(Hosting::HandingOff, 400).await;
        let mut switched = genesis.clone();
        switched["prev"] = "bafyreigenesis".into();
        switched["services"]["atproto_pds"]["endpoint"] = TARGET.into();
        log_is(
            &plc,
            &space.did,
            vec![("bafyreigenesis", genesis), ("bafyreiswitch", switched)],
        )
        .await;
        assert!(
            control::cancel(&state, "did:plc:admin", &space, &id)
                .await
                .is_err()
        );
        let h = store::get(&state, &id).await.unwrap().unwrap();
        assert_eq!(h.state, store::CANCELLING);
        assert_eq!(hosting_of(&state, &space).await, Hosting::HandingOff);
        // A retry takes it from there.
        control::check_cancel(&state, &space, &id).await.unwrap();
    }

    /// A space left handing off with no hand-off running, or one whose
    /// cancel stopped part way, can be brought back; one with a hand-off
    /// running is cancelled instead.
    #[tokio::test]
    async fn undelegate_rescues_a_space_left_handing_off() {
        let (state, plc, space, id, genesis) = handed(Hosting::HandingOff).await;
        log_is(&plc, &space.did, vec![("bafyreigenesis", genesis)]).await;
        assert!(control::check_undelegate(&state, &space).await.is_err());
        // A cancel that stopped part way can be finished by an undelegate.
        store::mark_cancelling(&state, &id).await.unwrap();
        control::check_undelegate(&state, &space).await.unwrap();
        control::undelegate(&state, "did:plc:admin", &space)
            .await
            .unwrap();
        // The DID already points here: nothing is signed.
        assert!(updates(&plc).await.is_empty());
        assert_eq!(hosting_of(&state, &space).await, Hosting::Hosted);
    }

    /// A cancel that lands while the job freezes the space waits for it,
    /// then unfreezes: the space is never left frozen with nothing running.
    #[tokio::test]
    async fn a_cancel_during_the_freeze_unfreezes() {
        let (state, plc, space, id, genesis) = handed(Hosting::Hosted).await;
        log_is(&plc, &space.did, vec![("bafyreigenesis", genesis)]).await;
        // The job's run holds the space's lock, as `advance` does.
        let guard = control::lock(&space.id).await;
        let cancel = {
            let (state, space, id) = (state.clone(), space.clone(), id.clone());
            tokio::spawn(async move { control::cancel(&state, "did:plc:admin", &space, &id).await })
        };
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        assert!(!cancel.is_finished(), "the cancel waits for the job");
        crate::spaces::publish::withdraw_and_freeze(&state, &space.id)
            .await
            .unwrap();
        assert_eq!(hosting_of(&state, &space).await, Hosting::HandingOff);
        drop(guard);
        cancel.await.unwrap().unwrap();
        assert_eq!(hosting_of(&state, &space).await, Hosting::Hosted);
        assert_eq!(
            store::get(&state, &id).await.unwrap().unwrap().state,
            store::CANCELLED
        );
    }

    /// A run that starts after a cancel touches nothing.
    #[tokio::test]
    async fn a_run_after_a_cancel_never_freezes() {
        let (state, plc, space, id, genesis) = handed(Hosting::Hosted).await;
        log_is(&plc, &space.did, vec![("bafyreigenesis", genesis)]).await;
        control::cancel(&state, "did:plc:admin", &space, &id)
            .await
            .unwrap();
        crate::spaces::handoff::job::advance(&state, &id)
            .await
            .unwrap();
        assert_eq!(hosting_of(&state, &space).await, Hosting::Hosted);
    }

    /// A failed run undoes the freeze only when the directory shows the DID
    /// unmoved with nothing unsettled: an operation whose answer was lost,
    /// or one already in the log, keeps the space frozen for a retry.
    #[tokio::test]
    async fn a_lost_or_landed_operation_keeps_the_freeze() {
        use crate::spaces::handoff::job::moved_or_pending;
        // Unmoved, nothing pending: the freeze may be undone.
        let (state, plc, space, id, genesis) = handed(Hosting::HandingOff).await;
        log_is(&plc, &space.did, vec![("bafyreigenesis", genesis.clone())]).await;
        assert!(!moved_or_pending(&state, &id).await.unwrap());

        // An operation submitted just now whose answer was lost.
        let now = crate::db::now_rfc3339();
        crate::db::query(
            "INSERT INTO happyview_space_plc_ops (id, did, prev, signed_op, summary, state, actor_did, created_at, updated_at) VALUES ('op1', ?, 'bafyreigenesis', '{}', '{}', 'prepared', 'did:plc:admin', ?, ?)",
        )
        .bind(&space.did)
        .bind(&now)
        .bind(&now)
        .execute(&state.db)
        .await
        .unwrap();
        assert!(moved_or_pending(&state, &id).await.unwrap());

        // An operation already in the log, pointing at the target.
        let (state, plc, space, id, genesis) = handed(Hosting::HandingOff).await;
        let mut switched = genesis.clone();
        switched["prev"] = "bafyreigenesis".into();
        switched["services"]["atproto_pds"]["endpoint"] = TARGET.into();
        log_is(
            &plc,
            &space.did,
            vec![("bafyreigenesis", genesis), ("bafyreiswitch", switched)],
        )
        .await;
        assert!(moved_or_pending(&state, &id).await.unwrap());
    }

    /// A cancel that fails after the restoring operation landed is retried
    /// from its cancelling mark: the job, meanwhile, does nothing, and the
    /// retry signs nothing again.
    #[tokio::test]
    async fn a_cancel_that_fails_after_the_restore_is_finished_by_a_retry() {
        let (state, plc, space, id, genesis) = handed(Hosting::Delegated).await;
        store::set_step(&state, &id, store::Step::Active)
            .await
            .unwrap();
        let mut switched = genesis.clone();
        switched["prev"] = "bafyreigenesis".into();
        switched["services"]["atproto_pds"]["endpoint"] = TARGET.into();
        log_is(
            &plc,
            &space.did,
            vec![
                ("bafyreigenesis", genesis.clone()),
                ("bafyreiswitch", switched.clone()),
            ],
        )
        .await;
        // Bringing the space back here fails once the DID is restored: the
        // delegation can't be dropped.
        crate::db::query("ALTER TABLE happyview_space_delegations RENAME TO held_aside")
            .execute(&state.db)
            .await
            .unwrap();
        assert!(
            control::cancel(&state, "did:plc:admin", &space, &id)
                .await
                .is_err()
        );
        let restore = updates(&plc).await;
        assert_eq!(restore.len(), 1);
        assert_eq!(
            store::get(&state, &id).await.unwrap().unwrap().state,
            store::CANCELLING
        );

        // The job stops at the mark: nothing switched or activated again.
        let step = crate::spaces::handoff::job::advance(&state, &id)
            .await
            .unwrap();
        assert_eq!(step, store::Step::Active);

        // The directory now has the restoring operation.
        Mock::given(method("GET"))
            .and(path(format!("/{}/log/audit", space.did)))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!([
                { "did": space.did, "cid": "bafyreigenesis", "nullified": false, "createdAt": "2026-12-01T00:00:00.000Z", "operation": genesis },
                { "did": space.did, "cid": "bafyreiswitch", "nullified": false, "createdAt": "2026-12-01T00:00:01.000Z", "operation": switched },
                { "did": space.did, "cid": "bafyreirestore", "nullified": false, "createdAt": "2026-12-01T00:00:02.000Z", "operation": restore[0] },
            ])))
            .with_priority(1)
            .mount(&plc)
            .await;
        crate::db::query("ALTER TABLE held_aside RENAME TO happyview_space_delegations")
            .execute(&state.db)
            .await
            .unwrap();
        control::cancel(&state, "did:plc:admin", &space, &id)
            .await
            .unwrap();
        assert_eq!(updates(&plc).await.len(), 1, "nothing signed again");
        assert_eq!(hosting_of(&state, &space).await, Hosting::Hosted);
        assert_eq!(
            store::get(&state, &id).await.unwrap().unwrap().state,
            store::CANCELLED
        );
    }

    /// Only an active hand-off can be cancelled.
    #[tokio::test]
    async fn an_ended_hand_off_cant_be_cancelled() {
        let (state, plc, space, id, genesis) = handed(Hosting::HandingOff).await;
        log_is(&plc, &space.did, vec![("bafyreigenesis", genesis)]).await;
        store::finish(&state, &id, store::FAILED, Some("x"))
            .await
            .unwrap();
        assert!(
            control::cancel(&state, "did:plc:admin", &space, &id)
                .await
                .is_err()
        );
    }
}

/// Write access taken from a member of a space that isn't hosted here: while
/// it hands off, the change is refused; once delegated, the change commits
/// and the writer is queued for the new host to drop.
mod write_loss {
    use super::*;
    use crate::spaces::service::{self, MemberEntry};
    use crate::spaces::types::{MemberAccess, SpaceMember};

    const ADMIN: &str = "did:plc:creator";

    fn uri(space: &Space) -> String {
        crate::spaces::handoff::job::space_ref(space)
    }

    /// The fixture space with `MEMBER` a writer, then put in `hosting`.
    async fn with_writer(hosting: Hosting) -> (AppState, Space) {
        let (state, space) = space_in(Hosting::Hosted).await;
        crate::spaces::db::add_member(
            &state.db,
            state.db_backend,
            &SpaceMember {
                id: uuid::Uuid::new_v4().to_string(),
                space_id: space.id.clone(),
                did: MEMBER.into(),
                access: MemberAccess::WRITE,
                is_delegation: false,
                granted_by: Some(ADMIN.into()),
                created_at: crate::db::now_rfc3339(),
            },
        )
        .await
        .unwrap();
        set_hosting(&state, hosting).await;
        (state, space)
    }

    async fn queued(state: &AppState, space: &Space) -> Vec<String> {
        crate::db::query_as::<(String,)>(
            "SELECT did FROM happyview_space_writer_revocations WHERE space_id = ?",
        )
        .bind(&space.id)
        .fetch_all(&state.db)
        .await
        .unwrap()
        .into_iter()
        .map(|(d,)| d)
        .collect()
    }

    async fn access(state: &AppState, space: &Space) -> Option<MemberAccess> {
        crate::spaces::db::get_member(&state.db, state.db_backend, &space.id, MEMBER)
            .await
            .unwrap()
            .map(|m| m.access)
    }

    fn moving(e: &crate::error::AppError) -> bool {
        matches!(
            e,
            crate::error::AppError::XrpcError {
                code: "SpaceMoving",
                ..
            }
        )
    }

    #[tokio::test]
    async fn put_member_dropping_write() {
        let (state, space) = with_writer(Hosting::HandingOff).await;
        let e = service::put_member(
            &state,
            ADMIN,
            &uri(&space),
            MEMBER,
            Some(MemberAccess::READ),
            None,
        )
        .await
        .unwrap_err();
        assert!(moving(&e), "{e:?}");
        assert!(access(&state, &space).await.unwrap().write);

        set_hosting(&state, Hosting::Delegated).await;
        service::put_member(
            &state,
            ADMIN,
            &uri(&space),
            MEMBER,
            Some(MemberAccess::READ),
            None,
        )
        .await
        .unwrap();
        assert!(!access(&state, &space).await.unwrap().write);
        assert_eq!(queued(&state, &space).await, vec![MEMBER]);
    }

    #[tokio::test]
    async fn put_members_dropping_write() {
        let (state, space) = with_writer(Hosting::HandingOff).await;
        let entry = || {
            vec![MemberEntry {
                did: MEMBER.into(),
                read: true,
                write: false,
            }]
        };
        let e = service::put_members(&state, ADMIN, &space, entry())
            .await
            .unwrap_err();
        assert!(moving(&e), "{e:?}");
        assert!(access(&state, &space).await.unwrap().write);

        set_hosting(&state, Hosting::Delegated).await;
        service::put_members(&state, ADMIN, &space, entry())
            .await
            .unwrap();
        assert_eq!(queued(&state, &space).await, vec![MEMBER]);
    }

    #[tokio::test]
    async fn remove_member() {
        let (state, space) = with_writer(Hosting::HandingOff).await;
        let e = service::remove_member(&state, ADMIN, &uri(&space), MEMBER)
            .await
            .unwrap_err();
        assert!(moving(&e), "{e:?}");
        assert!(access(&state, &space).await.is_some());

        set_hosting(&state, Hosting::Delegated).await;
        service::remove_member(&state, ADMIN, &uri(&space), MEMBER)
            .await
            .unwrap();
        assert!(access(&state, &space).await.is_none());
        assert_eq!(queued(&state, &space).await, vec![MEMBER]);
    }

    #[tokio::test]
    async fn remove_members() {
        let (state, space) = with_writer(Hosting::HandingOff).await;
        let e = service::remove_members(&state, &space, vec![MEMBER.into()])
            .await
            .unwrap_err();
        assert!(moving(&e), "{e:?}");

        set_hosting(&state, Hosting::Delegated).await;
        service::remove_members(&state, &space, vec![MEMBER.into()])
            .await
            .unwrap();
        assert_eq!(queued(&state, &space).await, vec![MEMBER]);
    }

    /// A change that takes no write access goes through while handing off.
    #[tokio::test]
    async fn a_change_that_keeps_every_writer_goes_through() {
        let (state, space) = with_writer(Hosting::HandingOff).await;
        service::add_member(
            &state,
            ADMIN,
            &uri(&space),
            "did:plc:newcomer",
            Some(MemberAccess::WRITE),
            None,
        )
        .await
        .unwrap();
        service::put_member(
            &state,
            ADMIN,
            &uri(&space),
            MEMBER,
            Some(MemberAccess::WRITE),
            None,
        )
        .await
        .unwrap();
        assert!(queued(&state, &space).await.is_empty());
    }

    /// A member who writes to the space through another space's member list
    /// loses write when that list drops them: the change to the other space,
    /// hosted here, is refused while this one hands off.
    #[tokio::test]
    async fn a_nested_member_dropped_from_the_space_it_comes_through() {
        let (state, moving_space) = space_in(Hosting::HandingOff).await;
        let now = crate::db::now_rfc3339();
        let inner = Space {
            id: uuid::Uuid::new_v4().to_string(),
            did: ADMIN.into(),
            authority_did: ADMIN.into(),
            skey: "inner".into(),
            config: SpaceConfig::default(),
            created_at: now.clone(),
            updated_at: now.clone(),
            ..moving_space.clone()
        };
        crate::spaces::db::create_space(&state.db, state.db_backend, &inner)
            .await
            .unwrap();
        let member = |space_id: &str, did: String, access, is_delegation| SpaceMember {
            id: uuid::Uuid::new_v4().to_string(),
            space_id: space_id.to_string(),
            did,
            access,
            is_delegation,
            granted_by: Some(ADMIN.into()),
            created_at: now.clone(),
        };
        crate::spaces::db::add_member(
            &state.db,
            state.db_backend,
            &member(&inner.id, MEMBER.into(), MemberAccess::WRITE, false),
        )
        .await
        .unwrap();
        crate::spaces::db::upsert_member(
            &state.db,
            state.db_backend,
            &member(&moving_space.id, uri(&inner), MemberAccess::WRITE, true),
            crate::spaces::db::DelegationConsent::Granted(&inner.id),
        )
        .await
        .unwrap();
        let e = service::remove_member(&state, ADMIN, &uri(&inner), MEMBER)
            .await
            .unwrap_err();
        assert!(moving(&e), "{e:?}");

        set_hosting(&state, Hosting::Delegated).await;
        service::remove_member(&state, ADMIN, &uri(&inner), MEMBER)
            .await
            .unwrap();
        assert_eq!(queued(&state, &moving_space).await, vec![MEMBER]);
    }

    /// A space moving or moved elsewhere isn't deleted here.
    #[tokio::test]
    async fn deleting_a_space_not_hosted_here_is_refused() {
        for hosting in [Hosting::HandingOff, Hosting::Delegated] {
            let (state, space) = with_writer(hosting).await;
            assert!(
                service::delete_space(&state, ADMIN, &uri(&space))
                    .await
                    .is_err()
            );
            assert!(
                crate::spaces::db::get_space(&state.db, state.db_backend, &space.id)
                    .await
                    .unwrap()
                    .is_some()
            );
        }
    }
}

/// No write lands here for a space moving or moved to another host, whoever
/// asks for it.
#[tokio::test]
async fn a_write_to_a_space_not_hosted_here_is_refused_in_its_transaction() {
    for (hosting, code) in [
        (Hosting::HandingOff, "SpaceMoving"),
        (Hosting::Delegated, "SpaceMoved"),
    ] {
        let (state, space) = space_in(hosting).await;
        let mut conn = state.db.acquire().await.unwrap();
        let e = crate::spaces::service::ensure_still_hosted_here(
            &mut conn,
            state.db_backend,
            &space.id,
            DID,
        )
        .await
        .unwrap_err();
        assert!(
            matches!(&e, crate::error::AppError::XrpcError { code: c, .. } if *c == code),
            "{e:?}"
        );
    }
    let (state, space) = space_in(Hosting::Hosted).await;
    let mut conn = state.db.acquire().await.unwrap();
    crate::spaces::service::ensure_still_hosted_here(&mut conn, state.db_backend, &space.id, DID)
        .await
        .unwrap();
}

/// A space handed to another PDS is read with the credential its new host
/// gave this instance, which never writes.
#[tokio::test]
async fn a_delegated_space_is_read_with_the_sync_credential() {
    use crate::spaces::handoff::store;
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};
    let (mut state, space) = space_in(Hosting::Delegated).await;
    let plc = MockServer::start().await;
    state.config.plc_url = plc.uri();
    Mock::given(method("GET"))
        .and(path(format!("/{MEMBER}")))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "id": MEMBER,
            "service": [{
                "id": "#atproto_pds",
                "type": "AtprotoPersonalDataServer",
                "serviceEndpoint": "https://member-pds.example/",
            }],
        })))
        .mount(&plc)
        .await;
    let id = store::insert(
        &state,
        &store::NewHandoff {
            space_id: &space.id,
            did: DID,
            target_pds: "https://pds.example",
            target_did: "did:web:pds.example",
            handle: "space-x.pds.example",
            password: "pw",
            email: None,
            invite_code: None,
            legacy_entries: "repoint",
            started_by: "did:plc:admin",
        },
    )
    .await
    .unwrap();
    let key = crate::spaces::authority::random_key().unwrap();
    store::store_sync_credential(&state, &id, "credential", &key, None)
        .await
        .unwrap();
    let found = crate::spaces::repo_access::readers(&state, &space, MEMBER).await;
    assert_eq!(
        found.first().map(|a| a.kind()),
        Some("syncer-credential"),
        "{found:?}"
    );
    assert_eq!(found[0].pds(), "https://member-pds.example");
    let e = found[0]
        .post_json(
            &state,
            MEMBER,
            "com.atproto.space.createRecord",
            &serde_json::json!({}),
        )
        .await
        .unwrap_err();
    assert!(matches!(e, crate::error::AppError::Forbidden(_)), "{e:?}");

    // A space hosted here never gets one.
    set_hosting(&state, Hosting::Hosted).await;
    let found = crate::spaces::repo_access::readers(&state, &space, MEMBER).await;
    assert!(found.iter().all(|a| a.kind() != "syncer-credential"));
}

mod syncer_pass {
    use super::*;
    use crate::spaces::handoff::{store, syncer};
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    const GONE: &str = "did:plc:gonewriter";
    const FAILS: &str = "did:plc:failingwriter";

    /// A delegated space whose new host is `host`, with a fresh sync
    /// credential and a synced writer, GONE.
    async fn delegated_to(host: &MockServer) -> (AppState, Space, String) {
        let (state, space) = space_in(Hosting::Delegated).await;
        let port = url::Url::parse(&host.uri()).unwrap().port().unwrap();
        Mock::given(method("GET"))
            .and(path("/xrpc/com.atproto.server.describeServer"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "did": format!("did:web:127.0.0.1%3a{port}"),
                "availableUserDomains": [".test"],
            })))
            .mount(host)
            .await;
        let id = store::insert(
            &state,
            &store::NewHandoff {
                space_id: &space.id,
                did: DID,
                target_pds: &host.uri(),
                target_did: &format!("did:web:127.0.0.1%3a{port}"),
                handle: "space-x.test",
                password: "pw",
                email: None,
                invite_code: None,
                legacy_entries: "repoint",
                started_by: "did:plc:admin",
            },
        )
        .await
        .unwrap();
        let key = crate::spaces::authority::random_key().unwrap();
        let later = (chrono::Utc::now() + chrono::Duration::hours(1)).to_rfc3339();
        store::store_sync_credential(&state, &id, "credential", &key, Some(&later))
            .await
            .unwrap();
        let mut conn = state.db.acquire().await.unwrap();
        crate::spaces::db::get_or_create_native_repo_state(
            &mut conn,
            state.db_backend,
            &space.id,
            GONE,
        )
        .await
        .unwrap();
        drop(conn);
        (state, space, id)
    }

    async fn lists(host: &MockServer, body: serde_json::Value, priority: u8) {
        Mock::given(method("GET"))
            .and(path("/xrpc/com.atproto.space.listWriters"))
            .respond_with(ResponseTemplate::new(200).set_body_json(body))
            .with_priority(priority)
            .mount(host)
            .await;
    }

    fn write(repo: &str, rev: &str) -> serde_json::Value {
        serde_json::json!({
            "$type": "com.atproto.space.defs#repoWrite",
            "repo": repo, "repoRev": rev, "data": { "$bytes": "AA" }, "spaceRev": rev,
        })
    }

    fn removed(repo: &str, rev: &str) -> serde_json::Value {
        serde_json::json!({ "$type": "com.atproto.space.defs#repoRemoved", "repo": repo, "spaceRev": rev })
    }

    async fn poll(state: &AppState, space: &Space, id: &str) {
        let handoff = store::get(state, id).await.unwrap().unwrap();
        syncer::poll(state, &handoff, space).await.unwrap();
    }

    /// A listing that fails stores and drops nothing. A full pass in which
    /// a repo fails still tries every entry: it drops the writer the host no
    /// longer lists, keeps the one that failed, and stores no cursor past it.
    #[tokio::test]
    async fn a_full_pass_tries_every_entry_and_drops_only_the_unlisted() {
        let host = MockServer::start().await;
        let (state, space, id) = delegated_to(&host).await;
        Mock::given(method("GET"))
            .and(path("/xrpc/com.atproto.space.listWriters"))
            .respond_with(ResponseTemplate::new(502))
            .with_priority(1)
            .up_to_n_times(1)
            .mount(&host)
            .await;
        lists(&host, serde_json::json!({ "repos": [write(FAILS, "3lzzzzzzzzz22")], "cursor": "3lzzzzzzzzz22" }), 5).await;

        let handoff = store::get(&state, &id).await.unwrap().unwrap();
        assert!(syncer::poll(&state, &handoff, &space).await.is_err());
        assert!(
            host_mode(&state, &space, GONE).await.is_some(),
            "a failed listing drops nothing"
        );

        poll(&state, &space, &id).await;
        assert!(
            host_mode(&state, &space, GONE).await.is_none(),
            "unlisted: dropped"
        );
        assert_eq!(
            host_mode(&state, &space, FAILS).await.as_deref(),
            Some("native"),
            "listed but failing: kept, as a native row"
        );
        assert_eq!(store::sync_cursor(&state, &id).await.unwrap().0, None);
    }

    /// An incremental pass keeps going past a repo it can't sync, and its
    /// cursor stops before that repo.
    #[tokio::test]
    async fn an_incremental_pass_keeps_going_past_a_failure() {
        let host = MockServer::start().await;
        let (state, space, id) = delegated_to(&host).await;
        store::set_sync_cursor(&state, &id, Some("3lzzzzzzzzz20"))
            .await
            .unwrap();
        lists(
            &host,
            serde_json::json!({ "repos": [
                removed("did:plc:earlier", "3lzzzzzzzzz21"),
                write(FAILS, "3lzzzzzzzzz22"),
                removed(GONE, "3lzzzzzzzzz23"),
            ] }),
            5,
        )
        .await;
        poll(&state, &space, &id).await;
        assert!(
            host_mode(&state, &space, GONE).await.is_none(),
            "handled past the failure"
        );
        assert_eq!(
            store::sync_cursor(&state, &id).await.unwrap().0.as_deref(),
            Some("3lzzzzzzzzz21"),
            "held before the failure"
        );
    }

    /// A space brought back here mid-pass gains no row hosted here.
    #[tokio::test]
    async fn a_pass_over_a_space_brought_back_syncs_nothing() {
        let host = MockServer::start().await;
        let (state, space, id) = delegated_to(&host).await;
        lists(
            &host,
            serde_json::json!({ "repos": [write(MEMBER, "3lzzzzzzzzz22")] }),
            5,
        )
        .await;
        set_hosting(&state, Hosting::Hosted).await;
        poll(&state, &space, &id).await;
        assert!(host_mode(&state, &space, MEMBER).await.is_none());
    }
}
