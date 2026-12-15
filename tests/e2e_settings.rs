mod common;

use axum::body::Body;
use axum::http::{Method, Request, StatusCode};
use http_body_util::BodyExt;
use serde_json::{Value, json};
use serial_test::serial;
use tower::ServiceExt;

use common::app::TestApp;

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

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

fn admin_post(
    uri: &str,
    cookie: (axum::http::HeaderName, axum::http::HeaderValue),
    body: &Value,
) -> Request<Body> {
    Request::builder()
        .method(Method::POST)
        .uri(uri)
        .header(cookie.0, cookie.1)
        .header("content-type", "application/json")
        .body(Body::from(serde_json::to_vec(body).unwrap()))
        .unwrap()
}

fn get_with_host(uri: &str, host: &str) -> Request<Body> {
    Request::builder()
        .uri(uri)
        .header("host", host)
        .body(Body::empty())
        .unwrap()
}

/// The kids an authorization server finds by following the metadata served
/// on `host` to its `jwks_uri`. The key set is never inlined.
async fn published_instance_kids(app: &TestApp, host: &str) -> Vec<String> {
    let resp = app
        .router
        .clone()
        .oneshot(get_with_host("/oauth-client-metadata.json", host))
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let metadata = json_body(resp).await;
    assert!(
        metadata.get("jwks").is_none(),
        "the key set must be served by reference, got {metadata}"
    );
    let jwks_uri = metadata["jwks_uri"]
        .as_str()
        .expect("a confidential client's metadata names a jwks_uri");
    let prefix = format!("https://{host}");
    let path = jwks_uri
        .strip_prefix(&prefix)
        .unwrap_or_else(|| panic!("{jwks_uri} is not served from {prefix}"));

    let resp = app
        .router
        .clone()
        .oneshot(get_with_host(path, host))
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    json_body(resp).await["keys"]
        .as_array()
        .expect("expected keys to be an array")
        .iter()
        .map(|k| {
            k["kid"]
                .as_str()
                .expect("published key missing kid")
                .to_string()
        })
        .collect()
}

async fn seed_domain(app: &TestApp, id: &str, url: &str, is_primary: bool) {
    let now = happyview::db::now_rfc3339();
    let sql = happyview::db::adapt_sql(
        "INSERT INTO happyview_domains (id, url, is_primary, created_at, updated_at) VALUES (?, ?, ?, ?, ?)",
        app.state.db_backend,
    );
    happyview::db::query(&sql)
        .bind(id)
        .bind(url)
        .bind(if is_primary { 1i32 } else { 0i32 })
        .bind(&now)
        .bind(&now)
        .execute(&app.state.db)
        .await
        .unwrap();
    app.state
        .domain_cache
        .insert(happyview::domain::Domain {
            id: id.into(),
            url: url.into(),
            is_primary,
            created_at: now.clone(),
            updated_at: now,
        })
        .await;
}

// ---------------------------------------------------------------------------
// Settings tests
// ---------------------------------------------------------------------------

#[tokio::test]
#[serial]
async fn caller_budgets_are_chosen_in_the_settings() {
    common::require_db!();
    let app = TestApp::new().await;
    let status = |app: &TestApp| {
        let router = app.router.clone();
        let cookie = app.admin_cookie();
        async move {
            let resp = router
                .oneshot(admin_get("/admin/settings/caller-budgets", cookie))
                .await
                .unwrap();
            assert_eq!(resp.status(), StatusCode::OK);
            json_body(resp).await
        }
    };
    let put = |value: &str| {
        app.router.clone().oneshot(admin_put(
            "/admin/settings/xrpc_caller_budgets",
            app.admin_cookie(),
            &json!({ "value": value }),
        ))
    };

    assert_eq!(
        status(&app).await,
        json!({ "chosen": "shared", "effective": "shared", "trusted_proxies_configured": false })
    );

    assert_eq!(
        put("sometimes").await.unwrap().status(),
        StatusCode::BAD_REQUEST
    );
    assert!(put("per_caller").await.unwrap().status().is_success());
    // Chosen, but without a trusted proxy it stays shared.
    assert_eq!(
        status(&app).await,
        json!({ "chosen": "per_caller", "effective": "shared", "trusted_proxies_configured": false })
    );
}

