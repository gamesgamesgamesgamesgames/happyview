//! The routes' gates, end to end through the router: who may act, what each
//! refusal costs, and when the reauth token is spent.

use super::*;
use axum::body::Body;
use axum::http::Request;
use sha2::{Digest, Sha256};
use tower::ServiceExt;
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

const API_KEY_PREFIX: &str = "hv_identitytest";

/// One test's world: a space on its own DID, three users and an API key,
/// each with names of its own, so runs can share a Postgres database.
struct Harness {
    state: AppState,
    _plc: MockServer,
    space: Space,
    super_admin: String,
    manager: String,
    reader: String,
    api_key: String,
}

async fn user(state: &AppState, did: &str, is_super: bool, permissions: &[Permission]) -> String {
    let id = uuid::Uuid::new_v4().to_string();
    crate::db::query(&crate::db::adapt_sql(
        "INSERT INTO happyview_users (id, did, is_super, created_at) VALUES (?, ?, ?, ?)",
        state.db_backend,
    ))
    .bind(&id)
    .bind(did)
    .bind(i32::from(is_super))
    .bind(crate::db::now_rfc3339())
    .execute(&state.db)
    .await
    .unwrap();
    for p in permissions {
        crate::db::query(&crate::db::adapt_sql(
            "INSERT INTO happyview_user_permissions (user_id, permission, granted_at) VALUES (?, ?, ?)",
            state.db_backend,
        ))
        .bind(&id)
        .bind(p.as_str())
        .bind(crate::db::now_rfc3339())
        .execute(&state.db)
        .await
        .unwrap();
    }
    id
}

/// A harness on each test backend.
async fn harnesses() -> Vec<Harness> {
    let mut out = Vec::new();
    for (pool, backend) in crate::test_support::test_pools().await {
        out.push(harness_on(crate::test_support::test_state_with_pool_on(pool, backend)).await);
    }
    out
}

async fn harness() -> Harness {
    harness_on(crate::test_support::test_state_with_pool(
        crate::test_support::migrated_memory_pool().await,
    ))
    .await
}

