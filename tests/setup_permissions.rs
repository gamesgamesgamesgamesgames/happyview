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

/// A note, as the attached account's sign-in writes it, returning to
/// `signer` from `attached` for the next ten minutes.
fn noted(signer: &str, attached: &str) -> String {
    happyview::setup::attach_signer_note(signer, attached, chrono::Utc::now().timestamp() + 600)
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
                &noted(&app.admin_did, attached),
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
                &noted("did:plc:nosettings", attached),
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
    let stale = happyview::setup::attach_signer_note(
        &app.admin_did,
        attached,
        chrono::Utc::now().timestamp() - 1,
    );
    let cookies = signed_cookies_header(
        &[
            (happyview::auth::COOKIE_NAME, attached),
            (happyview::setup::ATTACH_SIGNER_COOKIE, &stale),
        ],
        &app.state.cookie_key,
    );
    // Read as no note at all: nothing is returned to the admin.
    let resp = send(
        &app,
        "POST",
        "/api/setup/attach-auth/confirm",
        cookies.clone(),
        json!({ "original_did": &app.admin_did }),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::FORBIDDEN);
    assert!(!session_set_for(&resp));
    let resp = send(
        &app,
        "POST",
        "/api/setup/attach-auth/confirm",
        cookies,
        json!({}),
    )
    .await;
    assert!(!session_set_for(&resp), "no session is made");
}

fn session_set_for(resp: &axum::response::Response) -> bool {
    set_cookies(resp).iter().any(|c| {
        c.starts_with(&format!("{}=", happyview::auth::COOKIE_NAME)) && !c.contains("Max-Age=0")
    })
}

#[tokio::test]
#[serial]
async fn an_operator_verifying_their_own_account_finishes_without_a_note() {
    common::require_db!();
    let app = TestApp::new().await;
    // The admin attaches their own account: the sign-in leaves no note, and
    // the session is already theirs.
    with_attached_account(&app, &app.admin_did).await;
    for body in [json!({}), json!({ "original_did": &app.admin_did })] {
        let resp = send(
            &app,
            "POST",
            "/api/setup/attach-auth/confirm",
            app.admin_cookie(),
            body.clone(),
        )
        .await;
        assert_eq!(resp.status(), StatusCode::NO_CONTENT, "{body}");
        assert!(!session_set_for(&resp), "no session is made: {body}");
    }
    // Naming anyone else still needs a note.
    user_with(&app, "did:plc:otheradmin", &["settings:manage"]).await;
    let resp = send(
        &app,
        "POST",
        "/api/setup/attach-auth/confirm",
        app.admin_cookie(),
        json!({ "original_did": "did:plc:otheradmin" }),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::FORBIDDEN);
    assert!(!session_set_for(&resp));
}

#[tokio::test]
#[serial]
async fn a_note_counts_only_signed_for_this_account_and_in_its_form() {
    common::require_db!();
    let app = TestApp::new().await;
    let attached = "did:plc:attachedform";
    with_attached_account(&app, attached).await;
    let future = chrono::Utc::now().timestamp() + 600;
    for (what, note) in [
        (
            "for another account",
            happyview::setup::attach_signer_note(&app.admin_did, "did:plc:elsewhere", future),
        ),
        (
            "without its prefix",
            format!("{} {attached} {future}", app.admin_did),
        ),
        ("malformed", "attach-signer:".to_string()),
        (
            "with a trailing part",
            format!(
                "{} extra",
                happyview::setup::attach_signer_note(&app.admin_did, attached, future)
            ),
        ),
    ] {
        let cookies = signed_cookies_header(
            &[
                (happyview::auth::COOKIE_NAME, attached),
                (happyview::setup::ATTACH_SIGNER_COOKIE, &note),
            ],
            &app.state.cookie_key,
        );
        let resp = send(
            &app,
            "POST",
            "/api/setup/attach-auth/confirm",
            cookies,
            json!({ "original_did": &app.admin_did }),
        )
        .await;
        assert_eq!(resp.status(), StatusCode::FORBIDDEN, "{what}");
        assert!(!session_set_for(&resp), "{what}");
    }

    // A note signed with another key isn't read at all.
    let other_key = axum_extra::extract::cookie::Key::generate();
    let foreign = signed_cookies_header(
        &[(
            happyview::setup::ATTACH_SIGNER_COOKIE,
            &happyview::setup::attach_signer_note(&app.admin_did, attached, future),
        )],
        &other_key,
    );
    let session = session_cookie_header(attached, &app.state.cookie_key);
    let both = format!(
        "{}; {}",
        session.1.to_str().unwrap(),
        foreign.1.to_str().unwrap()
    );
    let resp = send(
        &app,
        "POST",
        "/api/setup/attach-auth/confirm",
        (session.0, axum::http::HeaderValue::from_str(&both).unwrap()),
        json!({ "original_did": &app.admin_did }),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::FORBIDDEN);
    assert!(!session_set_for(&resp));

    // A session that isn't the attached account's gets nothing, note or not.
    let wrong_session = signed_cookies_header(
        &[
            (happyview::auth::COOKIE_NAME, "did:plc:someoneelse"),
            (
                happyview::setup::ATTACH_SIGNER_COOKIE,
                &happyview::setup::attach_signer_note(&app.admin_did, attached, future),
            ),
        ],
        &app.state.cookie_key,
    );
    let resp = send(
        &app,
        "POST",
        "/api/setup/attach-auth/confirm",
        wrong_session,
        json!({}),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);
    assert!(!session_set_for(&resp));
}

#[tokio::test]
#[serial]
async fn signing_out_clears_a_note() {
    common::require_db!();
    let app = TestApp::new().await;
    let attached = "did:plc:attachedlogout";
    with_attached_account(&app, attached).await;
    let cookies = signed_cookies_header(
        &[
            (happyview::auth::COOKIE_NAME, &app.admin_did),
            (
                happyview::setup::ATTACH_SIGNER_COOKIE,
                &noted(&app.admin_did, attached),
            ),
        ],
        &app.state.cookie_key,
    );
    let resp = send(&app, "POST", "/auth/logout", cookies, json!({})).await;
    assert!(
        set_cookies(&resp)
            .iter()
            .any(|c| c.starts_with(&format!("{}=", happyview::setup::ATTACH_SIGNER_COOKIE))),
        "{:?}",
        set_cookies(&resp)
    );
}
