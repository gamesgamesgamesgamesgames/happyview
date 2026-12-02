mod common;

use axum::body::Body;
use axum::http::{Method, Request, StatusCode};
use http_body_util::BodyExt;
use serde_json::{Value, json};
use serial_test::serial;
use tower::ServiceExt;

use common::app::TestApp;

async fn json_body(resp: axum::response::Response) -> Value {
    let body = resp.into_body().collect().await.unwrap().to_bytes();
    serde_json::from_slice(&body).unwrap()
}

fn admin_get(
    uri: &str,
    cookie: (axum::http::HeaderName, axum::http::HeaderValue),
) -> Request<Body> {
    Request::builder()
        .uri(uri)
        .header(cookie.0, cookie.1)
        .body(Body::empty())
        .unwrap()
}

fn admin_put(
    uri: &str,
    cookie: (axum::http::HeaderName, axum::http::HeaderValue),
    body: &Value,
) -> Request<Body> {
    Request::builder()
        .method(Method::PUT)
        .uri(uri)
        .header(cookie.0, cookie.1)
        .header("content-type", "application/json")
        .body(Body::from(serde_json::to_vec(body).unwrap()))
        .unwrap()
}

fn admin_delete(
    uri: &str,
    cookie: (axum::http::HeaderName, axum::http::HeaderValue),
) -> Request<Body> {
    Request::builder()
        .method(Method::DELETE)
        .uri(uri)
        .header(cookie.0, cookie.1)
        .body(Body::empty())
        .unwrap()
}

