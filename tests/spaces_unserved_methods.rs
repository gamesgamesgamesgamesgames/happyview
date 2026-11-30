//! A spaces method this build doesn't implement answers `MethodNotImplemented`
//! rather than being sent to its namespace's lexicon authority.

mod common;

use axum::body::Body;
use axum::http::{Request, StatusCode};
use http_body_util::BodyExt;
use serde_json::{Value, json};
use serial_test::serial;
use tower::ServiceExt;

use common::app::TestApp;

async fn json_of(resp: axum::http::Response<Body>) -> Value {
    let body = resp.into_body().collect().await.unwrap().to_bytes();
    serde_json::from_slice(&body).unwrap_or(Value::Null)
}

#[tokio::test]
#[serial]
async fn an_unserved_space_query_is_not_implemented() {
    common::require_db!();
    let app = TestApp::new().await;
    for nsid in [
        "com.atproto.space.zzzNotAMethod",
        "com.atproto.memberspace.zzzNotAMethod",
        "com.atproto.simplespace.zzzNotAMethod",
    ] {
        let req = Request::builder()
            .uri(format!(
                "/xrpc/{nsid}?space=at%3Aspace%2Fdid%3Aplc%3Ax%2Fcom.example.t%2Fk"
            ))
            .body(Body::empty())
            .unwrap();
        let resp = app.router.clone().oneshot(req).await.unwrap();
        assert_eq!(resp.status(), StatusCode::NOT_IMPLEMENTED, "{nsid}");
        assert_eq!(
            json_of(resp).await["error"],
            json!("MethodNotImplemented"),
            "{nsid}"
        );
    }
}

#[tokio::test]
#[serial]
async fn an_unserved_space_procedure_is_not_implemented() {
    common::require_db!();
    let mut app = TestApp::new().await;
    let plc_store = common::plc::setup_mock_plc(&app.mock_server).await;
    let instance_did = app.setup_did_web().await;
    let method = "com.atproto.space.zzzNotAProcedure";
    let auth = app
        .service_auth_jwt_for(
            &plc_store,
            "did:plc:unserved",
            &instance_did,
            "",
            Some(method),
        )
        .await;
    let req = Request::builder()
        .method("POST")
        .uri(format!("/xrpc/{method}"))
        .header("authorization", auth)
        .header("host", "127.0.0.1:0")
        .header("content-type", "application/json")
        .body(Body::from(
            json!({ "space": "at:space/did:plc:x/com.example.t/k", "repo": "did:plc:y" })
                .to_string(),
        ))
        .unwrap();
    let resp = app.router.clone().oneshot(req).await.unwrap();
    assert_eq!(resp.status(), StatusCode::NOT_IMPLEMENTED);
    assert_eq!(json_of(resp).await["error"], json!("MethodNotImplemented"));
}

/// The unimplemented methods HappyView forwards for spaces it doesn't host
/// answer MethodNotImplemented for one it does, or for a caller it can't
/// forward.
#[tokio::test]
#[serial]
async fn forwarded_but_unserved_space_methods_are_not_implemented() {
    common::require_db!();
    let app = TestApp::new().await;
    let (name, value) = app.admin_cookie();
    let enable = Request::builder()
        .method("PUT")
        .uri("/admin/settings/feature.spaces_enabled")
        .header(name, value)
        .header("content-type", "application/json")
        .body(Body::from(json!({ "value": "true" }).to_string()))
        .unwrap();
    assert!(
        app.router
            .clone()
            .oneshot(enable)
            .await
            .unwrap()
            .status()
            .is_success()
    );
    let space = "at:space/did:plc:x/com.example.t/k";
    for (verb, nsid) in [
        ("POST", "com.atproto.space.removeWriter"),
        ("GET", "com.atproto.space.exportSpaceMeta"),
        ("POST", "com.atproto.space.importSpaceMeta"),
        ("POST", "com.atproto.space.importRepo"),
    ] {
        let req = if verb == "GET" {
            Request::builder()
                .uri(format!("/xrpc/{nsid}?space={}", urlencoding::encode(space)))
                .body(Body::empty())
                .unwrap()
        } else {
            Request::builder()
                .method("POST")
                .uri(format!("/xrpc/{nsid}"))
                .header("content-type", "application/json")
                .body(Body::from(json!({ "space": space }).to_string()))
                .unwrap()
        };
        let resp = app.router.clone().oneshot(req).await.unwrap();
        assert_eq!(resp.status(), StatusCode::NOT_IMPLEMENTED, "{nsid}");
        assert_eq!(
            json_of(resp).await["error"],
            json!("MethodNotImplemented"),
            "{nsid}"
        );
    }
}

/// With proxying disabled, an unserved spaces method still answers
/// MethodNotImplemented, not the proxy policy's refusal.
#[tokio::test]
#[serial]
async fn an_unserved_space_method_is_not_implemented_with_proxying_disabled() {
    use happyview::proxy_config::{ProxyConfig, ProxyMode, ProxyRouting};
    common::require_db!();
    let app = TestApp::new().await;
    app.state
        .proxy_config
        .store(std::sync::Arc::new(ProxyConfig {
            mode: ProxyMode::Disabled,
            nsids: vec![],
            routing: ProxyRouting::Authority,
        }));
    let req = Request::builder()
        .uri("/xrpc/com.atproto.space.zzzNotAMethod")
        .body(Body::empty())
        .unwrap();
    let resp = app.router.clone().oneshot(req).await.unwrap();
    assert_eq!(resp.status(), StatusCode::NOT_IMPLEMENTED);
    assert_eq!(json_of(resp).await["error"], json!("MethodNotImplemented"));
}