#[tokio::test]
#[serial]
async fn settings_crud() {
    common::require_db!();
    let app = TestApp::new().await;

    // PUT a setting
    let resp = app
        .router
        .clone()
        .oneshot(admin_put(
            "/admin/settings/app_name",
            app.admin_cookie(),
            &json!({ "value": "Test App" }),
        ))
        .await
        .unwrap();

    assert!(
        resp.status().is_success(),
        "expected success on PUT, got {}",
        resp.status()
    );

    // GET all settings and verify the entry appears with source: "database"
    let resp = app
        .router
        .clone()
        .oneshot(admin_get("/admin/settings", app.admin_cookie()))
        .await
        .unwrap();

    assert_eq!(resp.status(), StatusCode::OK);
    let json = json_body(resp).await;
    let settings = json.as_array().unwrap();
    let app_name_entry = settings
        .iter()
        .find(|s| s["key"] == "app_name")
        .expect("app_name entry not found in settings");
    assert_eq!(app_name_entry["source"], "database");

    // DELETE the setting
    let resp = app
        .router
        .clone()
        .oneshot(admin_delete("/admin/settings/app_name", app.admin_cookie()))
        .await
        .unwrap();

    assert!(
        resp.status().is_success(),
        "expected success on DELETE, got {}",
        resp.status()
    );

    // GET again and verify it's removed
    let resp = app
        .router
        .clone()
        .oneshot(admin_get("/admin/settings", app.admin_cookie()))
        .await
        .unwrap();

    assert_eq!(resp.status(), StatusCode::OK);
    let json = json_body(resp).await;
    let settings = json.as_array().unwrap();
    let app_name_entry = settings.iter().find(|s| s["key"] == "app_name");
    assert!(
        app_name_entry.is_none(),
        "app_name entry should have been deleted"
    );
}

#[tokio::test]
#[serial]
async fn a_retention_must_be_a_whole_number_of_days() {
    common::require_db!();
    let app = TestApp::new().await;
    for key in [
        "event_log_retention_days",
        "backfill_retention_days",
        "space_access_log_retention_days",
    ] {
        for good in ["0", "90", "36500", "7"] {
            let resp = app
                .router
                .clone()
                .oneshot(admin_put(
                    &format!("/admin/settings/{key}"),
                    app.admin_cookie(),
                    &json!({ "value": good }),
                ))
                .await
                .unwrap();
            assert!(
                resp.status().is_success(),
                "{key}={good:?}: {}",
                resp.status()
            );
        }
        for bad in ["-1", "a month", "1.5", "", " 7", "36501", "100000000"] {
            let resp = app
                .router
                .clone()
                .oneshot(admin_put(
                    &format!("/admin/settings/{key}"),
                    app.admin_cookie(),
                    &json!({ "value": bad }),
                ))
                .await
                .unwrap();
            assert_eq!(resp.status(), StatusCode::BAD_REQUEST, "{key}={bad:?}");
        }
        // A refused value leaves the last accepted one stored.
        let resp = app
            .router
            .clone()
            .oneshot(admin_get("/admin/settings", app.admin_cookie()))
            .await
            .unwrap();
        let json = json_body(resp).await;
        let entry = json
            .as_array()
            .unwrap()
            .iter()
            .find(|s| s["key"] == key)
            .unwrap_or_else(|| panic!("{key} not listed"));
        assert_eq!(entry["value"], "7", "{key}");
    }
}