#[tokio::test]
#[serial]
async fn space_routes_blocked_when_flag_disabled() {
    common::require_db!();
    let app = TestApp::new().await;

    let resp = app
        .router
        .clone()
        .oneshot(
            Request::builder()
                .uri("/xrpc/com.atproto.space.listSpaces")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();

    assert_eq!(resp.status(), StatusCode::NOT_FOUND);
    let body = json_body(resp).await;
    assert_eq!(body["error"], "FeatureDisabled");
}

#[tokio::test]
#[serial]
async fn space_routes_allowed_after_enabling_flag() {
    common::require_db!();
    let app = TestApp::new().await;

    // Enable the feature flag
    let resp = app
        .router
        .clone()
        .oneshot(admin_put(
            "/admin/settings/feature.spaces_enabled",
            app.admin_cookie(),
            &json!({ "value": "true" }),
        ))
        .await
        .unwrap();
    assert!(resp.status().is_success());

    // Space routes should now pass through (will get auth error, not FeatureDisabled)
    let resp = app
        .router
        .clone()
        .oneshot(
            Request::builder()
                .uri("/xrpc/com.atproto.space.listSpaces")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();

    let body = json_body(resp).await;
    assert_ne!(
        body["error"].as_str().unwrap_or(""),
        "FeatureDisabled",
        "expected request to pass through feature gate"
    );
}

#[tokio::test]
#[serial]
async fn space_routes_blocked_again_after_disabling_flag() {
    common::require_db!();
    let app = TestApp::new().await;

    // Enable
    let resp = app
        .router
        .clone()
        .oneshot(admin_put(
            "/admin/settings/feature.spaces_enabled",
            app.admin_cookie(),
            &json!({ "value": "true" }),
        ))
        .await
        .unwrap();
    assert!(resp.status().is_success());

    // Disable
    let resp = app
        .router
        .clone()
        .oneshot(admin_delete(
            "/admin/settings/feature.spaces_enabled",
            app.admin_cookie(),
        ))
        .await
        .unwrap();
    assert!(resp.status().is_success());

    // Space routes should be blocked again
    let resp = app
        .router
        .clone()
        .oneshot(
            Request::builder()
                .uri("/xrpc/com.atproto.space.listSpaces")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();

    assert_eq!(resp.status(), StatusCode::NOT_FOUND);
    let body = json_body(resp).await;
    assert_eq!(body["error"], "FeatureDisabled");
}

#[tokio::test]
#[serial]
async fn admin_feature_flags_lists_flags() {
    common::require_db!();
    let app = TestApp::new().await;

    let resp = app
        .router
        .clone()
        .oneshot(admin_get("/admin/feature-flags", app.admin_cookie()))
        .await
        .unwrap();

    assert_eq!(resp.status(), StatusCode::OK);
    let body = json_body(resp).await;
    let flags = body.as_array().expect("expected array");
    assert!(!flags.is_empty());

    let spaces_flag = flags
        .iter()
        .find(|f| f["key"] == "feature.spaces_enabled")
        .expect("spaces flag not found");
    assert_eq!(spaces_flag["enabled"], false);
    assert!(spaces_flag["name"].as_str().is_some());
    assert!(spaces_flag["description"].as_str().is_some());

    let migration_flag = flags
        .iter()
        .find(|f| f["key"] == "feature.spaces_pds_migration")
        .expect("PDS migration flag not found");
    assert_eq!(migration_flag["enabled"], false);
}

#[tokio::test]
#[serial]
async fn admin_feature_flags_reflects_enabled_state() {
    common::require_db!();
    let app = TestApp::new().await;

    // Enable the flag
    let resp = app
        .router
        .clone()
        .oneshot(admin_put(
            "/admin/settings/feature.spaces_enabled",
            app.admin_cookie(),
            &json!({ "value": "true" }),
        ))
        .await
        .unwrap();
    assert!(resp.status().is_success());

    let resp = app
        .router
        .clone()
        .oneshot(admin_get("/admin/feature-flags", app.admin_cookie()))
        .await
        .unwrap();

    assert_eq!(resp.status(), StatusCode::OK);
    let body = json_body(resp).await;
    let flags = body.as_array().unwrap();
    let spaces_flag = flags
        .iter()
        .find(|f| f["key"] == "feature.spaces_enabled")
        .unwrap();
    assert_eq!(spaces_flag["enabled"], true);
}

#[tokio::test]
#[serial]
async fn config_endpoint_includes_features() {
    common::require_db!();
    let app = TestApp::new().await;

    // Default: spaces disabled
    let resp = app
        .router
        .clone()
        .oneshot(
            Request::builder()
                .uri("/config")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();

    assert_eq!(resp.status(), StatusCode::OK);
    let body = json_body(resp).await;
    assert_eq!(body["features"]["spaces"], false);

    // Enable the flag
    let resp = app
        .router
        .clone()
        .oneshot(admin_put(
            "/admin/settings/feature.spaces_enabled",
            app.admin_cookie(),
            &json!({ "value": "true" }),
        ))
        .await
        .unwrap();
    assert!(resp.status().is_success());

    // Now config should reflect enabled
    let resp = app
        .router
        .clone()
        .oneshot(
            Request::builder()
                .uri("/config")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();

    assert_eq!(resp.status(), StatusCode::OK);
    let body = json_body(resp).await;
    assert_eq!(body["features"]["spaces"], true);
}

#[tokio::test]
#[serial]
async fn admin_feature_flags_requires_auth() {
    common::require_db!();
    let app = TestApp::new().await;

    let resp = app
        .router
        .clone()
        .oneshot(
            Request::builder()
                .uri("/admin/feature-flags")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();

    assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);
}

/// Environment variables set for one test, removed when dropped, even when
/// the test panics.
struct EnvGuard(Vec<&'static str>);

impl EnvGuard {
    fn set(vars: &[(&'static str, &str)]) -> Self {
        for (name, value) in vars {
            unsafe { std::env::set_var(name, value) };
        }
        Self(vars.iter().map(|(name, _)| *name).collect())
    }
}

impl Drop for EnvGuard {
    fn drop(&mut self) {
        for name in &self.0 {
            unsafe { std::env::remove_var(name) };
        }
    }
}

async fn put_flag(app: &TestApp, name: &str, body: &Value) -> axum::response::Response {
    app.router
        .clone()
        .oneshot(admin_put(
            &format!("/admin/feature-flags/{name}"),
            app.admin_cookie(),
            body,
        ))
        .await
        .unwrap()
}

/// The event-log rows for `subject`, as (event_type, actor_did), oldest first.
async fn flag_events(app: &TestApp, subject: &str) -> Vec<(String, Option<String>)> {
    happyview::db::query_as(&happyview::db::adapt_sql(
        "SELECT event_type, actor_did FROM happyview_event_logs \
         WHERE subject = ? AND event_type <> 'setting.updated' ORDER BY created_at, id",
        app.state.db_backend,
    ))
    .bind(subject)
    .fetch_all(&app.state.db)
    .await
    .unwrap()
}

/// A flag turned on and off through its own route takes effect, answers its
/// status, and records each change, once, with who made it.
#[tokio::test]
#[serial]
async fn a_flag_is_turned_on_and_off_and_each_change_is_recorded() {
    common::require_db!();
    let app = TestApp::new().await;
    let key = "feature.spaces_pds_migration";

    let resp = put_flag(&app, key, &json!({ "enabled": true })).await;
    assert_eq!(resp.status(), StatusCode::OK);
    let body = json_body(resp).await;
    assert_eq!(body["key"], key);
    assert_eq!(body["enabled"], true);
    assert_eq!(body["locked"], false);
    assert!(happyview::feature_flags::is_enabled(&app.state.db, key, app.state.db_backend).await);

    // Turning it on again changes nothing, and records nothing.
    let resp = put_flag(&app, key, &json!({ "enabled": true })).await;
    assert_eq!(resp.status(), StatusCode::OK);

    let resp = put_flag(&app, key, &json!({ "enabled": false })).await;
    assert_eq!(resp.status(), StatusCode::OK);
    assert_eq!(json_body(resp).await["enabled"], false);

    let events = flag_events(&app, key).await;
    let types: Vec<_> = events.iter().map(|(t, _)| t.as_str()).collect();
    assert_eq!(types, ["feature_flag.enabled", "feature_flag.disabled"]);
    assert!(events.iter().all(|(_, actor)| actor.is_some()));
}

/// The spaces flag turned on through the route opens the space routes.
#[tokio::test]
#[serial]
async fn turning_spaces_on_through_the_route_opens_the_space_routes() {
    common::require_db!();
    let app = TestApp::new().await;
    let space_route_error = || async {
        let resp = app
            .router
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/xrpc/com.atproto.space.listSpaces")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        json_body(resp).await["error"]
            .as_str()
            .unwrap_or_default()
            .to_string()
    };
    assert_eq!(space_route_error().await, "FeatureDisabled");

    let resp = put_flag(&app, "feature.spaces_enabled", &json!({ "enabled": true })).await;
    assert_eq!(resp.status(), StatusCode::OK);
    assert_ne!(space_route_error().await, "FeatureDisabled");
    let events = flag_events(&app, "feature.spaces_enabled").await;
    assert_eq!(events.len(), 1);
    assert_eq!(events[0].0, "feature_flag.enabled");

    let resp = put_flag(&app, "feature.spaces_enabled", &json!({ "enabled": false })).await;
    assert_eq!(resp.status(), StatusCode::OK);
    assert_eq!(space_route_error().await, "FeatureDisabled");
}

/// A flag changed through the settings routes logs the same events: a put,
/// and a delete back to no value.
#[tokio::test]
#[serial]
async fn a_flag_changed_through_settings_logs_the_same_events() {
    common::require_db!();
    let app = TestApp::new().await;
    let key = "feature.spaces_pds_migration";
    let resp = app
        .router
        .clone()
        .oneshot(admin_put(
            &format!("/admin/settings/{key}"),
            app.admin_cookie(),
            &json!({ "value": "true" }),
        ))
        .await
        .unwrap();
    assert!(resp.status().is_success());
    let resp = app
        .router
        .clone()
        .oneshot(admin_delete(
            &format!("/admin/settings/{key}"),
            app.admin_cookie(),
        ))
        .await
        .unwrap();
    assert!(resp.status().is_success());
    let types: Vec<_> = flag_events(&app, key)
        .await
        .into_iter()
        .map(|(t, _)| t)
        .filter(|t| t.starts_with("feature_flag."))
        .collect();
    assert_eq!(types, ["feature_flag.enabled", "feature_flag.disabled"]);
}

/// Deleting a flag's row when its environment variable turns it on leaves it
/// on, and logs nothing.
#[tokio::test]
#[serial]
async fn a_delete_that_falls_back_to_on_logs_nothing() {
    common::require_db!();
    let app = TestApp::new().await;
    let _env = EnvGuard::set(&[("FEATURE_SPACES_ENABLED", "true")]);
    let key = "feature.spaces_enabled";
    let resp = put_flag(&app, key, &json!({ "enabled": true })).await;
    assert_eq!(resp.status(), StatusCode::OK);
    let resp = app
        .router
        .clone()
        .oneshot(admin_delete(
            &format!("/admin/settings/{key}"),
            app.admin_cookie(),
        ))
        .await
        .unwrap();
    assert!(resp.status().is_success());
    let types: Vec<_> = flag_events(&app, key)
        .await
        .into_iter()
        .map(|(t, _)| t)
        .filter(|t| t.starts_with("feature_flag."))
        .collect();
    assert!(types.is_empty(), "{types:?}");
}

/// The space inspector is listed, and turning it on records the inspector's
/// own event rather than a second one.
#[tokio::test]
#[serial]
async fn the_space_inspector_is_listed_and_its_change_keeps_its_own_event() {
    common::require_db!();
    let app = TestApp::new().await;
    let key = "feature.space_inspector_enabled";
    let listed = json_body(
        app.router
            .clone()
            .oneshot(admin_get("/admin/feature-flags", app.admin_cookie()))
            .await
            .unwrap(),
    )
    .await;
    assert!(
        listed.as_array().unwrap().iter().any(|f| f["key"] == key),
        "{listed}"
    );

    let resp = put_flag(&app, key, &json!({ "enabled": true })).await;
    assert_eq!(resp.status(), StatusCode::OK);
    let types: Vec<_> = flag_events(&app, key)
        .await
        .into_iter()
        .map(|(t, _)| t)
        .collect();
    assert_eq!(types, ["space_inspector.enabled"]);
}

/// Only a flag can be changed here: an unknown name, or any other setting,
/// is refused and nothing is stored.
#[tokio::test]
#[serial]
async fn an_unknown_flag_or_another_setting_is_refused() {
    common::require_db!();
    let app = TestApp::new().await;
    for name in ["feature.no_such_flag", "logo_uri", "verbose_event_logging"] {
        let resp = put_flag(&app, name, &json!({ "enabled": true })).await;
        assert_eq!(resp.status(), StatusCode::NOT_FOUND, "{name}");
        let stored =
            happyview::admin::settings::try_get_setting(&app.state.db, name, app.state.db_backend)
                .await
                .unwrap();
        assert_eq!(stored, None, "{name}");
    }
}

/// A body that isn't `{"enabled": <bool>}` is refused.
#[tokio::test]
#[serial]
async fn a_body_without_a_boolean_is_refused() {
    common::require_db!();
    let app = TestApp::new().await;
    for body in [
        json!({ "enabled": "true" }),
        json!({}),
        json!({ "enabled": true, "value": "true" }),
    ] {
        let resp = put_flag(&app, "feature.spaces_enabled", &body).await;
        assert!(resp.status().is_client_error(), "{body}: {}", resp.status());
    }
    assert!(
        !happyview::feature_flags::is_enabled(
            &app.state.db,
            "feature.spaces_enabled",
            app.state.db_backend
        )
        .await
    );
}

/// Changing a flag needs `settings:manage`, and a session.
#[tokio::test]
#[serial]
async fn changing_a_flag_needs_settings_manage() {
    common::require_db!();
    let app = TestApp::new().await;
    let resp = app
        .router
        .clone()
        .oneshot(
            app.authed_request()
                .method(Method::POST)
                .uri("/admin/api-keys")
                .header("content-type", "application/json")
                .body(Body::from(
                    serde_json::to_vec(&json!({
                        "name": "reader",
                        "permissions": ["lexicons:read"],
                    }))
                    .unwrap(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::CREATED);
    let key = json_body(resp).await["key"].as_str().unwrap().to_string();
    let put = |auth: Option<String>| {
        let mut request = Request::builder()
            .method(Method::PUT)
            .uri("/admin/feature-flags/feature.spaces_enabled")
            .header("content-type", "application/json");
        if let Some(auth) = auth {
            request = request.header("authorization", auth);
        }
        request
            .body(Body::from(json!({ "enabled": true }).to_string()))
            .unwrap()
    };

    let resp = app
        .router
        .clone()
        .oneshot(put(Some(format!("Bearer {key}"))))
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::FORBIDDEN);
    let resp = app.router.clone().oneshot(put(None)).await.unwrap();
    assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);
    assert!(
        !happyview::feature_flags::is_enabled(
            &app.state.db,
            "feature.spaces_enabled",
            app.state.db_backend
        )
        .await
    );
}

/// A flag the hosting platform fixes is listed as locked and can't be
/// changed.
#[tokio::test]
#[serial]
async fn a_platform_fixed_flag_is_locked() {
    common::require_db!();
    let app = TestApp::new().await;
    let env = EnvGuard::set(&[
        ("PLATFORM_LOCKED_SETTINGS", "feature.spaces_enabled"),
        ("FEATURE_SPACES_ENABLED", "true"),
    ]);
    let resp = put_flag(&app, "feature.spaces_enabled", &json!({ "enabled": false })).await;
    let status = resp.status();
    let listed = json_body(
        app.router
            .clone()
            .oneshot(admin_get("/admin/feature-flags", app.admin_cookie()))
            .await
            .unwrap(),
    )
    .await;
    drop(env);
    assert_eq!(status, StatusCode::CONFLICT);
    let spaces = listed
        .as_array()
        .unwrap()
        .iter()
        .find(|f| f["key"] == "feature.spaces_enabled")
        .unwrap();
    assert_eq!(spaces["locked"], true);
    assert_eq!(spaces["enabled"], true);
}
