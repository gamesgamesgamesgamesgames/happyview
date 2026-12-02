//! A hand-off run end to end against a fake PDS and directory: the job's
//! steps and their resumes, its refusals, the background pass, and the admin
//! routes' gates.

use axum::body::Body;
use axum::http::{Request, StatusCode};
use tower::ServiceExt;
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

use crate::AppState;
use crate::admin::permissions::Permission;
use crate::spaces::authority::Hosting;
use crate::spaces::handoff::{control, job, store, watch};
use crate::spaces::types::{AppAccess, MemberAccess, Policy, Space, SpaceMember};

const ADMIN: &str = "did:plc:flowadmin";
const MEMBER: &str = "did:plc:flowmember";

/// How the fake PDS behaves.
#[derive(Clone, Copy, Default)]
struct Pds {
    /// The account already exists: the first createSession succeeds.
    account_exists: bool,
    /// The space already exists there, with some other policy.
    space_exists: bool,
    /// createAccount is refused for good.
    refuses_account: bool,
    /// The PDS offers no space migration (no exportSpaceMeta).
    no_import: bool,
    /// An invite code is required.
    invite_required: bool,
    /// authorizeSpaceSync refuses the app; the space's account gets one.
    app_sync_refused: bool,
    /// authorizeSpaceSync refuses everyone.
    sync_refused: bool,
    /// removeWriter answers with this status.
    remove_writer: Option<u16>,
    /// activateAccount says the account is already active.
    already_active: bool,
    /// The PDS still serves the spaces methods from before the Oct 29 text.
    legacy_spaces: bool,
}

struct World {
    state: AppState,
    plc: MockServer,
    pds: MockServer,
    space: Space,
}

fn ok(body: serde_json::Value) -> ResponseTemplate {
    ResponseTemplate::new(200).set_body_json(body)
}

fn refused(status: u16, error: &str) -> ResponseTemplate {
    ResponseTemplate::new(status)
        .set_body_json(serde_json::json!({ "error": error, "message": error }))
}

async fn on(server: &MockServer, verb: &str, nsid: &str, answer: ResponseTemplate) {
    Mock::given(method(verb))
        .and(path(format!("/xrpc/{nsid}")))
        .respond_with(answer)
        .mount(server)
        .await;
}

/// `answer`, ahead of anything mounted for `nsid`, for the first call only.
async fn first(server: &MockServer, verb: &str, nsid: &str, answer: ResponseTemplate) {
    Mock::given(method(verb))
        .and(path(format!("/xrpc/{nsid}")))
        .respond_with(answer)
        .with_priority(1)
        .up_to_n_times(1)
        .mount(server)
        .await;
}

async fn fake_pds(behaviour: Pds) -> MockServer {
    let pds = MockServer::start().await;
    let port = url::Url::parse(&pds.uri()).unwrap().port().unwrap();
    on(
        &pds,
        "GET",
        "com.atproto.server.describeServer",
        ok(serde_json::json!({
            "did": format!("did:web:127.0.0.1%3a{port}"),
            "availableUserDomains": [".test"],
            "inviteCodeRequired": behaviour.invite_required,
        })),
    )
    .await;
    let session = serde_json::json!({ "accessJwt": "access", "refreshJwt": "refresh" });
    if !behaviour.account_exists {
        first(
            &pds,
            "POST",
            "com.atproto.server.createSession",
            refused(401, "AuthenticationRequired"),
        )
        .await;
    }
    on(
        &pds,
        "POST",
        "com.atproto.server.createSession",
        ok(session.clone()),
    )
    .await;
    on(
        &pds,
        "POST",
        "com.atproto.server.createAccount",
        if behaviour.refuses_account {
            refused(400, "InvalidHandle")
        } else {
            ok(session)
        },
    )
    .await;
    if behaviour.no_import {
        on(
            &pds,
            "GET",
            "com.atproto.space.exportSpaceMeta",
            refused(
                400,
                "No service configured for com.atproto.space.exportSpaceMeta",
            ),
        )
        .await;
    } else {
        on(
            &pds,
            "GET",
            "com.atproto.space.exportSpaceMeta",
            refused(400, "InvalidRequest"),
        )
        .await;
    }
    on(
        &pds,
        "POST",
        "com.atproto.space.importSpaceMeta",
        ok(serde_json::json!({})),
    )
    .await;
    if behaviour.space_exists {
        on(
            &pds,
            "GET",
            "com.atproto.space.getSpace",
            ok(serde_json::json!({ "policy": { "$type": "com.atproto.memberspace.policy" } })),
        )
        .await;
    } else {
        on(
            &pds,
            "GET",
            "com.atproto.space.getSpace",
            refused(400, "SpaceNotFound"),
        )
        .await;
    }
    on(
        &pds,
        "POST",
        "com.atproto.space.updateSpace",
        ok(serde_json::json!({})),
    )
    .await;
    on(
        &pds,
        "GET",
        "com.atproto.identity.getRecommendedDidCredentials",
        ok(serde_json::json!({
            "rotationKeys": [happyview_plc::private_key_to_did_key(&[7u8; 32]).unwrap()],
            "verificationMethods": {
                "atproto": happyview_plc::private_key_to_did_key(&[8u8; 32]).unwrap(),
                "atproto_kem": happyview_plc::private_key_to_did_key(&[9u8; 32]).unwrap(),
            },
            "services": { "atproto_pds": { "type": "AtprotoPersonalDataServer", "endpoint": pds.uri() } },
            "alsoKnownAs": ["at://space-x.test"],
        })),
    )
    .await;
    on(
        &pds,
        "POST",
        "com.atproto.server.deactivateAccount",
        ok(serde_json::json!({})),
    )
    .await;
    on(
        &pds,
        "POST",
        "com.atproto.server.activateAccount",
        if behaviour.already_active {
            refused(400, "the account is already active")
        } else {
            ResponseTemplate::new(200)
        },
    )
    .await;
    on(
        &pds,
        "POST",
        "com.atproto.space.removeWriter",
        match behaviour.remove_writer {
            None => ok(serde_json::json!({})),
            Some(404) => refused(400, "NotFound"),
            Some(status) => refused(status, "InternalServerError"),
        },
    )
    .await;
    on(
        &pds,
        "GET",
        "com.atproto.space.getDelegationToken",
        ok(serde_json::json!({ "token": "a-delegation-token" })),
    )
    .await;
    if behaviour.app_sync_refused {
        first(
            &pds,
            "POST",
            "com.atproto.space.authorizeSpaceSync",
            refused(403, "Forbidden"),
        )
        .await;
    }
    if behaviour.sync_refused {
        Mock::given(method("POST"))
            .and(path("/xrpc/com.atproto.space.authorizeSpaceSync"))
            .respond_with(refused(403, "Forbidden"))
            .with_priority(2)
            .mount(&pds)
            .await;
    }
    on(
        &pds,
        "POST",
        "com.atproto.space.authorizeSpaceSync",
        ok(serde_json::json!({
            "credential": "a-credential",
            "expiresAt": (chrono::Utc::now() + chrono::Duration::hours(1)).to_rfc3339(),
        })),
    )
    .await;
    on(
        &pds,
        "GET",
        "com.atproto.space.listWriters",
        ok(serde_json::json!({ "repos": [] })),
    )
    .await;
    if behaviour.legacy_spaces {
        on(
            &pds,
            "GET",
            "com.atproto.simplespace.getSpace",
            refused(400, "InvalidRequest"),
        )
        .await;
    }
    pds
}