#[tokio::test]
#[serial]
async fn a_script_budget_must_be_an_integer_inside_its_range() {
    common::require_db!();
    let app = TestApp::new().await;

    let cases = [
        (
            "script_instruction_limit",
            "1000",
            "1000000000",
            &["999", "1000000001", "4294967295"][..],
        ),
        (
            "script_wall_clock_seconds",
            "1",
            "300",
            &["0", "301", "600000"][..],
        ),
    ];
    for (key, min, max, outside) in cases {
        for bad in ["-1", "abc", "1.5", "", "1e6"].iter().chain(outside) {
            let resp = app
                .router
                .clone()
                .oneshot(admin_put(
                    &format!("/admin/settings/{key}"),
                    app.admin_cookie(),
                    &json!({ "value": bad }),
                ))
                .await
                .unwrap();
            assert_eq!(resp.status(), StatusCode::BAD_REQUEST, "{key}={bad:?}");
            let body = json_body(resp).await;
            assert_eq!(
                body["error"],
                format!("{key} must be an integer from {min} to {max}")
            );
        }

        for edge in [min, max] {
            let resp = app
                .router
                .clone()
                .oneshot(admin_put(
                    &format!("/admin/settings/{key}"),
                    app.admin_cookie(),
                    &json!({ "value": edge }),
                ))
                .await
                .unwrap();
            assert_eq!(resp.status(), StatusCode::NO_CONTENT, "{key}={edge}");
        }
    }

    let resp = app
        .router
        .clone()
        .oneshot(admin_get("/admin/settings", app.admin_cookie()))
        .await
        .unwrap();
    let entries = json_body(resp).await;
    for (key, _, max, _) in cases {
        let entry = entries
            .as_array()
            .unwrap()
            .iter()
            .find(|e| e["key"] == key)
            .unwrap_or_else(|| panic!("{key} missing from {entries}"));
        assert_eq!(entry["value"], max);
        assert_eq!(entry["source"], "database");
    }
}

/// A run reads the budget from the in-process cache and never queries for it,
/// so a change made through the settings API has to reach that cache without a
/// restart. That the cached value is what reaches an interpreter is pinned in
/// `xrpc_script_runners.rs`; spending it is the interpreter's own, and only a
/// target that loads a real one sees a run end on it.
#[tokio::test]
#[serial]
async fn a_script_budget_change_reaches_the_cache_without_restart() {
    common::require_db!();
    let app = TestApp::new().await;
    let default = app.state.script_limits.instruction_limit();

    let resp = app
        .router
        .clone()
        .oneshot(admin_put(
            "/admin/settings/script_instruction_limit",
            app.admin_cookie(),
            &json!({ "value": "1000" }),
        ))
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::NO_CONTENT);
    assert_eq!(app.state.script_limits.instruction_limit(), 1_000);

    let resp = app
        .router
        .clone()
        .oneshot(admin_delete(
            "/admin/settings/script_instruction_limit",
            app.admin_cookie(),
        ))
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::NO_CONTENT);
    assert_eq!(app.state.script_limits.instruction_limit(), default);
}

#[tokio::test]
#[serial]
async fn settings_requires_auth() {
    common::require_db!();
    let app = TestApp::new().await;

    let resp = app
        .router
        .clone()
        .oneshot(
            Request::builder()
                .uri("/admin/settings")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();

    assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);
}