async fn harness_on(mut state: AppState) -> Harness {
    let run = uuid::Uuid::new_v4().simple().to_string();
    let plc = MockServer::start().await;
    state.config.plc_url = plc.uri();
    state.config.public_url = "https://hv.example".into();
    state.config.session_secret = "a-session-secret-long-enough-for-cookie-auth-0123456789".into();
    Mock::given(method("POST"))
        .respond_with(ResponseTemplate::new(200))
        .mount(&plc)
        .await;
    let did = crate::spaces::authority::create(
        &state,
        "did:plc:creator",
        "com.example.forum",
        &run,
        None,
    )
    .await
    .unwrap();
    let genesis: serde_json::Value = plc.received_requests().await.unwrap()[0]
        .body_json()
        .unwrap();
    Mock::given(method("GET"))
        .and(path(format!("/{did}/log/audit")))
        .respond_with(
            ResponseTemplate::new(200).set_body_json(serde_json::json!([{
                "did": did, "cid": "bafyreigenesis", "nullified": false,
                "createdAt": "2026-12-01T00:00:00.000Z", "operation": genesis,
            }])),
        )
        .mount(&plc)
        .await;

    let now = crate::db::now_rfc3339();
    let space = Space {
        id: uuid::Uuid::new_v4().to_string(),
        did: did.clone(),
        authority_did: did,
        creator_did: "did:plc:creator".into(),
        type_nsid: "com.example.forum".into(),
        skey: run.clone(),
        display_name: None,
        description: None,
        read_policy: Default::default(),
        write_policy: Default::default(),
        app_access: Default::default(),
        config: Default::default(),
        revision: None,
        created_at: now.clone(),
        updated_at: now,
    };
    crate::spaces::db::create_space(&state.db, state.db_backend, &space)
        .await
        .unwrap();

    let super_admin = format!("did:plc:super{run}");
    let manager = format!("did:plc:manager{run}");
    let reader = format!("did:plc:reader{run}");
    user(&state, &super_admin, true, &[]).await;
    let manager_id = user(
        &state,
        &manager,
        false,
        &[Permission::SpacesManageIdentity, Permission::SpacesRead],
    )
    .await;
    user(&state, &reader, false, &[Permission::SpacesRead]).await;
    let api_key = format!("{API_KEY_PREFIX}{run}");
    crate::db::query(&crate::db::adapt_sql(
        "INSERT INTO happyview_api_keys (id, user_id, name, key_hash, key_prefix, permissions, created_at) VALUES (?, ?, ?, ?, ?, ?, ?)",
        state.db_backend,
    ))
    .bind(uuid::Uuid::new_v4().to_string())
    .bind(&manager_id)
    .bind("test")
    .bind(hex::encode(Sha256::digest(api_key.as_bytes())))
    .bind("hv_ident")
    .bind(r#"["spaces:manage-identity","spaces:read"]"#)
    .bind(crate::db::now_rfc3339())
    .execute(&state.db)
    .await
    .unwrap();

    // The settings are the instance's, shared by every run on one database.
    for key in SETTINGS {
        super::super::settings::put_setting(&state.db, key, "off", state.db_backend)
            .await
            .unwrap();
    }

    state
        .domain_cache
        .insert(crate::domain::Domain {
            id: "primary".into(),
            url: "https://hv.example".into(),
            is_primary: true,
            created_at: crate::db::now_rfc3339(),
            updated_at: crate::db::now_rfc3339(),
        })
        .await;
    Harness {
        state,
        _plc: plc,
        space,
        super_admin,
        manager,
        reader,
        api_key,
    }
}

impl Harness {
    async fn enable(&self, key: &str) {
        super::super::settings::put_setting(&self.state.db, key, "admin", self.state.db_backend)
            .await
            .unwrap();
    }

    /// A Cookie header for `did`'s dashboard session, with a fresh reauth
    /// token for `reauth` when it names an action.
    async fn cookies(&self, did: &str, reauth: Option<&str>) -> String {
        let key = self.state.cookie_key.clone();
        let (_, session) = crate::testkit::app::admin_cookie_header(did, &key);
        let mut cookies = session.to_str().unwrap().to_string();
        if let Some(action) = reauth {
            use axum::response::IntoResponse;
            let token = crate::auth::reauth::mint(&self.state, did, action)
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
        &self,
        method: &str,
        uri: &str,
        cookies: Option<&str>,
        bearer: Option<&str>,
        body: serde_json::Value,
    ) -> (StatusCode, serde_json::Value) {
        let mut req = Request::builder()
            .method(method)
            .uri(uri)
            .header("host", "hv.example")
            .header("sec-fetch-site", "same-origin")
            .header("content-type", "application/json");
        if let Some(c) = cookies {
            req = req.header("cookie", c);
        }
        if let Some(b) = bearer {
            req = req.header("authorization", format!("Bearer {b}"));
        }
        let resp = crate::server::router(self.state.clone())
            .oneshot(req.body(Body::from(body.to_string())).unwrap())
            .await
            .unwrap();
        let status = resp.status();
        let bytes = axum::body::to_bytes(resp.into_body(), 1 << 20)
            .await
            .unwrap();
        (status, serde_json::from_slice(&bytes).unwrap_or_default())
    }

    fn add_key_uri(&self) -> String {
        format!("/admin/spaces/{}/identity/rotation-keys", self.space.id)
    }

    fn add_key_body(&self) -> serde_json::Value {
        serde_json::json!({
            "key": happyview_plc::private_key_to_did_key(&[9u8; 32]).unwrap(),
            "confirmDid": self.space.did,
        })
    }

    async fn tokens_left(&self) -> i64 {
        let (n,): (i64,) = crate::db::query_as(&crate::db::adapt_sql(
            "SELECT COUNT(*) FROM happyview_reauth_tokens WHERE did IN (?, ?, ?)",
            self.state.db_backend,
        ))
        .bind(&self.super_admin)
        .bind(&self.manager)
        .bind(&self.reader)
        .fetch_one(&self.state.db)
        .await
        .unwrap();
        n
    }

    fn add_key_action(&self) -> String {
        action("rotation-keys", &self.space.id)
    }
}

#[tokio::test]
#[serial_test::serial(space_handoff_settings)]
async fn a_manager_with_a_fresh_token_adds_a_rotation_key() {
    for h in harnesses().await {
        h.enable(ROTATION_KEYS_SETTING).await;
        let cookies = h.cookies(&h.manager, Some(&h.add_key_action())).await;
        let (status, body) = h
            .call(
                "POST",
                &h.add_key_uri(),
                Some(&cookies),
                None,
                h.add_key_body(),
            )
            .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(body["rotationKeysAdded"].as_array().unwrap().len(), 1);
        assert_eq!(h.tokens_left().await, 0, "the token was spent");
    }
}

#[tokio::test]
#[serial_test::serial(space_handoff_settings)]
async fn without_a_token_the_dashboard_is_asked_to_reauthenticate() {
    let h = harness().await;
    h.enable(ROTATION_KEYS_SETTING).await;
    let cookies = h.cookies(&h.manager, None).await;
    let (status, body) = h
        .call(
            "POST",
            &h.add_key_uri(),
            Some(&cookies),
            None,
            h.add_key_body(),
        )
        .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED, "{body}");
    assert_eq!(body["error"], "ReauthRequired", "{body}");
}

#[tokio::test]
#[serial_test::serial(space_handoff_settings)]
async fn a_token_for_another_action_or_space_doesnt_confirm_this_one() {
    let h = harness().await;
    h.enable(ROTATION_KEYS_SETTING).await;
    for other in [
        action("export", &h.space.id),
        action("rotation-keys", "another-space"),
    ] {
        let cookies = h.cookies(&h.manager, Some(&other)).await;
        let (status, body) = h
            .call(
                "POST",
                &h.add_key_uri(),
                Some(&cookies),
                None,
                h.add_key_body(),
            )
            .await;
        assert_eq!(status, StatusCode::UNAUTHORIZED, "{other}: {body}");
    }
}

#[tokio::test]
#[serial_test::serial(space_handoff_settings)]
async fn refusals_before_the_last_step_keep_the_token() {
    for h in harnesses().await {
        let cookies = h.cookies(&h.manager, Some(&h.add_key_action())).await;

        // The operator hasn't turned it on.
        let (status, _) = h
            .call(
                "POST",
                &h.add_key_uri(),
                Some(&cookies),
                None,
                h.add_key_body(),
            )
            .await;
        assert_eq!(status, StatusCode::FORBIDDEN);

        h.enable(ROTATION_KEYS_SETTING).await;
        // The DID isn't confirmed.
        let mut body = h.add_key_body();
        body["confirmDid"] = serde_json::json!("did:plc:someoneelse");
        let (status, _) = h
            .call("POST", &h.add_key_uri(), Some(&cookies), None, body)
            .await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        // The key isn't a did:key.
        let mut body = h.add_key_body();
        body["key"] = serde_json::json!("not-a-key");
        let (status, _) = h
            .call("POST", &h.add_key_uri(), Some(&cookies), None, body)
            .await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        // Another operation on the DID is pending.
        crate::db::query(&crate::db::adapt_sql(
            "INSERT INTO happyview_space_plc_ops (id, did, prev, signed_op, summary, state, actor_did, created_at, updated_at) \
             VALUES (?, ?, 'bafyreigenesis', '{}', '{}', 'prepared', 'did:plc:x', ?, ?)",
            h.state.db_backend,
        ))
        .bind(uuid::Uuid::new_v4().to_string())
        .bind(&h.space.did)
        .bind(crate::db::now_rfc3339())
        .bind(crate::db::now_rfc3339())
        .execute(&h.state.db)
        .await
        .unwrap();
        let (status, _) = h
            .call(
                "POST",
                &h.add_key_uri(),
                Some(&cookies),
                None,
                h.add_key_body(),
            )
            .await;
        assert_eq!(status, StatusCode::CONFLICT);

        assert_eq!(h.tokens_left().await, 1, "nothing spent the token");
    }
}

#[tokio::test]
#[serial_test::serial(space_handoff_settings)]
async fn an_api_key_can_never_act_even_with_a_token() {
    let h = harness().await;
    h.enable(ROTATION_KEYS_SETTING).await;
    h.enable(KEY_EXPORT_SETTING).await;
    // Tokens minted in the user's browser, sent along with a key.
    let cookies = h.cookies(&h.manager, Some(&h.add_key_action())).await;
    let (status, _) = h
        .call(
            "POST",
            &h.add_key_uri(),
            Some(&cookies),
            Some(&h.api_key),
            h.add_key_body(),
        )
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN);

    let export = action("export", &h.space.id);
    let cookies = h.cookies(&h.super_admin, Some(&export)).await;
    let (status, _) = h
        .call(
            "POST",
            &format!("/admin/spaces/{}/identity/export-rotation-key", h.space.id),
            Some(&cookies),
            Some(&h.api_key),
            serde_json::json!({ "confirmDid": h.space.did }),
        )
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN);

    let setting = action("setting", ROTATION_KEYS_SETTING);
    let cookies = h.cookies(&h.super_admin, Some(&setting)).await;
    let (status, _) = h
        .call(
            "PUT",
            &format!("/admin/spaces/identity-settings/{ROTATION_KEYS_SETTING}"),
            Some(&cookies),
            Some(&h.api_key),
            serde_json::json!({ "value": "off" }),
        )
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert_eq!(h.tokens_left().await, 3, "no refusal spent a token");
}