async fn world(behaviour: Pds) -> World {
    let mut state = crate::test_support::test_state_with_pool(
        crate::test_support::migrated_memory_pool().await,
    );
    let plc = MockServer::start().await;
    state.config.plc_url = plc.uri();
    state.config.public_url = "https://hv.example".into();
    state.config.session_secret = "a-session-secret-long-enough-for-cookie-auth-0123456789".into();
    state.config.space_handoff_mailbox = Some("ops@hv.example".into());
    crate::test_support::provision_space_signing_key(&state).await;
    crate::oauth::client_keys::ensure_instance_key(
        &state.db,
        state.db_backend,
        state.config.keyring().as_ref(),
    )
    .await
    .unwrap();
    {
        use base64::Engine;
        let sealed = crate::plugin::encryption::encrypt(
            &crate::test_support::TEST_ENCRYPTION_KEY,
            &[0x33u8; 32],
        )
        .unwrap();
        crate::service_identity::upsert_identity(
            &state.db,
            state.db_backend,
            &crate::service_identity::IdentityMode::DidPlc,
            Some("did:plc:happyviewflowaaaaaaaaaa"),
            Some(&base64::engine::general_purpose::STANDARD.encode(sealed)),
            None,
            None,
        )
        .await
        .unwrap();
    }
    Mock::given(method("POST"))
        .respond_with(ResponseTemplate::new(200))
        .mount(&plc)
        .await;
    let skey = uuid::Uuid::new_v4().simple().to_string();
    let did = crate::spaces::authority::create(&state, ADMIN, "com.example.forum", &skey, None)
        .await
        .unwrap();
    let genesis: serde_json::Value = plc.received_requests().await.unwrap()[0]
        .body_json()
        .unwrap();
    Mock::given(method("GET"))
        .and(path(format!("/{did}/log/audit")))
        .respond_with(ok(serde_json::json!([{
            "did": did, "cid": "bafyreigenesis", "nullified": false,
            "createdAt": "2026-12-01T00:00:00.000Z", "operation": genesis,
        }])))
        .with_priority(5)
        .mount(&plc)
        .await;
    let now = crate::db::now_rfc3339();
    let space = Space {
        id: uuid::Uuid::new_v4().to_string(),
        did: did.clone(),
        authority_did: did,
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
        updated_at: now,
    };
    crate::spaces::db::create_space(&state.db, state.db_backend, &space)
        .await
        .unwrap();
    let pds = fake_pds(behaviour).await;
    World {
        state,
        plc,
        pds,
        space,
    }
}

impl World {
    fn request(&self) -> control::StartRequest {
        control::StartRequest {
            target_pds: self.pds.uri(),
            invite_code: None,
            confirm_did: Some(self.space.did.clone()),
            confirm_drop_published_members: false,
            confirm_new_members_need_spaces_pds: true,
        }
    }

    async fn start(&self) -> String {
        let req = self.request();
        let checked = control::check_start(&self.state, &self.space, &req)
            .await
            .unwrap();
        control::start(&self.state, ADMIN, &self.space, &req, checked)
            .await
            .unwrap()
    }

