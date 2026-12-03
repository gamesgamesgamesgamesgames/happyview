//! The setup routes that change the service identity need `settings:manage`,
//! and finishing the attached account's verification returns the session to
//! the user who began it.

mod common;

use axum::body::Body;
use axum::http::{Request, StatusCode};
use common::app::TestApp;
use happyview::db::{adapt_sql, now_rfc3339};
use happyview::testkit::app::{session_cookie_header, signed_cookies_header};
use serde_json::{Value, json};
use serial_test::serial;
use tower::ServiceExt;

/// A user who isn't super, holding only `permissions`.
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
) -> axum::response::Response {
    app.router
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
        .unwrap()
}

/// Every route that changes or exports the service identity, with a body
/// that gets past its own checks far enough to reach the permission check.
const MUTATING: &[(&str, &str)] = &[
    ("POST", "/api/setup/identity"),
    ("POST", "/api/setup/plc/register"),
    ("POST", "/api/setup/plc/request"),
    ("POST", "/api/setup/plc/submit"),
    ("POST", "/api/setup/plc/check"),
    ("GET", "/api/setup/rotation-key"),
    // Last: once setup is complete, the rest answer that it is.
    ("POST", "/api/setup/complete"),
];

#[tokio::test]
#[serial]
async fn changing_the_service_identity_needs_settings_manage() {
    common::require_db!();
    let app = TestApp::new().await;
    user_with(&app, "did:plc:viewer", &["lexicons:read"]).await;
    user_with(&app, "did:plc:settingsuser", &["settings:manage"]).await;
    let viewer = session_cookie_header("did:plc:viewer", &app.state.cookie_key);
    let manager = session_cookie_header("did:plc:settingsuser", &app.state.cookie_key);
    let body = json!({ "mode": "did_web", "token": "x" });

    for (method, path) in MUTATING {
        let refused = send(&app, method, path, viewer.clone(), body.clone()).await;
        assert_eq!(refused.status(), StatusCode::FORBIDDEN, "{method} {path}");
        // With the permission the request gets past that check, whatever its
        // own answer is.
        let allowed = send(&app, method, path, manager.clone(), body.clone()).await;
        assert_ne!(allowed.status(), StatusCode::FORBIDDEN, "{method} {path}");
    }

    // Reading the setup state stays open to any dashboard user.
    let status = send(&app, "GET", "/api/setup/status", viewer, json!({})).await;
    assert_eq!(status.status(), StatusCode::OK);
}

/// The note's value, as the sign-in writes it: the DID and when it runs out.
fn noted(did: &str) -> String {
    format!("{did} {}", chrono::Utc::now().timestamp() + 600)
}

async fn with_attached_account(app: &TestApp, attached: &str) {
    happyview::service_identity::upsert_identity(
        &app.state.db,
        app.state.db_backend,
        &happyview::service_identity::IdentityMode::AttachAccount,
        None,
        None,
        None,
        Some(attached),
    )
    .await
    .unwrap();
}

fn set_cookies(resp: &axum::response::Response) -> Vec<String> {
    resp.headers()
        .get_all("set-cookie")
        .iter()
        .filter_map(|v| v.to_str().ok().map(str::to_string))
        .collect()
}

#[tokio::test]
#[serial]
async fn confirming_the_attached_account_returns_to_the_user_who_began() {
    common::require_db!();
    let app = TestApp::new().await;
    let attached = "did:plc:attachedconfirm";
    with_attached_account(&app, attached).await;
    let cookies = signed_cookies_header(
        &[
            (happyview::auth::COOKIE_NAME, attached),
            (
                happyview::setup::ATTACH_SIGNER_COOKIE,
                &noted(&app.admin_did),
            ),
        ],
        &app.state.cookie_key,
    );
    let resp = send(
        &app,
        "POST",
        "/api/setup/attach-auth/confirm",
        cookies,
        json!({}),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::NO_CONTENT);
    let set = set_cookies(&resp);
    assert!(
        set.iter()
            .any(|c| c.starts_with(&format!("{}=", happyview::auth::COOKIE_NAME))),
        "{set:?}"
    );
    // The note is spent: its cookie is cleared.
    assert!(
        set.iter()
            .any(|c| c.starts_with(&format!("{}=", happyview::setup::ATTACH_SIGNER_COOKIE))),
        "{set:?}"
    );
}

#[tokio::test]
#[serial]
async fn confirming_without_a_noted_user_or_for_someone_else_is_refused() {
    common::require_db!();
    let app = TestApp::new().await;
    let attached = "did:plc:attachedrefuse";
    with_attached_account(&app, attached).await;
    user_with(&app, "did:plc:nosettings", &["lexicons:read"]).await;

    // No note: whatever DID the body names, nothing is restored.
    let only_session = session_cookie_header(attached, &app.state.cookie_key);
    let resp = send(
        &app,
        "POST",
        "/api/setup/attach-auth/confirm",
        only_session,
        json!({ "original_did": &app.admin_did }),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::FORBIDDEN);
    assert!(set_cookies(&resp).is_empty());

    // A note for one user, a body naming another.
    let noted = signed_cookies_header(
        &[
            (happyview::auth::COOKIE_NAME, attached),
            (
                happyview::setup::ATTACH_SIGNER_COOKIE,
                &noted("did:plc:nosettings"),
            ),
        ],
        &app.state.cookie_key,
    );
    let resp = send(
        &app,
        "POST",
        "/api/setup/attach-auth/confirm",
        noted.clone(),
        json!({ "original_did": &app.admin_did }),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::FORBIDDEN);

    // A note for a user who can't manage settings.
    let resp = send(
        &app,
        "POST",
        "/api/setup/attach-auth/confirm",
        noted,
        json!({}),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::FORBIDDEN);
}

#[tokio::test]
#[serial]
async fn a_note_past_its_time_is_refused() {
    common::require_db!();
    let app = TestApp::new().await;
    let attached = "did:plc:attachedexpired";
    with_attached_account(&app, attached).await;
    let stale = format!("{} {}", app.admin_did, chrono::Utc::now().timestamp() - 1);
    let cookies = signed_cookies_header(
        &[
            (happyview::auth::COOKIE_NAME, attached),
            (happyview::setup::ATTACH_SIGNER_COOKIE, &stale),
        ],
        &app.state.cookie_key,
    );
    let resp = send(
        &app,
        "POST",
        "/api/setup/attach-auth/confirm",
        cookies,
        json!({}),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::FORBIDDEN);
}
