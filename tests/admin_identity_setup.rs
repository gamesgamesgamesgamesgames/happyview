//! The service identity's setup through the admin API: settings:manage on
//! every step, one atomic mode change, an idempotent did:plc registration,
//! did:web on the instance's own address, and an attached account's sign-in
//! bound to the admin who started it.

mod common;

use axum::body::Body;
use axum::http::{Request, StatusCode};
use common::app::TestApp;
use happyview::db::{adapt_sql, now_rfc3339};
use happyview::service_identity::IdentityMode;
use happyview::testkit::app::session_cookie_header;
use http_body_util::BodyExt;
use serde_json::{Value, json};
use serial_test::serial;
use tower::ServiceExt;

async fn user_with(app: &TestApp, did: &str, permissions: &[&str]) {
    let id = uuid::Uuid::new_v4().to_string();
    happyview::db::query(&adapt_sql(
        "INSERT INTO happyview_users (id, did, is_super, created_at) VALUES (?, ?, 0, ?)",
        app.state.db_backend,
    ))
    .bind(&id)
    .bind(did)
    .bind(now_rfc3339())
    .execute(&app.state.db)
    .await
    .unwrap();
    for permission in permissions {
        happyview::db::query(&adapt_sql(
            "INSERT INTO happyview_user_permissions (user_id, permission, granted_at) VALUES (?, ?, ?)",
            app.state.db_backend,
        ))
        .bind(&id)
        .bind(*permission)
        .bind(now_rfc3339())
        .execute(&app.state.db)
        .await
        .unwrap();
    }
}

async fn send(
    app: &TestApp,
    method: &str,
    path: &str,
    cookie: (axum::http::HeaderName, axum::http::HeaderValue),
    body: Value,
) -> (StatusCode, Value) {
    let resp = app
        .router
        .clone()
        .oneshot(
            Request::builder()
                .method(method)
                .uri(path)
                .header("host", "127.0.0.1")
                .header(cookie.0, cookie.1)
                .header("content-type", "application/json")
                .body(Body::from(serde_json::to_vec(&body).unwrap()))
                .unwrap(),
        )
        .await
        .unwrap();
    let status = resp.status();
    let bytes = resp.into_body().collect().await.unwrap().to_bytes();
    let body = serde_json::from_slice(&bytes)
        .unwrap_or_else(|_| Value::String(String::from_utf8_lossy(&bytes).into_owned()));
    (status, body)
}

async fn admin(app: &TestApp, method: &str, path: &str, body: Value) -> (StatusCode, Value) {
    send(app, method, path, app.admin_cookie(), body).await
}

async fn set_identity(
    app: &TestApp,
    mode: IdentityMode,
    did: Option<&str>,
    attached: Option<&str>,
) {
    happyview::service_identity::upsert_identity(
        &app.state.db,
        app.state.db_backend,
        &mode,
        did,
        None,
        None,
        attached,
    )
    .await
    .unwrap();
}

async fn stored_mode(app: &TestApp) -> (String, Option<String>) {
    let identity = happyview::service_identity::get_identity(&app.state.db, app.state.db_backend)
        .await
        .unwrap()
        .expect("an identity");
    (identity.mode.as_str().to_string(), identity.did)
}

const ROUTES: &[(&str, &str)] = &[
    ("GET", "/admin/service-identity/setup"),
    ("PUT", "/admin/service-identity/mode"),
    ("POST", "/admin/service-identity/setup/plc/register"),
    ("POST", "/admin/service-identity/setup/plc/request"),
    ("POST", "/admin/service-identity/setup/plc/submit"),
    ("POST", "/admin/service-identity/setup/plc/check"),
    ("GET", "/admin/service-identity/setup/rotation-key"),
    ("GET", "/admin/service-identity/setup/did-document"),
    ("POST", "/admin/service-identity/setup/attach/start"),
    ("POST", "/admin/service-identity/setup/attach/confirm"),
    ("POST", "/admin/service-identity/setup/complete"),
];