    /// Run the hand-off's job once, as the worker does.
    async fn run(&self) -> crate::jobs::native::NativeOutcome {
        let (job_id,): (String,) = crate::db::query_as(
            "SELECT id FROM happyview_jobs WHERE job_type = ? ORDER BY created_at DESC LIMIT 1",
        )
        .bind(job::JOB_TYPE)
        .fetch_one(&self.state.db)
        .await
        .unwrap();
        let job = crate::jobs::db::get_job(&self.state, &job_id)
            .await
            .unwrap()
            .unwrap();
        job::run(&self.state, &job).await
    }

    async fn hosting(&self) -> Hosting {
        crate::spaces::authority::space_hosting(&self.state.db, self.state.db_backend, &self.space)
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

    async fn plc_updates(&self) -> Vec<serde_json::Value> {
        self.plc
            .received_requests()
            .await
            .unwrap()
            .into_iter()
            .filter(|r| r.method.as_str() == "POST")
            .map(|r| r.body_json::<serde_json::Value>().unwrap())
            .filter(|op| !op["prev"].is_null())
            .collect()
    }
}

#[tokio::test]
async fn a_hand_off_runs_to_the_end_and_comes_back() {
    let w = world(Pds::default()).await;
    let id = w.start().await;
    assert!(matches!(
        w.run().await,
        crate::jobs::native::NativeOutcome::Completed(_)
    ));
    let h = store::get(&w.state, &id).await.unwrap().unwrap();
    assert_eq!(
        (h.step.as_str(), h.state.as_str()),
        ("done", store::COMPLETED)
    );
    assert!(h.plc_op_id.is_some());
    assert_eq!(w.hosting().await, Hosting::Delegated);
    assert_eq!(w.calls("com.atproto.server.createAccount").await, 1);
    assert_eq!(
        w.calls("com.atproto.space.importSpaceMeta").await,
        1,
        "the probe reads; only the import writes"
    );
    assert_eq!(w.calls("com.atproto.server.activateAccount").await, 1);
    let ops = w.plc_updates().await;
    assert_eq!(ops.len(), 1);
    assert_eq!(ops[0]["services"]["atproto_pds"]["endpoint"], w.pds.uri());
    let delegation =
        crate::spaces::managing_app::delegation(&w.state.db, w.state.db_backend, &w.space.id)
            .await
            .unwrap()
            .unwrap();
    assert_eq!(
        delegation.client_id.as_deref(),
        Some("https://hv.example/oauth-client-metadata.json")
    );
    assert!(
        store::sync_credential(&w.state, &w.space.id)
            .await
            .unwrap()
            .is_some()
    );

    // A second run of a finished hand-off does nothing.
    assert!(matches!(
        w.run().await,
        crate::jobs::native::NativeOutcome::Completed(_)
    ));
    assert_eq!(w.calls("com.atproto.server.createAccount").await, 1);

    // The background pass: the directory (unchanged in this fake) doesn't
    // point at the new host, which raises an alert; the writer set is read.
    crate::db::query(
        "INSERT INTO happyview_space_writer_revocations (space_id, did, created_at) VALUES (?, ?, ?)",
    )
    .bind(&w.space.id)
    .bind(MEMBER)
    .bind(crate::db::now_rfc3339())
    .execute(&w.state.db)
    .await
    .unwrap();
    watch::pass(&w.state).await;
    assert_eq!(w.calls("com.atproto.space.removeWriter").await, 1);
    assert!(w.calls("com.atproto.space.listWriters").await >= 1);
    let (alerts,): (i64,) =
        crate::db::query_as("SELECT COUNT(*) FROM happyview_event_logs WHERE event_type = ?")
            .bind(super::EVENT_ALERT)
            .fetch_one(&w.state.db)
            .await
            .unwrap();
    assert_eq!(alerts, 1);
    // Not due again for five minutes.
    watch::pass(&w.state).await;
    let (alerts,): (i64,) =
        crate::db::query_as("SELECT COUNT(*) FROM happyview_event_logs WHERE event_type = ?")
            .bind(super::EVENT_ALERT)
            .fetch_one(&w.state.db)
            .await
            .unwrap();
    assert_eq!(alerts, 1);

    // The fake directory still points here, so nothing is signed to come
    // back; the old host's account is deactivated.
    control::undelegate(&w.state, ADMIN, &w.space)
        .await
        .unwrap();
    assert_eq!(w.hosting().await, Hosting::Hosted);
    assert_eq!(w.calls("com.atproto.server.deactivateAccount").await, 1);
    assert!(
        crate::spaces::managing_app::delegation(&w.state.db, w.state.db_backend, &w.space.id)
            .await
            .unwrap()
            .is_none()
    );
}

#[tokio::test]
async fn a_resumed_hand_off_reuses_the_account_and_updates_the_space() {
    let w = world(Pds {
        account_exists: true,
        space_exists: true,
        ..Default::default()
    })
    .await;
    w.start().await;
    w.run().await;
    assert_eq!(w.calls("com.atproto.server.createAccount").await, 0);
    assert_eq!(w.calls("com.atproto.space.updateSpace").await, 1);
    assert_eq!(
        w.calls("com.atproto.space.importSpaceMeta").await,
        0,
        "the space was there already"
    );
}

#[tokio::test]
async fn a_target_refusing_the_account_undoes_the_freeze() {
    let w = world(Pds {
        refuses_account: true,
        ..Default::default()
    })
    .await;
    let id = w.start().await;
    assert!(matches!(
        w.run().await,
        crate::jobs::native::NativeOutcome::Failed(_)
    ));
    assert_eq!(w.hosting().await, Hosting::Hosted);
    let h = store::get(&w.state, &id).await.unwrap().unwrap();
    assert_eq!(h.state, store::FAILED);
    assert!(h.error.unwrap().contains("InvalidHandle"));
}

#[tokio::test]
async fn an_unreachable_target_is_retried_with_the_space_frozen() {
    let w = world(Pds::default()).await;
    let id = w.start().await;
    crate::db::query(
        "UPDATE happyview_space_handoffs SET target_pds = 'http://127.0.0.1:1' WHERE id = ?",
    )
    .bind(&id)
    .execute(&w.state.db)
    .await
    .unwrap();
    assert!(matches!(
        w.run().await,
        crate::jobs::native::NativeOutcome::RetryAt { .. }
    ));
    let h = store::get(&w.state, &id).await.unwrap().unwrap();
    assert_eq!(h.state, store::ACTIVE);
    assert!(h.error.is_some());
}

#[tokio::test]
async fn a_target_that_names_another_did_now_is_refused() {
    let w = world(Pds::default()).await;
    let id = w.start().await;
    crate::db::query(
        "UPDATE happyview_space_handoffs SET target_did = 'did:web:someone.example' WHERE id = ?",
    )
    .bind(&id)
    .execute(&w.state.db)
    .await
    .unwrap();
    assert!(job::advance(&w.state, &id).await.is_err());
    assert_eq!(
        w.hosting().await,
        Hosting::Hosted,
        "refused before the freeze"
    );
}

#[tokio::test]
async fn a_start_checks_everything_it_can_first() {
    let w = world(Pds::default()).await;
    let refused = |req: control::StartRequest| {
        let (state, space) = (w.state.clone(), w.space.clone());
        async move { control::check_start(&state, &space, &req).await.is_err() }
    };
    let mut wrong_did = w.request();
    wrong_did.confirm_did = Some("did:plc:other".into());
    assert!(refused(wrong_did).await);
    let mut unconfirmed = w.request();
    unconfirmed.confirm_new_members_need_spaces_pds = false;
    assert!(refused(unconfirmed).await);
    let mut unreachable = w.request();
    unreachable.target_pds = "http://127.0.0.1:1".into();
    assert!(refused(unreachable).await);
    let mut not_https = w.request();
    not_https.target_pds = "http://pds.example".into();
    assert!(refused(not_https).await);

    // A space that publishes its members needs that confirmed.
    let mut publishing = w.space.clone();
    publishing
        .config
        .extra
        .insert("publishMembers".into(), serde_json::Value::Bool(true));
    assert!(
        control::check_start(&w.state, &publishing, &w.request())
            .await
            .is_err()
    );
    let mut confirmed = w.request();
    confirmed.confirm_drop_published_members = true;
    control::check_start(&w.state, &publishing, &confirmed)
        .await
        .unwrap();

    // A space not on a DID of its own.
    let mut borrowed = w.space.clone();
    borrowed.authority_did = ADMIN.into();
    assert!(
        control::check_start(&w.state, &borrowed, &w.request())
            .await
            .is_err()
    );

    // A member repo still hosted here.
    {
        let mut conn = w.state.db.acquire().await.unwrap();
        crate::spaces::db::get_or_create_repo_state(
            &mut conn,
            w.state.db_backend,
            &w.space.id,
            MEMBER,
        )
        .await
        .unwrap();
    }
    assert!(refused(w.request()).await);
}

#[tokio::test]
async fn a_start_needs_the_instance_configured_and_a_target_that_takes_spaces() {
    let mut w = world(Pds::default()).await;
    w.state.config.space_handoff_mailbox = None;
    assert!(
        control::check_start(&w.state, &w.space, &w.request())
            .await
            .is_err()
    );

    let w = world(Pds {
        no_import: true,
        ..Default::default()
    })
    .await;
    let e = control::check_start(&w.state, &w.space, &w.request())
        .await
        .unwrap_err();
    assert!(e.to_string().contains("importSpaceMeta"), "{e}");

    let w = world(Pds {
        invite_required: true,
        ..Default::default()
    })
    .await;
    assert!(
        control::check_start(&w.state, &w.space, &w.request())
            .await
            .is_err()
    );
    let mut invited = w.request();
    invited.invite_code = Some("code".into());
    control::check_start(&w.state, &w.space, &invited)
        .await
        .unwrap();
}

#[tokio::test]
async fn a_second_start_is_refused_while_one_runs() {
    let w = world(Pds::default()).await;
    w.start().await;
    assert!(
        control::check_start(&w.state, &w.space, &w.request())
            .await
            .is_err()
    );
    crate::db::query("UPDATE happyview_space_authorities SET hosting = 'handing_off'")
        .execute(&w.state.db)
        .await
        .unwrap();
    assert!(
        control::check_start(&w.state, &w.space, &w.request())
            .await
            .is_err()
    );
    crate::db::query("UPDATE happyview_space_authorities SET hosting = 'delegated'")
        .execute(&w.state.db)
        .await
        .unwrap();
    assert!(
        control::check_start(&w.state, &w.space, &w.request())
            .await
            .is_err()
    );
}

mod routes {
    use super::*;

