//! The space routes spend the XRPC rate limit, as every other XRPC method does.

mod common;

use axum::body::Body;
use axum::http::{Request, StatusCode};
use serde_json::json;
use serial_test::serial;
use tower::ServiceExt;

use common::app::TestApp;

async fn enable_spaces(app: &TestApp) {
    let (name, value) = app.admin_cookie();
    let req = Request::builder()
        .method("PUT")
        .uri("/admin/settings/feature.spaces_enabled")
        .header(name, value)
        .header("content-type", "application/json")
        .body(Body::from(json!({ "value": "true" }).to_string()))
        .unwrap();
    assert!(
        app.router
            .clone()
            .oneshot(req)
            .await
            .unwrap()
            .status()
            .is_success()
    );
}

fn get(uri: &str) -> Request<Body> {
    Request::builder().uri(uri).body(Body::empty()).unwrap()
}

/// An anonymous call spends the anonymous budget, on each space namespace.
#[tokio::test]
#[serial]
async fn anonymous_space_calls_spend_the_anonymous_budget() {
    common::require_db!();
    let space = urlencoding::encode("at:space/did:plc:ratelimited/com.example.t/k").into_owned();

    for uri in [
        format!("/xrpc/com.atproto.space.getSpace?space={space}"),
        format!("/xrpc/com.atproto.space.listRecords?space={space}"),
        format!("/xrpc/com.atproto.simplespace.getSpace?space={space}"),
        format!(
            "/xrpc/dev.happyview.space.getRecord?space={space}&repo=did:plc:x&collection=a.b.c&rkey=r"
        ),
    ] {
        // A fresh instance, and so a fresh bucket, for each method.
        let app = TestApp::new_with_encryption().await;
        enable_spaces(&app).await;
        app.state.rate_limiter.register_client_limit(
            "anonymous".into(),
            Some(1),
            Some(0.000_1),
            100,
            2.0,
        );
        let first = app.router.clone().oneshot(get(&uri)).await.unwrap();
        assert_ne!(first.status(), StatusCode::TOO_MANY_REQUESTS, "{uri}");
        assert!(first.headers().contains_key("ratelimit-limit"), "{uri}");
        let second = app.router.clone().oneshot(get(&uri)).await.unwrap();
        assert_eq!(second.status(), StatusCode::TOO_MANY_REQUESTS, "{uri}");
    }
}

/// The credential exchange charges its own budget once, not twice.
#[tokio::test]
#[serial]
async fn the_credential_exchange_is_charged_once() {
    common::require_db!();
    let app = TestApp::new_with_encryption().await;
    enable_spaces(&app).await;
    app.state.rate_limiter.register_client_limit(
        "anonymous".into(),
        Some(1),
        Some(0.000_1),
        100,
        2.0,
    );
    let req = Request::builder()
        .method("POST")
        .uri("/xrpc/com.atproto.space.authorizeSpaceSync")
        .header("content-type", "application/json")
        .body(Body::from(
            json!({ "space": "at:space/did:plc:x/com.example.t/k" }).to_string(),
        ))
        .unwrap();
    let resp = app.router.clone().oneshot(req).await.unwrap();
    assert_ne!(resp.status(), StatusCode::TOO_MANY_REQUESTS);
}