#[tokio::test]
#[serial_test::serial(space_handoff_settings)]
async fn the_hosting_platform_cant_act() {
    let mut h = harness().await;
    h.enable(ROTATION_KEYS_SETTING).await;
    let platform_key = "hv_platformidentitytest";
    h.state.config.platform_api_key_hash =
        Some(hex::encode(Sha256::digest(platform_key.as_bytes())));
    let (status, _) = h
        .call(
            "POST",
            &h.add_key_uri(),
            None,
            Some(platform_key),
            h.add_key_body(),
        )
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
}

#[tokio::test]
#[serial_test::serial(space_handoff_settings)]
async fn the_permission_is_checked_before_the_space_is_looked_up() {
    let h = harness().await;
    h.enable(ROTATION_KEYS_SETTING).await;
    for id in [h.space.id.as_str(), "no-such-space"] {
        let cookies = h
            .cookies(&h.reader, Some(&action("rotation-keys", id)))
            .await;
        let (status, _) = h
            .call(
                "POST",
                &format!("/admin/spaces/{id}/identity/rotation-keys"),
                Some(&cookies),
                None,
                h.add_key_body(),
            )
            .await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{id}");
    }
}

#[tokio::test]
#[serial_test::serial(space_handoff_settings)]
async fn a_dry_run_needs_no_token_and_reports_what_it_would_refuse() {
    let h = harness().await;
    h.enable(PLC_OPERATIONS_SETTING).await;
    let cookies = h.cookies(&h.manager, None).await;
    let (status, body) = h
        .call(
            "POST",
            &format!("/admin/spaces/{}/identity/operations", h.space.id),
            Some(&cookies),
            None,
            serde_json::json!({
                "changes": { "rotationKeys": [happyview_plc::private_key_to_did_key(&[9u8; 32]).unwrap()] },
                "dryRun": true,
            }),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["relinquishes"], true);
}