    async fn user(state: &AppState, did: &str, permissions: &[Permission]) {
        let id = uuid::Uuid::new_v4().to_string();
        crate::db::query(
            "INSERT INTO happyview_users (id, did, is_super, created_at) VALUES (?, ?, 0, ?)",
        )
        .bind(&id)
        .bind(did)
        .bind(crate::db::now_rfc3339())
        .execute(&state.db)
        .await
        .unwrap();
        for p in permissions {
            crate::db::query(
                "INSERT INTO happyview_user_permissions (user_id, permission, granted_at) VALUES (?, ?, ?)",
            )
            .bind(&id)
            .bind(p.as_str())
            .bind(crate::db::now_rfc3339())
            .execute(&state.db)
            .await
            .unwrap();
        }
    }

    async fn routed() -> World {
        let w = world(Pds::default()).await;
        user(
            &w.state,
            ADMIN,
            &[Permission::SpacesManageIdentity, Permission::SpacesRead],
        )
        .await;
        w.state
            .domain_cache
            .insert(crate::domain::Domain {
                id: "primary".into(),
                url: "https://hv.example".into(),
                is_primary: true,
                created_at: crate::db::now_rfc3339(),
                updated_at: crate::db::now_rfc3339(),
            })
            .await;
        w
    }

    async fn cookies(w: &World, reauth: Option<&str>) -> String {
        let key = w.state.cookie_key.clone();
        let (_, session) = crate::testkit::app::admin_cookie_header(ADMIN, &key);
        let mut cookies = session.to_str().unwrap().to_string();
        if let Some(action) = reauth {
            use axum::response::IntoResponse;
            let token = crate::auth::reauth::mint(&w.state, ADMIN, action)
                .await
                .unwrap();
            let jar = axum_extra::extract::cookie::SignedCookieJar::new(key).add(
                crate::auth::reauth::cookie(token, "https://hv.example", None),
            );
            let response = jar.into_response();
            let set = response
                .headers()
                .get("set-cookie")
                .unwrap()
                .to_str()
                .unwrap();
            cookies = format!("{cookies}; {}", set.split(';').next().unwrap());
        }
        cookies
    }

