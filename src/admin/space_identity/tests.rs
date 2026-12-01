//! The routes' gates, end to end through the router: who may act, what each
//! refusal costs, and when the reauth token is spent.

use super::*;
use axum::body::Body;
use axum::http::Request;
use sha2::{Digest, Sha256};
use tower::ServiceExt;
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

const SUPER: &str = "did:plc:superadmin";
const MANAGER: &str = "did:plc:manager";
const READER: &str = "did:plc:reader";
const API_KEY: &str = "hv_identitytestkey";

struct Harness {
    state: AppState,
    _plc: MockServer,
    space: Space,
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

async fn harness() -> Harness {
    let mut state = crate::test_support::test_state_with_pool(
        crate::test_support::migrated_memory_pool().await,
    );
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
        "general",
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
        skey: "general".into(),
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

    user(&state, SUPER, true, &[]).await;
    let manager = user(
        &state,
        MANAGER,
        false,
        &[Permission::SpacesManageIdentity, Permission::SpacesRead],
    )
    .await;
    user(&state, READER, false, &[Permission::SpacesRead]).await;
    crate::db::query(&crate::db::adapt_sql(
        "INSERT INTO happyview_api_keys (id, user_id, name, key_hash, key_prefix, permissions, created_at) VALUES (?, ?, ?, ?, ?, ?, ?)",
        state.db_backend,
    ))
    .bind(uuid::Uuid::new_v4().to_string())
    .bind(&manager)
    .bind("test")
    .bind(hex::encode(Sha256::digest(API_KEY.as_bytes())))
    .bind("hv_ident")
    .bind(r#"["spaces:manage-identity","spaces:read"]"#)
    .bind(crate::db::now_rfc3339())
    .execute(&state.db)
    .await
    .unwrap();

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
    }
}

impl Harness {
    async fn enable(&self, key: &str) {
        super::super::settings::put_setting(&self.state.db, key, "admin", self.state.db_backend)
            .await
            .unwrap();
    }