#[tokio::test]
#[serial_test::serial(space_handoff_settings)]
async fn only_a_super_admin_exports() {
    for h in harnesses().await {
        h.enable(KEY_EXPORT_SETTING).await;
        let uri = format!("/admin/spaces/{}/identity/export-rotation-key", h.space.id);
        let body = serde_json::json!({ "confirmDid": h.space.did });
        let export = action("export", &h.space.id);

        let (status, _) = h
            .call(
                "POST",
                &uri,
                Some(&h.cookies(&h.manager, Some(&export)).await),
                None,
                body.clone(),
            )
            .await;
        assert_eq!(status, StatusCode::FORBIDDEN);

        let cookies = h.cookies(&h.super_admin, Some(&export)).await;
        let req = Request::builder()
            .method("POST")
            .uri(&uri)
            .header("host", "hv.example")
            .header("content-type", "application/json")
            .header("cookie", &cookies)
            .body(Body::from(body.to_string()))
            .unwrap();
        let resp = crate::server::router(h.state.clone())
            .oneshot(req)
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        assert_eq!(resp.headers().get("cache-control").unwrap(), "no-store");
    }
}

#[tokio::test]
#[serial_test::serial(space_handoff_settings)]
async fn hand_off_settings_change_only_through_their_own_route() {
    for h in harnesses().await {
        let setting = action("setting", ROTATION_KEYS_SETTING);
        // Not through the general settings route.
        let (status, _) = h
            .call(
                "PUT",
                &format!("/admin/settings/{ROTATION_KEYS_SETTING}"),
                Some(&h.cookies(&h.super_admin, Some(&setting)).await),
                None,
                serde_json::json!({ "value": "admin" }),
            )
            .await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert_eq!(mode(&h.state, ROTATION_KEYS_SETTING).await, Mode::Off);

        let uri = format!("/admin/spaces/identity-settings/{ROTATION_KEYS_SETTING}");
        let on = serde_json::json!({ "value": "admin" });
        // Not by a manager, nor without a token, nor as an unknown value.
        let (status, _) = h
            .call(
                "PUT",
                &uri,
                Some(&h.cookies(&h.manager, Some(&setting)).await),
                None,
                on.clone(),
            )
            .await;
        assert_eq!(status, StatusCode::FORBIDDEN);
        let (status, _) = h
            .call(
                "PUT",
                &uri,
                Some(&h.cookies(&h.super_admin, None).await),
                None,
                on.clone(),
            )
            .await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);
        let (status, _) = h
            .call(
                "PUT",
                &uri,
                Some(&h.cookies(&h.super_admin, Some(&setting)).await),
                None,
                serde_json::json!({ "value": "everyone" }),
            )
            .await;
        assert_eq!(status, StatusCode::BAD_REQUEST);

        let (status, _) = h
            .call(
                "PUT",
                &uri,
                Some(&h.cookies(&h.super_admin, Some(&setting)).await),
                None,
                on,
            )
            .await;
        assert_eq!(status, StatusCode::NO_CONTENT);
        assert_eq!(mode(&h.state, ROTATION_KEYS_SETTING).await, Mode::Admin);
        let (detail,): (String,) = crate::db::query_as(&crate::db::adapt_sql(
            "SELECT detail FROM happyview_event_logs WHERE event_type = ? AND actor_did = ?",
            h.state.db_backend,
        ))
        .bind(EVENT_SETTING)
        .bind(&h.super_admin)
        .fetch_one(&h.state.db)
        .await
        .unwrap();
        assert!(detail.contains("\"to\":\"admin\""), "{detail}");
    }
}

