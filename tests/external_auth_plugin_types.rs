//! The `/external-auth` routes answer for auth plugins only. A library or
//! interpreter installed beside them is neither listed as a sign-in provider
//! nor reachable through a provider's routes.

mod common;

use axum::body::Body;
use axum::http::Request;
use happyview::plugin::{LoadedPlugin, PluginInfo, PluginManifest, PluginSource};
use http_body_util::BodyExt;
use serde_json::{Value, json};
use serial_test::serial;
use tower::ServiceExt;

use common::app::TestApp;

/// A plugin of `plugin_type` whose module exports nothing, so any route that
/// got as far as running it would fail with a 500 rather than a 404.
fn plugin(id: &str, plugin_type: &str) -> LoadedPlugin {
    let manifest: PluginManifest = serde_json::from_value(json!({
        "id": id, "name": id, "version": "1.0.0", "api_version": "2",
        "plugin_type": plugin_type, "namespace": id, "capabilities": [],
    }))
    .unwrap();
    LoadedPlugin {
        info: PluginInfo {
            id: id.into(),
            name: id.into(),
            version: "1.0.0".into(),
            api_version: "2".into(),
            icon_url: None,
            required_secrets: vec![],
            // `connect` refuses any other auth type before running the module.
            auth_type: "api_key".into(),
            config_schema: None,
        },
        source: PluginSource::File {
            path: format!("tests/fixtures/{id}").into(),
        },
        wasm_bytes: wat::parse_str(r#"(module (memory (export "memory") 1))"#).unwrap(),
        manifest: Some(manifest),
    }
}

async fn get_status(app: &TestApp, path: &str) -> (u16, Value) {
    let cookie = app.admin_cookie();
    let req = Request::builder()
        .uri(path)
        .header(cookie.0, cookie.1)
        .body(Body::empty())
        .unwrap();
    let resp = app.router.clone().oneshot(req).await.unwrap();
    let status = resp.status().as_u16();
    let bytes = resp.into_body().collect().await.unwrap().to_bytes();
    let body = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
    (status, body)
}

#[tokio::test]
#[serial]
async fn only_auth_plugins_are_sign_in_providers() {
    common::require_db!();
    let app = TestApp::new_with_encryption().await;
    let registry = &app.state.plugin_registry;
    registry.register(plugin("kinds_auth", "auth")).await;
    registry.register(plugin("kinds_library", "library")).await;
    registry
        .register(plugin("kinds_interpreter", "interpreter"))
        .await;
    // A plugin with no manifest is an auth plugin.
    let mut bare = plugin("kinds_bare", "auth");
    bare.manifest = None;
    registry.register(bare).await;

    let providers = app.get_json("/external-auth/providers").await;
    let ids: Vec<&str> = providers
        .as_array()
        .expect("a list of providers")
        .iter()
        .filter_map(|p| p["id"].as_str())
        .collect();
    assert!(ids.contains(&"kinds_auth"), "{ids:?}");
    assert!(ids.contains(&"kinds_bare"), "{ids:?}");
    assert!(!ids.contains(&"kinds_library"), "{ids:?}");
    assert!(!ids.contains(&"kinds_interpreter"), "{ids:?}");

    for id in ["kinds_library", "kinds_interpreter"] {
        let (status, body) = get_status(
            &app,
            &format!("/external-auth/{id}/authorize?redirect_uri=https://example.com/back"),
        )
        .await;
        assert_eq!(status, 404, "authorize {id}: {body}");

        let (status, body) = app
            .post_json_status(
                &format!("/external-auth/{id}/connect"),
                json!({ "config": {} }),
            )
            .await;
        assert_eq!(status, 404, "connect {id}: {body}");

        let (status, body) = app
            .post_json_status(&format!("/external-auth/{id}/refresh"), json!({}))
            .await;
        assert_eq!(status, 404, "refresh {id}: {body}");
        assert!(
            body.to_string().contains("Plugin not found"),
            "refresh {id}: {body}"
        );
    }
}

/// How many sign-ins to `plugin_id` are waiting for their callback.
async fn pending_sign_ins(app: &TestApp, plugin_id: &str) -> i64 {
    let sql = happyview::db::adapt_sql(
        "SELECT COUNT(*) FROM happyview_external_auth_state WHERE plugin_id = ?",
        app.state.db_backend,
    );
    let (count,): (i64,) = happyview::db::query_as(&sql)
        .bind(plugin_id)
        .fetch_one(&app.state.db)
        .await
        .unwrap();
    count
}

/// An app's signed-in user: the app's client key, and a DPoP key and access
/// token for `did`. The app registered `https://test.example.com`.
async fn app_session(app: &TestApp, did: &str) -> (String, Value, String) {
    let (client_key, client_secret, _id) = app.create_api_client("confidential", None).await;
    let with_client = |uri: &str, body: Value| {
        Request::builder()
            .method("POST")
            .uri(uri)
            .header("content-type", "application/json")
            .header("host", "127.0.0.1")
            .header("x-client-key", &client_key)
            .header("x-client-secret", &client_secret)
            .body(Body::from(serde_json::to_vec(&body).unwrap()))
            .unwrap()
    };

    let resp = app
        .router
        .clone()
        .oneshot(with_client("/oauth/dpop-keys", json!({})))
        .await
        .unwrap();
    assert_eq!(resp.status(), 201);
    let bytes = resp.into_body().collect().await.unwrap().to_bytes();
    let keys: Value = serde_json::from_slice(&bytes).unwrap();

    let auth_server = wiremock::MockServer::start().await;
    wiremock::Mock::given(wiremock::matchers::path(
        "/.well-known/oauth-authorization-server",
    ))
    .respond_with(wiremock::ResponseTemplate::new(200).set_body_json(json!({
        "issuer": auth_server.uri(),
        "token_endpoint": format!("{}/oauth/token", auth_server.uri()),
    })))
    .mount(&auth_server)
    .await;
    app.mock_session_verification(did, did).await;
    app.mock_pds_names_issuer(did, &auth_server.uri()).await;
    let access_token = "return-access-token".to_string();
    let resp = app
        .router
        .clone()
        .oneshot(with_client(
            "/oauth/sessions",
            json!({
                "provision_id": keys["provision_id"],
                "did": did,
                "access_token": access_token,
                "refresh_token": "return-refresh-token",
                "scopes": "atproto",
                "pds_url": "https://pds.example.com",
                "issuer": auth_server.uri(),
            }),
        ))
        .await
        .unwrap();
    let status = resp.status();
    let bytes = resp.into_body().collect().await.unwrap().to_bytes();
    assert_eq!(status, 201, "{}", String::from_utf8_lossy(&bytes));

    (client_key, keys["dpop_key"].clone(), access_token)
}

#[tokio::test]
#[serial]
async fn a_sign_in_returns_only_to_this_instance_or_the_calling_app() {
    common::require_db!();
    let app = TestApp::new_with_encryption().await;
    app.state
        .plugin_registry
        .register(plugin("return_auth", "auth"))
        .await;
    let authorize = "/external-auth/return_auth/authorize";
    let before = pending_sign_ins(&app, "return_auth").await;

    // Signed in to HappyView itself: only this instance's own pages.
    let (status, body) = get_status(
        &app,
        &format!("{authorize}?redirect_uri=https://test.example.com/back"),
    )
    .await;
    assert_eq!(status, 400, "{body}");
    assert_eq!(pending_sign_ins(&app, "return_auth").await, before);

    get_status(
        &app,
        &format!("{authorize}?redirect_uri=http://127.0.0.1:0/settings"),
    )
    .await;
    assert_eq!(pending_sign_ins(&app, "return_auth").await, before + 1);

    // Signed in through an app: the app's registered origin as well.
    let (client_key, dpop_key, access_token) = app_session(&app, "did:plc:returner").await;
    let from_app = |redirect: &str| {
        let proof = happyview::oauth::pds_write::generate_dpop_proof(
            &dpop_key,
            "GET",
            &format!("http://127.0.0.1{authorize}"),
            &access_token,
            None,
        )
        .unwrap();
        Request::builder()
            .uri(format!("{authorize}?redirect_uri={redirect}"))
            .header("host", "127.0.0.1")
            .header("x-client-key", &client_key)
            .header("authorization", format!("DPoP {access_token}"))
            .header("dpop", proof)
            .body(Body::empty())
            .unwrap()
    };

    let resp = app
        .router
        .clone()
        .oneshot(from_app("https://other.example/back"))
        .await
        .unwrap();
    assert_eq!(resp.status(), 400);
    assert_eq!(pending_sign_ins(&app, "return_auth").await, before + 1);

    app.router
        .clone()
        .oneshot(from_app("https://test.example.com/settings/accounts"))
        .await
        .unwrap();
    assert_eq!(pending_sign_ins(&app, "return_auth").await, before + 2);
}