    /// A Cookie header for `did`'s dashboard session, with a fresh reauth
    /// token when `reauth`.
    async fn cookies(&self, did: &str, reauth: bool) -> String {
        let key = self.state.cookie_key.clone();
        let (_, session) = crate::testkit::app::admin_cookie_header(did, &key);
        let mut cookies = session.to_str().unwrap().to_string();
        if reauth {
            use axum::response::IntoResponse;
            let token = crate::auth::reauth::mint(&self.state, did).await.unwrap();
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
        let (n,): (i64,) = crate::db::query_as("SELECT COUNT(*) FROM happyview_reauth_tokens")
            .fetch_one(&self.state.db)
            .await
            .unwrap();
        n
    }
}

#[tokio::test]
async fn a_manager_with_a_fresh_token_adds_a_rotation_key() {
    let h = harness().await;
    h.enable(ROTATION_KEYS_SETTING).await;
    let cookies = h.cookies(MANAGER, true).await;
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

#[tokio::test]
async fn without_a_token_the_dashboard_is_asked_to_reauthenticate() {
    let h = harness().await;
    h.enable(ROTATION_KEYS_SETTING).await;
    let cookies = h.cookies(MANAGER, false).await;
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
async fn refusals_before_the_last_step_keep_the_token() {
    let h = harness().await;
    let cookies = h.cookies(MANAGER, true).await;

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

    assert_eq!(h.tokens_left().await, 1, "nothing spent the token");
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
}

#[tokio::test]
async fn an_api_key_can_never_act_even_with_a_token() {
    let h = harness().await;
    h.enable(ROTATION_KEYS_SETTING).await;
    // A token minted in the manager's browser, sent along with their key.
    let cookies = h.cookies(MANAGER, true).await;
    let (status, _) = h
        .call(
            "POST",
            &h.add_key_uri(),
            Some(&cookies),
            Some(API_KEY),
            h.add_key_body(),
        )
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert_eq!(h.tokens_left().await, 1);
}

#[tokio::test]
async fn the_permission_is_checked_before_the_space_is_looked_up() {
    let h = harness().await;
    h.enable(ROTATION_KEYS_SETTING).await;
    let cookies = h.cookies(READER, true).await;
    for id in [h.space.id.as_str(), "no-such-space"] {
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
async fn a_dry_run_needs_no_token_and_reports_what_it_would_refuse() {
    let h = harness().await;
    h.enable(PLC_OPERATIONS_SETTING).await;
    let cookies = h.cookies(MANAGER, false).await;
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
async fn only_a_super_admin_exports() {
    let h = harness().await;
    h.enable(KEY_EXPORT_SETTING).await;
    let uri = format!("/admin/spaces/{}/identity/export-rotation-key", h.space.id);
    let body = serde_json::json!({ "confirmDid": h.space.did });

    let (status, _) = h
        .call(
            "POST",
            &uri,
            Some(&h.cookies(MANAGER, true).await),
            None,
            body.clone(),
        )
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN);

    let cookies = h.cookies(SUPER, true).await;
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

#[tokio::test]
async fn hand_off_settings_change_only_through_their_own_route() {
    let h = harness().await;
    // Not through the general settings route.
    let (status, _) = h
        .call(
            "PUT",
            &format!("/admin/settings/{ROTATION_KEYS_SETTING}"),
            Some(&h.cookies(SUPER, true).await),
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
            Some(&h.cookies(MANAGER, true).await),
            None,
            on.clone(),
        )
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    let (status, _) = h
        .call(
            "PUT",
            &uri,
            Some(&h.cookies(SUPER, false).await),
            None,
            on.clone(),
        )
        .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    let (status, _) = h
        .call(
            "PUT",
            &uri,
            Some(&h.cookies(SUPER, true).await),
            None,
            serde_json::json!({ "value": "everyone" }),
        )
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);

    let (status, _) = h
        .call("PUT", &uri, Some(&h.cookies(SUPER, true).await), None, on)
        .await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    assert_eq!(mode(&h.state, ROTATION_KEYS_SETTING).await, Mode::Admin);
    let (detail,): (String,) = crate::db::query_as(
        "SELECT detail FROM happyview_event_logs WHERE event_type = ? AND subject = ?",
    )
    .bind(EVENT_SETTING)
    .bind(ROTATION_KEYS_SETTING)
    .fetch_one(&h.state.db)
    .await
    .unwrap();
    assert!(detail.contains("\"to\":\"admin\""), "{detail}");
}

#[test]
fn anything_but_admin_or_owner_is_off() {
    assert_eq!(Mode::parse(None), Mode::Off);
    assert_eq!(Mode::parse(Some("")), Mode::Off);
    assert_eq!(Mode::parse(Some("on")), Mode::Off);
    assert_eq!(Mode::parse(Some(" admin ")), Mode::Admin);
    assert_eq!(Mode::parse(Some("owner")), Mode::Owner);
}

#[tokio::test]
async fn only_rotation_keys_reach_owners() {
    let h = harness().await;
    let uri = |key: &str| format!("/admin/spaces/identity-settings/{key}");
    let owner = serde_json::json!({ "value": "owner" });
    for key in [PLC_OPERATIONS_SETTING, KEY_EXPORT_SETTING] {
        let (status, _) = h
            .call(
                "PUT",
                &uri(key),
                Some(&h.cookies(SUPER, true).await),
                None,
                owner.clone(),
            )
            .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{key}");
        // Set some other way, it still stops at admins.
        super::super::settings::put_setting(&h.state.db, key, "owner", h.state.db_backend)
            .await
            .unwrap();
        assert_eq!(mode(&h.state, key).await, Mode::Admin, "{key}");
    }
    let (status, _) = h
        .call(
            "PUT",
            &uri(ROTATION_KEYS_SETTING),
            Some(&h.cookies(SUPER, true).await),
            None,
            owner,
        )
        .await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    assert_eq!(mode(&h.state, ROTATION_KEYS_SETTING).await, Mode::Owner);
}