    async fn call(
        w: &World,
        verb: &str,
        uri: &str,
        cookies: &str,
        body: serde_json::Value,
    ) -> (StatusCode, serde_json::Value) {
        let req = Request::builder()
            .method(verb)
            .uri(uri)
            .header("host", "hv.example")
            .header("sec-fetch-site", "same-origin")
            .header("content-type", "application/json")
            .header("cookie", cookies)
            .body(Body::from(body.to_string()))
            .unwrap();
        let resp = crate::server::router(w.state.clone())
            .oneshot(req)
            .await
            .unwrap();
        let status = resp.status();
        let bytes = axum::body::to_bytes(resp.into_body(), 1 << 20)
            .await
            .unwrap();
        (status, serde_json::from_slice(&bytes).unwrap_or_default())
    }

    async fn enable(w: &World) {
        crate::admin::settings::put_setting(
            &w.state.db,
            crate::admin::space_identity::MIGRATE_SETTING,
            "admin",
            w.state.db_backend,
        )
        .await
        .unwrap();
    }

    fn start_body(w: &World) -> serde_json::Value {
        serde_json::json!({
            "targetPds": w.pds.uri(),
            "confirmDid": w.space.did,
            "confirmNewMembersNeedSpacesPds": true,
        })
    }

    #[tokio::test]
    async fn the_routes_start_report_and_cancel_a_hand_off() {
        let w = routed().await;
        let uri = format!("/admin/spaces/{}/handoff", w.space.id);
        let plain = cookies(&w, None).await;

        // Off until a super admin turns it on.
        let (status, _) = call(&w, "POST", &uri, &plain, start_body(&w)).await;
        assert_eq!(status, StatusCode::FORBIDDEN);
        enable(&w).await;

        // Without a reauth token, the dashboard is asked for one.
        let (status, _) = call(&w, "POST", &uri, &plain, start_body(&w)).await;
        assert_ne!(status, StatusCode::ACCEPTED);

        let action = crate::admin::space_identity::action("handoff", &w.space.id);
        let (status, body) = call(
            &w,
            "POST",
            &uri,
            &cookies(&w, Some(&action)).await,
            start_body(&w),
        )
        .await;
        assert_eq!(status, StatusCode::ACCEPTED, "{body}");
        let id = body["id"].as_str().unwrap().to_string();

        let (status, body) = call(&w, "GET", &uri, &plain, serde_json::json!({})).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body["hosting"], "hosted");
        assert_eq!(body["handoff"]["id"], id);

        // Undelegate is refused: the space is still hosted here.
        let undelegate = format!("/admin/spaces/{}/undelegate", w.space.id);
        let (status, _) = call(
            &w,
            "POST",
            &undelegate,
            &plain,
            serde_json::json!({ "confirmDid": w.space.did }),
        )
        .await;
        assert_eq!(status, StatusCode::CONFLICT);

        let cancel = format!("/admin/spaces/{}/handoff/{id}/cancel", w.space.id);
        let (status, _) = call(
            &w,
            "POST",
            &cancel,
            &plain,
            serde_json::json!({ "confirmDid": "did:plc:wrong" }),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        let cancel_action = crate::admin::space_identity::action("handoff-cancel", &id);
        let (status, body) = call(
            &w,
            "POST",
            &cancel,
            &cookies(&w, Some(&cancel_action)).await,
            serde_json::json!({ "confirmDid": w.space.did }),
        )
        .await;
        assert_eq!(status, StatusCode::NO_CONTENT, "{body}");
        assert_eq!(
            store::get(&w.state, &id).await.unwrap().unwrap().state,
            store::CANCELLED
        );
        // An ended hand-off can't be cancelled again.
        let (status, _) = call(
            &w,
            "POST",
            &cancel,
            &cookies(&w, Some(&cancel_action)).await,
            serde_json::json!({ "confirmDid": w.space.did }),
        )
        .await;
        assert_eq!(status, StatusCode::CONFLICT);
    }

