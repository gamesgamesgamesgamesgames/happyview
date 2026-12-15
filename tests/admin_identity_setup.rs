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
    ("POST", "/admin/service-identity/setup/did-web/check"),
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
    let body = json!({ "mode": "did_plc", "host": "x", "token": "x", "state": "x", "identifier": "x", "return_to": "http://127.0.0.1:0/" });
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

/// The app, served on a real port so its own probe can reach it, with
/// that address added as a domain. Its host as a request names it.
async fn served_domain(app: &TestApp, name: &str, port: u16) -> String {
    let url = format!("http://{name}:{port}");
    let (status, body) = admin(app, "POST", "/admin/domains", json!({ "url": url })).await;
    assert!(status.is_success(), "{body}");
    format!("{name}:{port}")
}

async fn serve(app: &TestApp) -> u16 {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let router = app.router.clone();
    tokio::spawn(async move {
        axum::serve(
            listener,
            router.into_make_service_with_connect_info::<std::net::SocketAddr>(),
        )
        .await
        .ok();
    });
    port
}

async fn did_json(app: &TestApp, host: &str) -> (StatusCode, Value) {
    let resp = app
        .router
        .clone()
        .oneshot(
            Request::builder()
                .uri("/.well-known/did.json")
                .header("host", host)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    let status = resp.status();
    let bytes = resp.into_body().collect().await.unwrap().to_bytes();
    (
        status,
        serde_json::from_slice(&bytes).unwrap_or(Value::Null),
    )
}

#[tokio::test]
#[serial]
async fn a_did_web_names_a_chosen_domain_that_reaches_this_instance() {
    common::require_db!();
    let app = TestApp::new_with_encryption().await;
    let port = serve(&app).await;
    // Domains are told apart by name, so the two that reach the listener
    // are two names for it.
    let served = served_domain(&app, "localhost", port).await;
    let also_served = served_domain(&app, "0.0.0.0", port).await;
    // Listed, but it reaches nothing.
    let unserved = served_domain(&app, "unserved.invalid", port).await;

    let (_, status) = admin(&app, "GET", "/admin/service-identity/setup", json!({})).await;
    let hosts: Vec<&str> = status["did_web"]["hosts"]
        .as_array()
        .unwrap()
        .iter()
        .map(|h| h["host"].as_str().unwrap())
        .collect();
    for host in [&served, &also_served, &unserved] {
        assert!(hosts.contains(&host.as_str()), "{host} in {hosts:?}");
    }
    assert_eq!(status["did_web"]["hosts"][0]["primary"], true, "{status}");
    assert_eq!(status["did_web"]["chosen"], Value::Null);

    // The check answers as choosing would, without choosing.
    let check = |host: String| {
        let app = &app;
        async move {
            admin(
                app,
                "POST",
                "/admin/service-identity/setup/did-web/check",
                json!({ "host": host }),
            )
            .await
            .1
        }
    };
    let passed = check(served.clone()).await;
    assert_eq!(
        (&passed["ok"], &passed["host"]),
        (&json!(true), &json!(served)),
        "{passed}"
    );
    let checks: Vec<(&str, bool)> = passed["checks"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| (c["key"].as_str().unwrap(), c["ok"].as_bool().unwrap()))
        .collect();
    // No service entries yet, which the check says.
    assert_eq!(
        checks,
        [
            ("reachable", true),
            ("id", true),
            ("key", true),
            ("service", false)
        ]
    );
    let refused = check(unserved.clone()).await;
    assert_eq!(refused["ok"], false, "{refused}");
    assert!(
        refused["reason"]
            .as_str()
            .unwrap()
            .contains("doesn't reach this instance"),
        "{refused}"
    );
    let foreign = check("elsewhere.example".into()).await;
    assert_eq!(foreign["ok"], false, "{foreign}");

    let (status, body) = admin(
        &app,
        "PUT",
        "/admin/service-identity/mode",
        json!({ "mode": "did_web", "did_web_host": unserved }),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert!(
        happyview::service_identity::get_identity(&app.state.db, app.state.db_backend)
            .await
            .unwrap()
            .is_none(),
        "a refused choice changes nothing"
    );

    let (status, body) = admin(
        &app,
        "PUT",
        "/admin/service-identity/mode",
        json!({ "mode": "did_web", "did_web_host": served }),
    )
    .await;
    assert_eq!(status, StatusCode::NO_CONTENT, "{body}");
    let did = format!("did:web:{}", served.replace(':', "%3A"));
    assert_eq!(
        stored_mode(&app).await,
        ("did_web".into(), Some(did.clone()))
    );
    let (_, status) = admin(&app, "GET", "/admin/service-identity/setup", json!({})).await;
    assert_eq!(status["did_web"]["chosen"], served.as_str());
    assert_eq!(
        happyview::auth::service_auth::instance_did(
            &app.state.db,
            app.state.db_backend,
            &app.state.config.public_url
        )
        .await
        .unwrap(),
        did
    );

    // Once chosen, the key check reads the identity's own key.
    let rechecked = admin(
        &app,
        "POST",
        "/admin/service-identity/setup/did-web/check",
        json!({ "host": format!("http://{also_served}") }),
    )
    .await
    .1;
    let key = rechecked["checks"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["key"] == "key")
        .unwrap();
    assert_eq!(key["ok"], true, "{rechecked}");
    assert!(
        key["detail"].as_str().unwrap().starts_with("#atproto: z"),
        "{key}"
    );

    // Its document is served on its domain only.
    let (status, doc) = did_json(&app, &served).await;
    assert_eq!(status, StatusCode::OK, "{doc}");
    assert_eq!(doc["id"], did);
    assert_eq!(did_json(&app, &also_served).await.0, StatusCode::NOT_FOUND);
    let (_, shown) = admin(
        &app,
        "GET",
        "/admin/service-identity/setup/did-document",
        json!({}),
    )
    .await;
    assert_eq!(shown["id"], did);

    // Its domain stays while it is named.
    let (_, domains) = admin(&app, "GET", "/admin/domains", json!({})).await;
    let id = domains
        .as_array()
        .unwrap()
        .iter()
        .find(|d| d["url"] == format!("http://{served}"))
        .map(|d| d["id"].as_str().unwrap().to_string())
        .unwrap();
    let (status, body) = admin(&app, "DELETE", &format!("/admin/domains/{id}"), json!({})).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");

    // Moving to another domain gives up the DID, so it is confirmed, and
    // keeps the key and the finished setup.
    let before = happyview::service_identity::get_identity(&app.state.db, app.state.db_backend)
        .await
        .unwrap()
        .unwrap();
    let (status, warning) = admin(
        &app,
        "PUT",
        "/admin/service-identity/mode",
        json!({ "mode": "did_web", "did_web_host": also_served }),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "{warning}");
    assert_eq!(warning["current_did"], did);
    let (status, body) = admin(
        &app,
        "PUT",
        "/admin/service-identity/mode",
        json!({ "mode": "did_web", "did_web_host": also_served, "confirm_did": did }),
    )
    .await;
    assert_eq!(status, StatusCode::NO_CONTENT, "{body}");
    let after = happyview::service_identity::get_identity(&app.state.db, app.state.db_backend)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        after.did.as_deref(),
        Some(format!("did:web:{}", also_served.replace(':', "%3A")).as_str())
    );
    assert_eq!(after.signing_key_enc, before.signing_key_enc);
    assert_eq!(after.setup_complete, before.setup_complete);
    // Choosing it again changes nothing.
    let (status, _) = admin(
        &app,
        "PUT",
        "/admin/service-identity/mode",
        json!({ "mode": "did_web", "did_web_host": also_served }),
    )
    .await;
    assert_eq!(status, StatusCode::NO_CONTENT);

    // Naming no domain keeps the chosen one.
    let (status, _) = admin(
        &app,
        "PUT",
        "/admin/service-identity/mode",
        json!({ "mode": "did_web" }),
    )
    .await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    assert_eq!(stored_mode(&app).await.1, after.did);

    // Leaving did:web gives up its DID too, once confirmed.
    let (status, _) = admin(
        &app,
        "PUT",
        "/admin/service-identity/mode",
        json!({ "mode": "not_exposed" }),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT);
    let (status, body) = admin(
        &app,
        "PUT",
        "/admin/service-identity/mode",
        json!({ "mode": "not_exposed", "confirm_did": after.did }),
    )
    .await;
    assert_eq!(status, StatusCode::NO_CONTENT, "{body}");
    assert_eq!(stored_mode(&app).await, ("not_exposed".into(), None));
}

#[tokio::test]
#[serial]
async fn the_setup_wizard_route_takes_a_chosen_domain() {
    common::require_db!();
    let app = TestApp::new_with_encryption().await;
    let port = serve(&app).await;
    let served = served_domain(&app, "localhost", port).await;
    let (status, body) = admin(
        &app,
        "POST",
        "/api/setup/identity",
        json!({ "mode": "did_web", "did_web_host": served }),
    )
    .await;
    assert!(status.is_success(), "{body}");
    assert_eq!(
        stored_mode(&app).await,
        (
            "did_web".into(),
            Some(format!("did:web:{}", served.replace(':', "%3A")))
        )
    );
}

/// On a managed instance, a did:web names the address the platform gave it
/// unless another domain is chosen, even when that isn't the primary.
#[tokio::test]
#[serial]
async fn did_web_host_is_the_domain_a_did_web_names_by_default() {
    common::require_db!();
    let mut app = TestApp::new_with_encryption().await;
    let (status, body) = admin(
        &app,
        "POST",
        "/admin/domains",
        json!({ "url": "http://pinned.example" }),
    )
    .await;
    assert!(status.is_success(), "{body}");
    app.state.config.did_web_host = Some("pinned.example".into());
    app.rebuild_router();

    let (status, body) = admin(
        &app,
        "PUT",
        "/admin/service-identity/mode",
        json!({ "mode": "did_web" }),
    )
    .await;
    assert_eq!(status, StatusCode::NO_CONTENT, "{body}");
    assert_eq!(
        stored_mode(&app).await,
        ("did_web".into(), Some("did:web:pinned.example".into()))
    );

    // The older route keeps it when the request leaves it out.
    let (status, body) = admin(
        &app,
        "PUT",
        "/admin/service-identity",
        json!({ "mode": "did_web" }),
    )
    .await;
    assert_eq!(status, StatusCode::NO_CONTENT, "{body}");
    assert_eq!(
        stored_mode(&app).await.1,
        Some("did:web:pinned.example".into())
    );
}

/// A DID the identity has in another mode isn't a did:web's to keep.
#[tokio::test]
#[serial]
async fn the_older_route_wont_carry_a_did_into_did_web() {
    common::require_db!();
    let app = TestApp::new_with_encryption().await;
    set_identity(&app, IdentityMode::DidPlc, Some("did:plc:abc"), None).await;
    let (status, body) = admin(
        &app,
        "PUT",
        "/admin/service-identity",
        json!({ "mode": "did_web", "did": "did:plc:abc" }),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert_eq!(stored_mode(&app).await.0, "did_plc");
}

#[tokio::test]
#[serial]
async fn a_did_web_without_a_chosen_domain_follows_the_request() {
    common::require_db!();
    let app = TestApp::new_with_encryption().await;
    // The setup wizard's route checks a chosen domain as the admin API does.
    let (status, body) = admin(
        &app,
        "POST",
        "/api/setup/identity",
        json!({ "mode": "did_web", "did_web_host": "elsewhere.example" }),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");

    let (status, _) = admin(
        &app,
        "PUT",
        "/admin/service-identity/mode",
        json!({ "mode": "did_web" }),
    )
    .await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    assert_eq!(stored_mode(&app).await, ("did_web".into(), None));
    for name in ["one.example", "two.example"] {
        let (status, body) = admin(
            &app,
            "POST",
            "/admin/domains",
            json!({ "url": format!("http://{name}") }),
        )
        .await;
        assert!(status.is_success(), "{body}");
    }
    let (status, doc) = did_json(&app, "one.example").await;
    assert_eq!(status, StatusCode::OK, "{doc}");
    assert_eq!(doc["id"], "did:web:one.example");
    assert_eq!(
        did_json(&app, "two.example").await.1["id"],
        "did:web:two.example"
    );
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

    // A did:web's DID on the older route names a domain that reaches this
    // instance, as the newer route's choice does.
    for did in ["did:web:elsewhere.example", "did:plc:notweb"] {
        let (status, body) = admin(
            &app,
            "PUT",
            "/admin/service-identity",
            json!({ "mode": "did_web", "did": did }),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{did}: {body}");
    }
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