#[tokio::test]
#[serial]
async fn every_setup_step_needs_settings_manage() {
    common::require_db!();
    let app = TestApp::new_with_encryption().await;
    user_with(&app, "did:plc:viewer", &["lexicons:read"]).await;
    let viewer = session_cookie_header("did:plc:viewer", &app.state.cookie_key);
    let body = json!({ "mode": "did_plc", "token": "x", "state": "x", "identifier": "x", "return_to": "http://127.0.0.1:0/" });
    for (method, path) in ROUTES {
        let (status, body) = send(&app, method, path, viewer.clone(), body.clone()).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{method} {path}: {body}");
    }
}

#[tokio::test]
#[serial]
async fn the_status_says_which_modes_are_allowed_and_why_not() {
    common::require_db!();
    let mut app = TestApp::new_with_encryption().await;
    let (status, body) = admin(&app, "GET", "/admin/service-identity/setup", json!({})).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["allowed_modes"]["did_web"]["ok"], true, "{body}");
    assert_eq!(body["attach"]["signed_in"], false);
    assert_eq!(body["attach"]["code_requested"], false);

    // A managed instance whose primary domain isn't the address it was given.
    app.state.config.did_web_host = Some("project.happyproto.at".into());
    app.rebuild_router();
    let (_, body) = admin(&app, "GET", "/admin/service-identity/setup", json!({})).await;
    assert_eq!(body["allowed_modes"]["did_web"]["ok"], false, "{body}");
    assert!(body["allowed_modes"]["did_web"]["reason"].is_string());

    // And the change is refused before anything is written.
    set_identity(&app, IdentityMode::DidPlc, Some("did:plc:kept"), None).await;
    let (status, _) = admin(
        &app,
        "PUT",
        "/admin/service-identity/mode",
        json!({ "mode": "did_web", "confirm_did": "did:plc:kept" }),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(
        stored_mode(&app).await,
        ("did_plc".into(), Some("did:plc:kept".into()))
    );
}