    #[tokio::test]
    async fn undelegate_through_the_route() {
        let w = routed().await;
        enable(&w).await;
        w.start().await;
        w.run().await;
        assert_eq!(w.hosting().await, Hosting::Delegated);
        let uri = format!("/admin/spaces/{}/undelegate", w.space.id);
        let action = crate::admin::space_identity::action("undelegate", &w.space.id);
        let (status, body) = call(
            &w,
            "POST",
            &uri,
            &cookies(&w, Some(&action)).await,
            serde_json::json!({ "confirmDid": w.space.did }),
        )
        .await;
        assert_eq!(status, StatusCode::NO_CONTENT, "{body}");
        assert_eq!(w.hosting().await, Hosting::Hosted);
    }

    #[tokio::test]
    async fn a_busy_space_answers_try_again() {
        let w = routed().await;
        enable(&w).await;
        let id = w.start().await;
        let _held = control::lock(&w.space.id).await;
        let cancel = format!("/admin/spaces/{}/handoff/{id}/cancel", w.space.id);
        let cancel_action = crate::admin::space_identity::action("handoff-cancel", &id);
        let (status, _) = call(
            &w,
            "POST",
            &cancel,
            &cookies(&w, Some(&cancel_action)).await,
            serde_json::json!({ "confirmDid": w.space.did }),
        )
        .await;
        assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
    }
}

/// The member-change hook while delegated, through to the new host.
#[tokio::test]
async fn write_access_taken_after_the_move_reaches_the_new_host() {
    let w = world(Pds::default()).await;
    crate::spaces::db::add_member(
        &w.state.db,
        w.state.db_backend,
        &SpaceMember {
            id: uuid::Uuid::new_v4().to_string(),
            space_id: w.space.id.clone(),
            did: MEMBER.into(),
            access: MemberAccess::WRITE,
            is_delegation: false,
            granted_by: Some(ADMIN.into()),
            created_at: crate::db::now_rfc3339(),
        },
    )
    .await
    .unwrap();
    w.start().await;
    w.run().await;
    crate::spaces::service::remove_member(&w.state, ADMIN, &job::space_ref(&w.space), MEMBER)
        .await
        .unwrap();
    crate::spaces::handoff::writers::drain(&w.state).await;
    assert_eq!(w.calls("com.atproto.space.removeWriter").await, 1);
}

#[tokio::test]
async fn the_space_account_gets_the_credential_when_the_app_cant() {
    let w = world(Pds {
        app_sync_refused: true,
        already_active: true,
        ..Default::default()
    })
    .await;
    let id = w.start().await;
    w.run().await;
    assert_eq!(
        store::get(&w.state, &id).await.unwrap().unwrap().step,
        "done"
    );
    assert_eq!(w.calls("com.atproto.space.getDelegationToken").await, 1);
    let sent: Vec<serde_json::Value> = w
        .pds
        .received_requests()
        .await
        .unwrap()
        .into_iter()
        .filter(|r| r.url.path() == "/xrpc/com.atproto.space.authorizeSpaceSync")
        .map(|r| r.body_json().unwrap())
        .collect();
    assert!(sent[0]["clientAttestation"].is_string());
    assert_eq!(sent[1]["delegationToken"], "a-delegation-token");
}

#[tokio::test]
async fn a_host_that_gives_no_credential_leaves_the_move_in_place_and_alerts() {
    let w = world(Pds {
        sync_refused: true,
        ..Default::default()
    })
    .await;
    let id = w.start().await;
    assert!(matches!(
        w.run().await,
        crate::jobs::native::NativeOutcome::RetryAt { .. }
    ));
    let h = store::get(&w.state, &id).await.unwrap().unwrap();
    assert_eq!(
        (h.step.as_str(), h.state.as_str()),
        ("active", store::ACTIVE)
    );
    assert_eq!(w.hosting().await, Hosting::Delegated);
    let (alerts,): (i64,) =
        crate::db::query_as("SELECT COUNT(*) FROM happyview_event_logs WHERE event_type = ?")
            .bind(super::EVENT_ALERT)
            .fetch_one(&w.state.db)
            .await
            .unwrap();
    assert_eq!(alerts, 1);
}

/// A run that finds the operation already in the directory, published by
/// an earlier run, records it as its own and only switches locally.
#[tokio::test]
async fn a_run_after_a_lost_answer_records_the_published_operation() {
    let w = world(Pds {
        account_exists: true,
        ..Default::default()
    })
    .await;
    let id = w.start().await;
    store::set_step(&w.state, &id, store::Step::Meta)
        .await
        .unwrap();
    crate::db::query("UPDATE happyview_space_authorities SET hosting = 'handing_off'")
        .execute(&w.state.db)
        .await
        .unwrap();
    let genesis: serde_json::Value = w.plc.received_requests().await.unwrap()[0]
        .body_json()
        .unwrap();
    let mut switched = genesis.clone();
    switched["prev"] = "bafyreigenesis".into();
    switched["services"]["atproto_pds"]["endpoint"] = w.pds.uri().into();
    Mock::given(method("GET"))
        .and(path(format!("/{}/log/audit", w.space.did)))
        .respond_with(ok(serde_json::json!([
            { "did": w.space.did, "cid": "bafyreigenesis", "nullified": false, "createdAt": "2026-12-01T00:00:00.000Z", "operation": genesis },
            { "did": w.space.did, "cid": "bafyreiswitch", "nullified": false, "createdAt": "2026-12-01T00:00:01.000Z", "operation": switched },
        ])))
        .with_priority(1)
        .mount(&w.plc)
        .await;
    let now = crate::db::now_rfc3339();
    crate::db::query(
        "INSERT INTO happyview_space_plc_ops (id, did, prev, signed_op, summary, state, actor_did, created_at, updated_at) VALUES ('earlier', ?, 'bafyreigenesis', '{}', '{}', 'published', ?, ?, ?)",
    )
    .bind(&w.space.did)
    .bind(ADMIN)
    .bind(&now)
    .bind(&now)
    .execute(&w.state.db)
    .await
    .unwrap();
    w.run().await;
    let h = store::get(&w.state, &id).await.unwrap().unwrap();
    assert_eq!(h.plc_op_id.as_deref(), Some("earlier"));
    assert!(w.plc_updates().await.is_empty(), "nothing signed again");
    assert_eq!(w.hosting().await, Hosting::Delegated);
}

#[tokio::test]
async fn queued_removals_retry_then_alert_and_end_when_moot() {
    let w = world(Pds {
        remove_writer: Some(500),
        ..Default::default()
    })
    .await;
    w.start().await;
    w.run().await;
    let queue = |did: &'static str| {
        let state = w.state.clone();
        let space_id = w.space.id.clone();
        async move {
            crate::db::query(
                "INSERT INTO happyview_space_writer_revocations (space_id, did, created_at) VALUES (?, ?, ?)",
            )
            .bind(space_id)
            .bind(did)
            .bind(crate::db::now_rfc3339())
            .execute(&state.db)
            .await
            .unwrap();
        }
    };
    let left = || {
        let state = w.state.clone();
        async move {
            let (n,): (i64,) =
                crate::db::query_as("SELECT COUNT(*) FROM happyview_space_writer_revocations")
                    .fetch_one(&state.db)
                    .await
                    .unwrap();
            n
        }
    };
    queue(MEMBER).await;
    for _ in 0..3 {
        crate::spaces::handoff::writers::drain(&w.state).await;
    }
    assert_eq!(left().await, 1, "kept while the host refuses");
    let (alerts,): (i64,) =
        crate::db::query_as("SELECT COUNT(*) FROM happyview_event_logs WHERE event_type = ?")
            .bind(super::EVENT_ALERT)
            .fetch_one(&w.state.db)
            .await
            .unwrap();
    assert!(alerts >= 1);