#[tokio::test]
#[serial]
async fn logo_upload_and_serve() {
    common::require_db!();
    let app = TestApp::new().await;

    let boundary = "----testboundary";
    // Minimal valid 1x1 PNG
    let png_bytes: Vec<u8> = vec![
        0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A, // PNG signature
        0x00, 0x00, 0x00, 0x0D, 0x49, 0x48, 0x44, 0x52, // IHDR chunk
        0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, // 1x1
        0x08, 0x02, 0x00, 0x00, 0x00, 0x90, 0x77, 0x53, 0xDE, // 8-bit RGB
        0x00, 0x00, 0x00, 0x0C, 0x49, 0x44, 0x41, 0x54, // IDAT chunk
        0x08, 0xD7, 0x63, 0xF8, 0xCF, 0xC0, 0x00, 0x00, 0x00, 0x02, 0x00, 0x01, 0xE2, 0x21, 0xBC,
        0x33, 0x00, 0x00, 0x00, 0x00, 0x49, 0x45, 0x4E, 0x44, // IEND chunk
        0xAE, 0x42, 0x60, 0x82,
    ];
    let body = format!(
        "--{boundary}\r\nContent-Disposition: form-data; name=\"file\"; filename=\"logo.png\"\r\nContent-Type: image/png\r\n\r\n"
    );
    let mut body_bytes = body.into_bytes();
    body_bytes.extend_from_slice(&png_bytes);
    body_bytes.extend_from_slice(format!("\r\n--{boundary}--\r\n").as_bytes());

    let cookie = app.admin_cookie();
    let resp = app
        .router
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::PUT)
                .uri("/admin/settings/logo")
                .header(cookie.0, cookie.1)
                .header(
                    "content-type",
                    format!("multipart/form-data; boundary={boundary}"),
                )
                .body(Body::from(body_bytes))
                .unwrap(),
        )
        .await
        .unwrap();

    assert!(
        resp.status().is_success(),
        "expected success on logo upload, got {}",
        resp.status()
    );

    // GET /settings/logo (public route) and verify 200 with content-type: image/png
    let resp = app
        .router
        .clone()
        .oneshot(
            Request::builder()
                .uri("/settings/logo")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();

    assert_eq!(resp.status(), StatusCode::OK);
    let content_type = resp
        .headers()
        .get("content-type")
        .expect("expected content-type header")
        .to_str()
        .unwrap();
    assert!(
        content_type.contains("image/png"),
        "expected image/png content-type, got {content_type}"
    );
    // Served from this origin, an uploaded image is never sniffed or run.
    assert_eq!(resp.headers()["x-content-type-options"], "nosniff");
    assert_eq!(
        resp.headers()["content-security-policy"],
        "default-src 'none'; sandbox"
    );
    assert_eq!(resp.headers()["content-disposition"], "attachment");

    // DELETE /admin/settings/logo
    let resp = app
        .router
        .clone()
        .oneshot(admin_delete("/admin/settings/logo", app.admin_cookie()))
        .await
        .unwrap();

    assert!(
        resp.status().is_success(),
        "expected success on DELETE logo, got {}",
        resp.status()
    );

    // GET /settings/logo should now return 404
    let resp = app
        .router
        .clone()
        .oneshot(
            Request::builder()
                .uri("/settings/logo")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();

    assert_eq!(resp.status(), StatusCode::NOT_FOUND);
}

#[tokio::test]
#[serial]
async fn client_metadata_includes_settings() {
    common::require_db!();
    let app = TestApp::new().await;

    // PUT app_name setting
    let resp = app
        .router
        .clone()
        .oneshot(admin_put(
            "/admin/settings/app_name",
            app.admin_cookie(),
            &json!({ "value": "Test App" }),
        ))
        .await
        .unwrap();

    assert!(
        resp.status().is_success(),
        "expected success on PUT app_name, got {}",
        resp.status()
    );

    // GET /oauth-client-metadata.json (no auth) and verify client_name
    let resp = app
        .router
        .clone()
        .oneshot(
            Request::builder()
                .uri("/oauth-client-metadata.json")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();

    assert_eq!(resp.status(), StatusCode::OK);
    let json = json_body(resp).await;
    assert_eq!(
        json["client_name"], "Test App",
        "expected client_name to be 'Test App', got {:?}",
        json["client_name"]
    );
}

#[tokio::test]
#[serial]
async fn client_metadata_client_id_matches_path() {
    common::require_db!();
    let app = TestApp::new().await;

    let resp = app
        .router
        .clone()
        .oneshot(
            Request::builder()
                .uri("/oauth-client-metadata.json")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let json = json_body(resp).await;
    let client_id = json["client_id"].as_str().expect("client_id missing");
    assert!(
        client_id.ends_with("/oauth-client-metadata.json"),
        "client_id should end with /oauth-client-metadata.json, got {client_id}"
    );
}

#[tokio::test]
#[serial]
async fn client_metadata_client_uri_overridden_by_setting() {
    common::require_db!();
    let app = TestApp::new().await;

    let resp = app
        .router
        .clone()
        .oneshot(admin_put(
            "/admin/settings/client_uri",
            app.admin_cookie(),
            &json!({ "value": "https://example.test" }),
        ))
        .await
        .unwrap();
    assert!(resp.status().is_success());

    let resp = app
        .router
        .clone()
        .oneshot(
            Request::builder()
                .uri("/oauth-client-metadata.json")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let json = json_body(resp).await;
    assert_eq!(
        json["client_uri"], "https://example.test",
        "expected client_uri override, got {:?}",
        json["client_uri"]
    );
}

#[tokio::test]
#[serial]
async fn published_jwks_includes_current_pending_and_retiring_instance_keys() {
    common::require_db!();
    let mut app = TestApp::new_with_encryption().await;

    let seed_key = happyview::oauth::client_keys::generate_client_key("test-owner")
        .expect("generate client key");
    let seed_jwk =
        happyview::oauth::client_keys::to_atrium_jwk(&seed_key).expect("convert to atrium jwk");
    app.state.client_jwks = vec![seed_jwk];
    app.rebuild_router();

    seed_domain(&app, "primary-id", "http://127.0.0.1:0", true).await;

    let domain_url = "https://confidential.task21-fix1-test.invalid";
    let resp = app
        .router
        .clone()
        .oneshot(admin_post(
            "/admin/domains",
            app.admin_cookie(),
            &json!({ "url": domain_url }),
        ))
        .await
        .unwrap();
    assert_eq!(
        resp.status(),
        StatusCode::CREATED,
        "expected 201 creating confidential domain, got {}",
        resp.status()
    );

    let current = happyview::oauth::client_keys::generate_client_key(
        happyview::oauth::client_keys::INSTANCE_OWNER,
    )
    .expect("generate current instance key");
    happyview::oauth::client_keys::insert_key(
        &app.state.db,
        app.state.db_backend,
        app.state.config.keyring().as_ref(),
        &current,
    )
    .await
    .expect("insert current instance key");

    let mut retiring = happyview::oauth::client_keys::generate_client_key(
        happyview::oauth::client_keys::INSTANCE_OWNER,
    )
    .expect("generate retiring instance key");
    retiring.status = happyview::oauth::client_keys::KeyStatus::Retiring;
    happyview::oauth::client_keys::insert_key(
        &app.state.db,
        app.state.db_backend,
        app.state.config.keyring().as_ref(),
        &retiring,
    )
    .await
    .expect("insert retiring instance key");

    let (pending, _) = happyview::oauth::client_keys::stage_key(
        &app.state.db,
        app.state.db_backend,
        app.state.config.keyring().as_ref(),
        happyview::oauth::client_keys::INSTANCE_OWNER,
    )
    .await
    .expect("stage a pending instance key");

    let kids = published_instance_kids(&app, "confidential.task21-fix1-test.invalid").await;
    assert!(
        kids.contains(&pending.kid),
        "a pending key must be published before it signs, got {kids:?}"
    );

    assert!(
        kids.contains(&current.kid),
        "expected jwks.keys to contain the current instance kid {}, got {:?}",
        current.kid,
        kids
    );
    assert!(
        kids.contains(&retiring.kid),
        "expected jwks.keys to contain the retiring instance kid {}, got {:?}",
        retiring.kid,
        kids
    );
}

// ---------------------------------------------------------------------------
// Instance key revoke (Task 22a)
// ---------------------------------------------------------------------------

#[tokio::test]
#[serial]
async fn revoking_a_retiring_instance_key_removes_it_from_published_jwks() {
    common::require_db!();
    let mut app = TestApp::new_with_encryption().await;

    let seed_key = happyview::oauth::client_keys::generate_client_key("test-owner")
        .expect("generate client key");
    let seed_jwk =
        happyview::oauth::client_keys::to_atrium_jwk(&seed_key).expect("convert to atrium jwk");
    app.state.client_jwks = vec![seed_jwk];
    app.rebuild_router();

    seed_domain(&app, "primary-id", "http://127.0.0.1:0", true).await;

    let domain_url = "https://confidential.task22a-revoke-test.invalid";
    let resp = app
        .router
        .clone()
        .oneshot(admin_post(
            "/admin/domains",
            app.admin_cookie(),
            &json!({ "url": domain_url }),
        ))
        .await
        .unwrap();
    assert_eq!(
        resp.status(),
        StatusCode::CREATED,
        "expected 201 creating confidential domain, got {}",
        resp.status()
    );

    let current = happyview::oauth::client_keys::generate_client_key(
        happyview::oauth::client_keys::INSTANCE_OWNER,
    )
    .expect("generate current instance key");
    happyview::oauth::client_keys::insert_key(
        &app.state.db,
        app.state.db_backend,
        app.state.config.keyring().as_ref(),
        &current,
    )
    .await
    .expect("insert current instance key");

    let mut retiring = happyview::oauth::client_keys::generate_client_key(
        happyview::oauth::client_keys::INSTANCE_OWNER,
    )
    .expect("generate retiring instance key");
    retiring.status = happyview::oauth::client_keys::KeyStatus::Retiring;
    happyview::oauth::client_keys::insert_key(
        &app.state.db,
        app.state.db_backend,
        app.state.config.keyring().as_ref(),
        &retiring,
    )
    .await
    .expect("insert retiring instance key");

    // Revoke the retiring key through the real admin route.
    let resp = app
        .router
        .clone()
        .oneshot(admin_delete(
            &format!("/admin/oauth/instance-key/{}", retiring.kid),
            app.admin_cookie(),
        ))
        .await
        .unwrap();
    assert_eq!(
        resp.status(),
        StatusCode::OK,
        "expected 200 revoking a retiring key, got {}",
        resp.status()
    );
    let body = json_body(resp).await;
    assert_eq!(body["kid"], retiring.kid);
    assert_eq!(
        body["sessions_destroyed"], 0,
        "no sessions were pinned to the retiring key in this test"
    );

    let kids = published_instance_kids(&app, "confidential.task22a-revoke-test.invalid").await;
    assert!(
        !kids.contains(&retiring.kid),
        "revoked key must disappear from the published JWKS, got {:?}",
        kids
    );
    assert!(
        kids.contains(&current.kid),
        "the current key must still be published, got {:?}",
        kids
    );

    let resp = app
        .router
        .clone()
        .oneshot(admin_get("/admin/oauth/instance-key", app.admin_cookie()))
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let list = json_body(resp).await;
    let keys = list["keys"].as_array().expect("expected keys array");
    let revoked_entry = keys
        .iter()
        .find(|k| k["kid"] == retiring.kid)
        .expect("revoked key must still appear in the listing");
    assert_eq!(revoked_entry["status"], "revoked");
}

#[tokio::test]
#[serial]
async fn revoking_the_current_instance_key_is_refused_with_400() {
    common::require_db!();
    let app = TestApp::new().await;

    let current = happyview::oauth::client_keys::ensure_instance_key(
        &app.state.db,
        app.state.db_backend,
        app.state.config.keyring().as_ref(),
    )
    .await
    .expect("ensure instance key");

    let resp = app
        .router
        .clone()
        .oneshot(admin_delete(
            &format!("/admin/oauth/instance-key/{}", current.kid),
            app.admin_cookie(),
        ))
        .await
        .unwrap();
    assert_eq!(
        resp.status(),
        StatusCode::BAD_REQUEST,
        "expected 400 refusing to revoke the current key, got {}",
        resp.status()
    );

    let keys = happyview::oauth::client_keys::list_keys_for_owner(
        &app.state.db,
        app.state.db_backend,
        happyview::oauth::client_keys::INSTANCE_OWNER,
    )
    .await
    .expect("list instance keys");
    let row = keys
        .iter()
        .find(|k| k.kid == current.kid)
        .expect("current key must still exist");
    assert_eq!(
        row.status,
        happyview::oauth::client_keys::KeyStatus::Current,
        "a refused revoke must leave the key's status untouched"
    );
}

#[tokio::test]
#[serial]
async fn revoking_an_unknown_instance_key_404s() {
    common::require_db!();
    let app = TestApp::new().await;

    let resp = app
        .router
        .clone()
        .oneshot(admin_delete(
            "/admin/oauth/instance-key/not-a-real-kid",
            app.admin_cookie(),
        ))
        .await
        .unwrap();
    assert_eq!(
        resp.status(),
        StatusCode::NOT_FOUND,
        "expected 404 for an unknown kid, got {}",
        resp.status()
    );
}

#[tokio::test]
#[serial]
async fn instance_key_list_reports_per_kid_session_counts_including_zero() {
    common::require_db!();
    let app = TestApp::new().await;

    let current = happyview::oauth::client_keys::ensure_instance_key(
        &app.state.db,
        app.state.db_backend,
        app.state.config.keyring().as_ref(),
    )
    .await
    .expect("ensure instance key");

    let mut retiring = happyview::oauth::client_keys::generate_client_key(
        happyview::oauth::client_keys::INSTANCE_OWNER,
    )
    .expect("generate retiring instance key");
    retiring.status = happyview::oauth::client_keys::KeyStatus::Retiring;
    happyview::oauth::client_keys::insert_key(
        &app.state.db,
        app.state.db_backend,
        app.state.config.keyring().as_ref(),
        &retiring,
    )
    .await
    .expect("insert retiring instance key");

    // Two sessions pinned to `current`; none pinned to `retiring`.
    common::insert_oauth_session(
        &app.state.db,
        app.state.db_backend,
        "did:plc:ik-one",
        Some(&current.kid),
    )
    .await;
    common::insert_oauth_session(
        &app.state.db,
        app.state.db_backend,
        "did:plc:ik-two",
        Some(&current.kid),
    )
    .await;

    let resp = app
        .router
        .clone()
        .oneshot(admin_get("/admin/oauth/instance-key", app.admin_cookie()))
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let list = json_body(resp).await;
    let keys = list["keys"].as_array().expect("expected keys array");

    let current_entry = keys
        .iter()
        .find(|k| k["kid"] == current.kid)
        .expect("current key must appear in the listing");
    assert_eq!(current_entry["status"], "current");
    assert_eq!(current_entry["session_count"], 2);

    let retiring_entry = keys
        .iter()
        .find(|k| k["kid"] == retiring.kid)
        .expect("retiring key must appear in the listing");
    assert_eq!(retiring_entry["status"], "retiring");
    assert_eq!(
        retiring_entry["session_count"], 0,
        "a kid with no sessions must report zero, not be omitted"
    );
}

/// Clears the project layer and `APP_NAME` when dropped, so a failing
/// assertion cannot leak either into the next test.
struct ProjectLayerGuard;

impl Drop for ProjectLayerGuard {
    fn drop(&mut self) {
        happyview::config::vars::set_project_layer(Default::default());
        unsafe { std::env::remove_var("APP_NAME") };
    }
}

#[tokio::test]
#[serial]
async fn the_listing_reports_a_project_file_value_with_its_source() {
    common::require_db!();
    let app = TestApp::new().await;
    let _guard = ProjectLayerGuard;
    unsafe { std::env::remove_var("APP_NAME") };
    happyview::config::vars::set_project_layer(
        [("APP_NAME".to_string(), "From The File".to_string())].into(),
    );

    let resp = app
        .router
        .clone()
        .oneshot(admin_get("/admin/settings", app.admin_cookie()))
        .await
        .unwrap();

    assert_eq!(resp.status(), StatusCode::OK);
    let json = json_body(resp).await;
    let entry = json
        .as_array()
        .unwrap()
        .iter()
        .find(|s| s["key"] == "app_name")
        .expect("app_name entry not found in settings");
    assert_eq!(entry["value"], "From The File");
    assert_eq!(entry["source"], "project");
}

/// A setting the hosting platform fixes can't be changed or removed through
/// the settings routes, and lists with `platform` as its source.
#[tokio::test]
#[serial]
async fn a_platform_fixed_setting_is_refused_and_listed_as_the_platform() {
    common::require_db!();
    let app = TestApp::new().await;
    unsafe {
        std::env::set_var(
            "PLATFORM_LOCKED_SETTINGS",
            "space_access_log_retention_days",
        );
        std::env::set_var("SPACE_ACCESS_LOG_RETENTION_DAYS", "364");
    }

    let put = app
        .router
        .clone()
        .oneshot(admin_put(
            "/admin/settings/space_access_log_retention_days",
            app.admin_cookie(),
            &json!({ "value": "0" }),
        ))
        .await
        .unwrap()
        .status();
    let delete = app
        .router
        .clone()
        .oneshot(admin_delete(
            "/admin/settings/space_access_log_retention_days",
            app.admin_cookie(),
        ))
        .await
        .unwrap()
        .status();
    let list = json_body(
        app.router
            .clone()
            .oneshot(admin_get("/admin/settings", app.admin_cookie()))
            .await
            .unwrap(),
    )
    .await;
    unsafe {
        std::env::remove_var("PLATFORM_LOCKED_SETTINGS");
        std::env::remove_var("SPACE_ACCESS_LOG_RETENTION_DAYS");
    }

    assert_eq!(put, StatusCode::CONFLICT);
    assert_eq!(delete, StatusCode::CONFLICT);
    let entry = list
        .as_array()
        .unwrap()
        .iter()
        .find(|s| s["key"] == "space_access_log_retention_days")
        .expect("the fixed setting is listed");
    assert_eq!(entry["value"], "364");
    assert_eq!(entry["source"], "platform");
}