#[tokio::test]
#[serial]
async fn changing_mode_confirms_what_it_leaves_and_is_whole_or_nothing() {
    common::require_db!();
    let app = TestApp::new_with_encryption().await;
    set_identity(&app, IdentityMode::DidPlc, Some("did:plc:old"), None).await;

    // Unconfirmed: a 409 that says what would be lost, and nothing changes.
    let (status, body) = admin(
        &app,
        "PUT",
        "/admin/service-identity/mode",
        json!({ "mode": "did_web" }),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert_eq!(body["error"], "confirm");
    assert_eq!(body["current_did"], "did:plc:old");
    assert!(body["warning"].is_string());
    assert_eq!(
        stored_mode(&app).await,
        ("did_plc".into(), Some("did:plc:old".into()))
    );

    // Read stale: a 409, and nothing changes.
    let (status, body) = admin(
        &app,
        "PUT",
        "/admin/service-identity/mode",
        json!({ "mode": "did_web", "confirm_did": "did:plc:old", "expected_mode": "attach_account" }),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert_eq!(body["error"], "identity changed");
    assert_eq!(
        stored_mode(&app).await,
        ("did_plc".into(), Some("did:plc:old".into()))
    );

    // Confirmed: the old DID goes, setup starts over, and the new mode's key is made.
    let (status, body) = admin(
        &app,
        "PUT",
        "/admin/service-identity/mode",
        json!({ "mode": "did_web", "confirm_did": "did:plc:old", "expected_mode": "did_plc" }),
    )
    .await;
    assert_eq!(status, StatusCode::NO_CONTENT, "{body}");
    let identity = happyview::service_identity::get_identity(&app.state.db, app.state.db_backend)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(identity.mode.as_str(), "did_web");
    assert_eq!(identity.did, None);
    assert!(!identity.setup_complete);
    assert!(identity.signing_key_enc.is_some());

    // Attaching needs an account.
    let (status, _) = admin(
        &app,
        "PUT",
        "/admin/service-identity/mode",
        json!({ "mode": "attach_account" }),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(stored_mode(&app).await.0, "did_web");
}

#[tokio::test]
#[serial]
async fn registering_a_did_plc_twice_answers_the_same_did() {
    common::require_db!();
    let app = TestApp::new_with_encryption().await;
    set_identity(&app, IdentityMode::DidPlc, Some("did:plc:already"), None).await;
    let (status, body) = admin(
        &app,
        "POST",
        "/admin/service-identity/setup/plc/register",
        json!({}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body, json!({ "did": "did:plc:already", "created": false }));
}

#[tokio::test]
#[serial]
async fn the_did_document_is_the_primary_domains() {
    common::require_db!();
    let app = TestApp::new_with_encryption().await;
    let (status, _) = admin(
        &app,
        "PUT",
        "/admin/service-identity/mode",
        json!({ "mode": "did_web" }),
    )
    .await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    let (status, body) = admin(
        &app,
        "GET",
        "/admin/service-identity/setup/did-document",
        json!({}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    // The primary domain as a request to it names it, port included, as
    // `/.well-known/did.json` sees it in the Host header.
    let primary = app.state.domain_cache.primary().await.unwrap();
    let url = url::Url::parse(&primary.url).unwrap();
    let host = match url.port() {
        Some(port) => format!("{}%3A{port}", url.host_str().unwrap()),
        None => url.host_str().unwrap().to_string(),
    };
    assert_eq!(body["id"], format!("did:web:{host}"));
}

#[tokio::test]
#[serial]
async fn an_attach_sign_in_returns_only_to_an_allowed_dashboard() {
    common::require_db!();
    let app = TestApp::new_with_encryption().await;
    let (status, _) = admin(
        &app,
        "POST",
        "/admin/service-identity/setup/attach/start",
        json!({ "identifier": "alice.example", "return_to": "http://127.0.0.1:0/back" }),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "no attached account yet");

    set_identity(
        &app,
        IdentityMode::AttachAccount,
        None,
        Some("did:plc:attached"),
    )
    .await;
    for return_to in [
        "https://elsewhere.example/back",
        "javascript:alert(1)",
        "not a url",
    ] {
        let (status, body) = admin(
            &app,
            "POST",
            "/admin/service-identity/setup/attach/start",
            json!({ "identifier": "alice.example", "return_to": return_to }),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{return_to}: {body}");
    }
}

async fn attach_state(
    app: &TestApp,
    state: &str,
    caller: &str,
    signed_in: Option<&str>,
    expires_in: i64,
) {
    let now = chrono::Utc::now();
    happyview::db::query(&adapt_sql(
        "INSERT INTO happyview_identity_attach_states (state, caller_did, return_to, signed_in_did, created_at, expires_at) VALUES (?, ?, ?, ?, ?, ?)",
        app.state.db_backend,
    ))
    .bind(state)
    .bind(caller)
    .bind("http://127.0.0.1:0/back")
    .bind(signed_in)
    .bind(now.to_rfc3339())
    .bind((now + chrono::Duration::seconds(expires_in)).to_rfc3339())
    .execute(&app.state.db)
    .await
    .unwrap();
}

#[tokio::test]
#[serial]
async fn confirming_an_attach_needs_its_own_finished_unused_state() {
    common::require_db!();
    let app = TestApp::new_with_encryption().await;
    let attached = "did:plc:attachedconfirm";
    set_identity(&app, IdentityMode::AttachAccount, None, Some(attached)).await;
    user_with(&app, "did:plc:otheradmin", &["settings:manage"]).await;
    attach_state(&app, "mine-done", &app.admin_did, Some(attached), 600).await;
    attach_state(&app, "mine-pending", &app.admin_did, None, 600).await;
    attach_state(
        &app,
        "mine-wrong-account",
        &app.admin_did,
        Some("did:plc:someoneelse"),
        600,
    )
    .await;
    attach_state(&app, "mine-expired", &app.admin_did, Some(attached), -1).await;
    attach_state(&app, "theirs", "did:plc:otheradmin", Some(attached), 600).await;

    for (state, expected) in [
        ("unknown", StatusCode::BAD_REQUEST),
        ("mine-expired", StatusCode::BAD_REQUEST),
        ("theirs", StatusCode::FORBIDDEN),
        ("mine-pending", StatusCode::CONFLICT),
        ("mine-wrong-account", StatusCode::BAD_REQUEST),
        ("mine-done", StatusCode::NO_CONTENT),
        // Once only.
        ("mine-done", StatusCode::BAD_REQUEST),
    ] {
        let (status, body) = admin(
            &app,
            "POST",
            "/admin/service-identity/setup/attach/confirm",
            json!({ "state": state }),
        )
        .await;
        assert_eq!(status, expected, "{state}: {body}");
    }
}

#[tokio::test]
#[serial]
async fn an_ordinary_sign_in_cant_carry_an_attach_marker() {
    common::require_db!();
    let app = TestApp::new_with_encryption().await;
    let resp = app
        .router
        .clone()
        .oneshot(
            Request::builder()
                .uri("/auth/login?handle=alice.example&redirect_uri=hv-attach:abc")
                .header("host", "127.0.0.1")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::BAD_REQUEST);
}

async fn set_code_requested(app: &TestApp) {
    happyview::db::query(&adapt_sql(
        "UPDATE happyview_service_identity SET plc_code_requested_at = ? WHERE id = 1",
        app.state.db_backend,
    ))
    .bind(now_rfc3339())
    .execute(&app.state.db)
    .await
    .unwrap();
}

#[tokio::test]
#[serial]
async fn a_mode_change_covers_every_starting_point() {
    common::require_db!();
    let app = TestApp::new_with_encryption().await;

    // No identity yet: the change makes one.
    let (status, body) = admin(
        &app,
        "PUT",
        "/admin/service-identity/mode",
        json!({ "mode": "did_web" }),
    )
    .await;
    assert_eq!(status, StatusCode::NO_CONTENT, "{body}");
    let first_key = happyview::service_identity::get_identity(&app.state.db, app.state.db_backend)
        .await
        .unwrap()
        .unwrap()
        .signing_key_enc;
    assert!(first_key.is_some());

    // The same mode again changes nothing: the key stays.
    let (status, _) = admin(
        &app,
        "PUT",
        "/admin/service-identity/mode",
        json!({ "mode": "did_web" }),
    )
    .await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    let again = happyview::service_identity::get_identity(&app.state.db, app.state.db_backend)
        .await
        .unwrap()
        .unwrap()
        .signing_key_enc;
    assert_eq!(again, first_key);

    // Leaving an attached account with a DID needs the DID typed back, and
    // the wrong one won't do; moving to another account counts as leaving.
    set_identity(
        &app,
        IdentityMode::AttachAccount,
        Some("did:plc:acct"),
        Some("did:plc:acct"),
    )
    .await;
    set_code_requested(&app).await;
    for body in [
        json!({ "mode": "not_exposed" }),
        json!({ "mode": "not_exposed", "confirm_did": "did:plc:wrong" }),
        json!({ "mode": "attach_account", "attached_account_did": "did:plc:other" }),
    ] {
        let (status, answer) =
            admin(&app, "PUT", "/admin/service-identity/mode", body.clone()).await;
        assert_eq!(status, StatusCode::CONFLICT, "{body}: {answer}");
        assert_eq!(answer["current_did"], "did:plc:acct");
    }
    let (_, status_body) = admin(&app, "GET", "/admin/service-identity/setup", json!({})).await;
    assert_eq!(status_body["attach"]["code_requested"], true);

    let (status, body) = admin(
        &app,
        "PUT",
        "/admin/service-identity/mode",
        json!({ "mode": "attach_account", "attached_account_did": "did:plc:other", "confirm_did": "did:plc:acct" }),
    )
    .await;
    assert_eq!(status, StatusCode::NO_CONTENT, "{body}");
    let (_, status_body) = admin(&app, "GET", "/admin/service-identity/setup", json!({})).await;
    assert_eq!(
        status_body["attach"]["attached_account_did"],
        "did:plc:other"
    );
    assert_eq!(
        status_body["attach"]["code_requested"], false,
        "the old code is gone"
    );
    // An attached identity's DID is the account's own.
    assert_eq!(status_body["did"], "did:plc:other");

    // An attached account must be a DID.
    let (status, _) = admin(
        &app,
        "PUT",
        "/admin/service-identity/mode",
        json!({ "mode": "attach_account", "attached_account_did": "did:" }),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
}

#[tokio::test]
#[serial]
async fn the_older_identity_routes_keep_to_the_same_rules() {
    common::require_db!();
    let mut app = TestApp::new_with_encryption().await;

    // A finished did:plc setup, updated within its mode, stays finished, so
    // the rotation key isn't offered again.
    set_identity(&app, IdentityMode::DidPlc, Some("did:plc:done"), None).await;
    happyview::service_identity::mark_setup_complete(&app.state.db, app.state.db_backend)
        .await
        .unwrap();
    let (status, body) = admin(
        &app,
        "PUT",
        "/admin/service-identity",
        json!({ "mode": "did_plc", "did": "did:plc:done" }),
    )
    .await;
    assert_eq!(status, StatusCode::NO_CONTENT, "{body}");
    let (status, _) = admin(
        &app,
        "GET",
        "/admin/service-identity/setup/rotation-key",
        json!({}),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "setup is still complete");
    let (status, _) = admin(
        &app,
        "POST",
        "/admin/service-identity/setup/plc/register",
        json!({}),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);

    // did:web follows DID_WEB_HOST on the older route as well.
    app.state.config.did_web_host = Some("project.happyproto.at".into());
    app.rebuild_router();
    let (status, _) = admin(
        &app,
        "PUT",
        "/admin/service-identity",
        json!({ "mode": "did_web" }),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
}

#[tokio::test]
#[serial]
async fn an_attach_may_return_to_a_configured_dashboard() {
    common::require_db!();
    let mut app = TestApp::new_with_encryption().await;
    app.state.config.management_return_origins = vec!["https://dash.example".into()];
    app.rebuild_router();
    set_identity(
        &app,
        IdentityMode::AttachAccount,
        None,
        Some("did:plc:attached"),
    )
    .await;
    // The sign-in itself can't start here (no PDS to ask), but the return
    // address is accepted, so the refusal is about the account, not it.
    let (_, body) = admin(
        &app,
        "POST",
        "/admin/service-identity/setup/attach/start",
        json!({ "identifier": "nobody.invalid", "return_to": "https://dash.example/identity" }),
    )
    .await;
    assert!(
        !body.to_string().contains("return_to"),
        "the configured origin is allowed: {body}"
    );
}

#[tokio::test]
#[serial]
async fn the_older_routes_take_only_a_real_did_as_the_attached_account() {
    common::require_db!();
    let app = TestApp::new_with_encryption().await;
    let (status, body) = admin(
        &app,
        "PUT",
        "/admin/service-identity",
        json!({ "mode": "attach_account", "attached_account_did": "did:" }),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    let (status, body) = admin(
        &app,
        "POST",
        "/api/setup/identity",
        json!({ "mode": "attach_account", "attached_account_did": "not a did" }),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    let (status, body) = admin(
        &app,
        "POST",
        "/api/setup/identity",
        json!({ "mode": "attach_account", "attached_account_did": "did:plc:fine" }),
    )
    .await;
    assert_eq!(status, StatusCode::NO_CONTENT, "{body}");
}