    // Once the space is hosted here again, there's no host to tell.
    crate::db::query("UPDATE happyview_space_authorities SET hosting = 'hosted'")
        .execute(&w.state.db)
        .await
        .unwrap();
    crate::spaces::handoff::writers::drain(&w.state).await;
    assert_eq!(left().await, 0);
}

#[tokio::test]
async fn a_removal_the_host_has_no_writer_for_is_done() {
    let w = world(Pds {
        remove_writer: Some(404),
        ..Default::default()
    })
    .await;
    w.start().await;
    w.run().await;
    crate::db::query(
        "INSERT INTO happyview_space_writer_revocations (space_id, did, created_at) VALUES (?, ?, ?)",
    )
    .bind(&w.space.id)
    .bind(MEMBER)
    .bind(crate::db::now_rfc3339())
    .execute(&w.state.db)
    .await
    .unwrap();
    crate::spaces::handoff::writers::drain(&w.state).await;
    let (n,): (i64,) =
        crate::db::query_as("SELECT COUNT(*) FROM happyview_space_writer_revocations")
            .fetch_one(&w.state.db)
            .await
            .unwrap();
    assert_eq!(n, 0);
}

/// A credential about to run out is renewed before the writer set is read.
#[tokio::test]
async fn a_pass_renews_a_credential_about_to_expire() {
    let w = world(Pds::default()).await;
    let id = w.start().await;
    w.run().await;
    let soon = (chrono::Utc::now() + chrono::Duration::seconds(30)).to_rfc3339();
    crate::db::query("UPDATE happyview_space_handoffs SET sync_expires_at = ? WHERE id = ?")
        .bind(&soon)
        .bind(&id)
        .execute(&w.state.db)
        .await
        .unwrap();
    let before = w.calls("com.atproto.space.authorizeSpaceSync").await;
    let h = store::get(&w.state, &id).await.unwrap().unwrap();
    crate::spaces::handoff::syncer::poll(&w.state, &h, &w.space)
        .await
        .unwrap();
    assert_eq!(
        w.calls("com.atproto.space.authorizeSpaceSync").await,
        before + 1
    );
}