#[tokio::test]
#[serial_test::serial(space_handoff_settings)]
async fn reads_are_rate_limited_per_caller() {
    let h = harness().await;
    let cookies = h.cookies(&h.reader, None).await;
    let uri = format!("/admin/spaces/{}/identity", h.space.id);
    for _ in 0..crate::spaces::identity::READS_PER_MINUTE {
        let (status, body) = h
            .call("GET", &uri, Some(&cookies), None, serde_json::json!({}))
            .await;
        assert_eq!(status, StatusCode::OK, "{body}");
    }
    let (status, _) = h
        .call("GET", &uri, Some(&cookies), None, serde_json::json!({}))
        .await;
    assert_eq!(status, StatusCode::TOO_MANY_REQUESTS);
}

#[test]
fn anything_but_admin_is_off() {
    assert_eq!(Mode::parse(None), Mode::Off);
    assert_eq!(Mode::parse(Some("")), Mode::Off);
    assert_eq!(Mode::parse(Some("on")), Mode::Off);
    assert_eq!(Mode::parse(Some("owner")), Mode::Off);
    assert_eq!(Mode::parse(Some(" admin ")), Mode::Admin);
}

/// A release that finds a copy, or may, answers 409 and leaves the reauth
/// token for the next try; only a release that acts spends it.
#[tokio::test]
#[serial_test::serial(space_handoff_settings)]
async fn a_release_that_finds_a_copy_keeps_the_token() {
    use crate::spaces::handoff::{legacy, store};
    let h = harness().await;
    h.enable(MIGRATE_SETTING).await;
    let pds = MockServer::start().await;
    let client = format!("release-client-{}", h.space.id);
    // A session that can't be used for this DID: only an anonymous check.
    legacy::FAKE_SESSIONS.insert(
        (client.clone(), "release-key".into()),
        ("did:plc:someoneelse".into(), pds.uri(), String::new()),
    );
    let id = store::insert_user_move(
        &h.state,
        &store::NewUserMove {
            space_id: &h.space.id,
            did: &h.space.did,
            target_pds: &pds.uri(),
            target_did: "did:web:pds.example",
            api_client_id: &client,
            dpop_key_id: "release-key",
        },
    )
    .await
    .unwrap();
    store::set_held(&h.state, &id, true, Some("held"))
        .await
        .unwrap();
    let uri = format!("/admin/spaces/{}/move/release", h.space.id);
    let cookies = h
        .cookies(&h.manager, Some(&action("move-release", &h.space.id)))
        .await;

    // The space is still there.
    let there = Mock::given(method("GET"))
        .and(path("/xrpc/com.atproto.space.getSpace"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_json(serde_json::json!({ "policy": { "$type": "x" } })),
        )
        .mount_as_scoped(&pds)
        .await;
    let body = serde_json::json!({ "confirmDid": h.space.did, "confirmCopyRemoved": "checked" });
    let (status, answer) = h
        .call("POST", &uri, Some(&cookies), None, body.clone())
        .await;
    assert_eq!(status, StatusCode::CONFLICT, "{answer}");
    assert_eq!(answer["error"], "CopyRemains");
    assert!(answer["found"]["policy"].is_object(), "{answer}");
    assert_eq!(h.tokens_left().await, 1, "a refusal leaves the token");
    drop(there);

    // Gone, but only an anonymous check could say so, and the admin named
    // no check of their own.
    Mock::given(method("GET"))
        .and(path("/xrpc/com.atproto.space.getSpace"))
        .respond_with(
            ResponseTemplate::new(400)
                .set_body_json(serde_json::json!({ "error": "SpaceNotFound" })),
        )
        .mount(&pds)
        .await;
    let (status, answer) = h
        .call(
            "POST",
            &uri,
            Some(&cookies),
            None,
            serde_json::json!({ "confirmDid": h.space.did }),
        )
        .await;
    assert_eq!(status, StatusCode::CONFLICT, "{answer}");
    assert_eq!(h.tokens_left().await, 1, "a refusal leaves the token");

    // With the admin's check named, it releases, and spends the token.
    let (status, answer) = h.call("POST", &uri, Some(&cookies), None, body).await;
    assert_eq!(status, StatusCode::NO_CONTENT, "{answer}");
    assert_eq!(h.tokens_left().await, 0);
    assert_eq!(
        store::get(&h.state, &id).await.unwrap().unwrap().state,
        store::FAILED
    );
    legacy::FAKE_SESSIONS.remove(&(client, "release-key".to_string()));
}