#[tokio::test]
async fn cancels_that_cant_decide_wait_or_refuse() {
    let w = world(Pds::default()).await;
    let id = w.start().await;
    // An operation whose answer was lost: try again later.
    let now = crate::db::now_rfc3339();
    crate::db::query(
        "INSERT INTO happyview_space_plc_ops (id, did, prev, signed_op, summary, state, actor_did, created_at, updated_at) VALUES ('lost', ?, 'bafyreigenesis', '{}', '{}', 'prepared', ?, ?, ?)",
    )
    .bind(&w.space.did)
    .bind(ADMIN)
    .bind(&now)
    .bind(&now)
    .execute(&w.state.db)
    .await
    .unwrap();
    let e = control::cancel(&w.state, ADMIN, &w.space, &id)
        .await
        .unwrap_err();
    assert!(e.to_string().contains("settled"), "{e}");
    crate::db::query("DELETE FROM happyview_space_plc_ops WHERE id = 'lost'")
        .execute(&w.state.db)
        .await
        .unwrap();

    // The DID points somewhere else entirely: not this hand-off's to undo.
    let genesis: serde_json::Value = w.plc.received_requests().await.unwrap()[0]
        .body_json()
        .unwrap();
    let mut elsewhere = genesis.clone();
    elsewhere["prev"] = "bafyreigenesis".into();
    elsewhere["services"]["atproto_pds"]["endpoint"] = "https://elsewhere.example".into();
    Mock::given(method("GET"))
        .and(path(format!("/{}/log/audit", w.space.did)))
        .respond_with(ok(serde_json::json!([
            { "did": w.space.did, "cid": "bafyreigenesis", "nullified": false, "createdAt": "2026-12-01T00:00:00.000Z", "operation": genesis },
            { "did": w.space.did, "cid": "bafyreielsewhere", "nullified": false, "createdAt": "2026-12-01T00:00:01.000Z", "operation": elsewhere },
        ])))
        .with_priority(1)
        .mount(&w.plc)
        .await;
    let e = control::cancel(&w.state, ADMIN, &w.space, &id)
        .await
        .unwrap_err();
    assert!(matches!(e, crate::error::AppError::Conflict(_)), "{e:?}");

    // Another space's hand-off, or none at all.
    let other = uuid::Uuid::new_v4().to_string();
    assert!(
        control::cancel(&w.state, ADMIN, &w.space, &other)
            .await
            .is_err()
    );
}

#[tokio::test]
async fn a_space_whose_own_repo_holds_other_records_isnt_handed_off() {
    let w = world(Pds::default()).await;
    let now = crate::db::now_rfc3339();
    crate::db::query(
        "INSERT INTO happyview_space_records (uri, space_id, author_did, collection, rkey, record, cid, indexed_at) VALUES (?, ?, ?, 'com.example.note', 'r1', '{}', 'bafyrei', ?)",
    )
    .bind(format!("at://{}/com.example.note/r1", w.space.did))
    .bind(&w.space.id)
    .bind(&w.space.did)
    .bind(&now)
    .execute(&w.state.db)
    .await
    .unwrap();
    let e = control::check_start(&w.state, &w.space, &w.request())
        .await
        .unwrap_err();
    assert!(e.to_string().contains("own repo"), "{e}");
}

#[tokio::test]
async fn a_job_without_its_hand_off_fails() {
    let w = world(Pds::default()).await;
    let id = crate::jobs::db::create_job(
        &w.state,
        job::JOB_TYPE,
        &serde_json::json!({}),
        ADMIN,
        false,
        None,
        None,
    )
    .await
    .unwrap();
    let j = crate::jobs::db::get_job(&w.state, &id)
        .await
        .unwrap()
        .unwrap();
    assert!(matches!(
        job::run(&w.state, &j).await,
        crate::jobs::native::NativeOutcome::Failed(_)
    ));
    assert!(job::advance(&w.state, "no-such-hand-off").await.is_err());
}

#[test]
fn secrets_never_print() {
    let session = super::target::Session {
        access: zeroize::Zeroizing::new("secret-access".into()),
        refresh: zeroize::Zeroizing::new("secret-refresh".into()),
    };
    assert!(!format!("{session:?}").contains("secret"));
}

/// The target decides the legacy entries: one that still serves the older
/// spaces methods gets them pointed at it; one that doesn't, none. The
/// choice is kept on the hand-off and in its audit event.
#[tokio::test]
async fn the_legacy_entries_follow_what_the_target_serves() {
    for (legacy_spaces, expected) in [(true, "repoint"), (false, "drop")] {
        let w = world(Pds {
            legacy_spaces,
            ..Default::default()
        })
        .await;
        let id = w.start().await;
        let h = store::get(&w.state, &id).await.unwrap().unwrap();
        assert_eq!(h.legacy_entries, expected);
        let (detail,): (String,) =
            crate::db::query_as("SELECT detail FROM happyview_event_logs WHERE event_type = ?")
                .bind(control::EVENT_STARTED)
                .fetch_one(&w.state.db)
                .await
                .unwrap();
        let detail: serde_json::Value = serde_json::from_str(&detail).unwrap();
        assert_eq!(detail["legacyEntries"], expected);

        w.run().await;
        let op = w.plc_updates().await.remove(0);
        let methods = &op["verificationMethods"];
        let services = &op["services"];
        if legacy_spaces {
            assert_eq!(methods["atproto_space"], methods["atproto"]);
            assert_eq!(services["atproto_space_host"]["endpoint"], w.pds.uri());
        } else {
            assert!(methods.get("atproto_space").is_none(), "{op}");
            assert!(services.get("atproto_space_host").is_none(), "{op}");
        }
    }
}
