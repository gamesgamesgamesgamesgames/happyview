//! `GET /admin/me`: the caller's own DID and permissions, which the dashboard
//! reads to show only what the caller may do. It needs no permission of its
//! own, so a member without `users:read` can still read theirs, and it never
//! answers with anyone else's.
//!
//! Runs on in-memory SQLite, and on Postgres too when `TEST_DATABASE_URL`
//! names one.

mod common;

use axum::body::Body;
use axum::http::Request;
use happyview::AppState;
use happyview::db::{DatabaseBackend, adapt_sql};
use http_body_util::BodyExt;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use tower::ServiceExt;

const SUPER: (&str, &str) = ("user-me-super", "did:plc:mesuper");
const MEMBER: (&str, &str) = ("user-me-member", "did:plc:memember");
const OTHER: (&str, &str) = ("user-me-other", "did:plc:meother");
const MEMBER_KEY: &str = "hv_me_member_key_0123456789";

struct App {
    state: AppState,
    router: axum::Router,
}

impl App {
    async fn get(
        &self,
        auth: Option<(axum::http::HeaderName, axum::http::HeaderValue)>,
    ) -> (u16, Value) {
        let mut request = Request::builder()
            .uri("/admin/me")
            .header("host", "127.0.0.1");
        if let Some((name, value)) = auth {
            request = request.header(name, value);
        }
        let response = self
            .router
            .clone()
            .oneshot(request.body(Body::empty()).unwrap())
            .await
            .unwrap();
        let status = response.status().as_u16();
        let bytes = response.into_body().collect().await.unwrap().to_bytes();
        (
            status,
            serde_json::from_slice(&bytes).unwrap_or(Value::Null),
        )
    }

    async fn as_user(&self, did: &str) -> (u16, Value) {
        self.get(Some(common::auth::admin_cookie_header(
            did,
            &self.state.cookie_key,
        )))
        .await
    }

    async fn exec(&self, sql: &str, binds: &[&str]) {
        let sql = adapt_sql(sql, self.state.db_backend);
        let mut query = happyview::db::query(&sql);
        for bind in binds {
            query = query.bind(*bind);
        }
        query.execute(&self.state.db).await.unwrap();
    }

    async fn user(&self, (id, did): (&str, &str), is_super: bool, permissions: &[&str]) {
        self.exec("DELETE FROM happyview_api_keys WHERE user_id = ?", &[id])
            .await;
        self.exec(
            "DELETE FROM happyview_user_permissions WHERE user_id = ?",
            &[id],
        )
        .await;
        self.exec("DELETE FROM happyview_users WHERE id = ?", &[id])
            .await;
        self.exec(
            "INSERT INTO happyview_users (id, did, is_super, created_at) VALUES (?, ?, ?, ?)",
            &[
                id,
                did,
                if is_super { "1" } else { "0" },
                "2026-01-01T00:00:00+00:00",
            ],
        )
        .await;
        for permission in permissions {
            self.exec(
                "INSERT INTO happyview_user_permissions (user_id, permission, granted_at) VALUES (?, ?, ?)",
                &[id, permission, "2026-01-01T00:00:00+00:00"],
            )
            .await;
        }
    }
}

async fn app(pool: sqlx::AnyPool, backend: DatabaseBackend) -> App {
    let mut config = happyview::test_support::test_config(backend);
    config.public_url = "http://127.0.0.1:0".into();
    config.plc_url = "http://127.0.0.1:1".into();
    config.relay_url = "http://127.0.0.1:1".into();
    config.session_secret = "test-session-secret-0123456789abcdef".into();
    let state = happyview::state::state_with_pool_on(config, pool, backend);
    let router = happyview::server::router(state.clone());
    let app = App { state, router };
    app.user(SUPER, true, &[]).await;
    app.user(MEMBER, false, &["scripts:read", "lexicons:read"])
        .await;
    app.user(
        OTHER,
        false,
        &["users:read", "settings:manage", "plugins:delete"],
    )
    .await;
    app
}

fn permissions(body: &Value) -> Vec<&str> {
    body["permissions"]
        .as_array()
        .expect("permissions array")
        .iter()
        .map(|p| p.as_str().expect("permission string"))
        .collect()
}

#[tokio::test]
async fn a_member_reads_only_their_own_permissions() {
    let _lock = common::db::acquire_test_lock().await;
    for (pool, backend) in happyview::test_support::test_pools().await {
        happyview::db::migrate(&pool, backend).await;
        let app = app(pool, backend).await;

        let (status, body) = app.as_user(MEMBER.1).await;
        assert_eq!(status, 200, "{backend:?}: {body}");
        assert_eq!(
            body,
            json!({ "did": MEMBER.1, "is_super": false, "permissions": ["lexicons:read", "scripts:read"] }),
            "{backend:?}"
        );

        let (_, other) = app.as_user(OTHER.1).await;
        assert_eq!(other["did"], OTHER.1, "{backend:?}");
        assert_eq!(
            permissions(&other),
            ["plugins:delete", "settings:manage", "users:read"],
            "{backend:?}"
        );
        for theirs in permissions(&other) {
            assert!(
                !permissions(&body).contains(&theirs),
                "{backend:?}: the member's answer holds {theirs}, which only another user has"
            );
        }
    }
}

#[tokio::test]
async fn a_super_user_holds_every_permission() {
    let _lock = common::db::acquire_test_lock().await;
    for (pool, backend) in happyview::test_support::test_pools().await {
        happyview::db::migrate(&pool, backend).await;
        let app = app(pool, backend).await;

        let (status, body) = app.as_user(SUPER.1).await;
        assert_eq!(status, 200, "{backend:?}: {body}");
        assert_eq!(body["did"], SUPER.1);
        assert_eq!(body["is_super"], true);
        let held = permissions(&body);
        let mut sorted = held.clone();
        sorted.sort_unstable();
        assert_eq!(held, sorted, "{backend:?}: sorted");
        assert!(
            held.contains(&"users:read") && held.contains(&"settings:manage"),
            "{backend:?}"
        );
    }
}

#[tokio::test]
async fn an_api_key_answers_with_its_own_permissions_only() {
    let _lock = common::db::acquire_test_lock().await;
    for (pool, backend) in happyview::test_support::test_pools().await {
        happyview::db::migrate(&pool, backend).await;
        let app = app(pool, backend).await;
        let hash = hex::encode(Sha256::digest(MEMBER_KEY.as_bytes()));
        app.exec(
            "INSERT INTO happyview_api_keys (id, user_id, name, key_hash, key_prefix, permissions, created_at) VALUES (?, ?, ?, ?, ?, ?, ?)",
            &[
                "key-me-member",
                MEMBER.0,
                "scripts only",
                &hash,
                "hv_me_mem",
                r#"["scripts:read","users:read"]"#,
                "2026-01-01T00:00:00+00:00",
            ],
        )
        .await;

        let (status, body) = app
            .get(Some(common::auth::admin_auth_header(MEMBER_KEY)))
            .await;
        assert_eq!(status, 200, "{backend:?}: {body}");
        assert_eq!(body["did"], MEMBER.1);
        assert_eq!(
            permissions(&body),
            ["scripts:read"],
            "{backend:?}: a key holds no more than its owner"
        );
    }
}

#[tokio::test]
async fn it_answers_no_one_it_does_not_know() {
    let _lock = common::db::acquire_test_lock().await;
    for (pool, backend) in happyview::test_support::test_pools().await {
        happyview::db::migrate(&pool, backend).await;
        let app = app(pool, backend).await;

        let (status, body) = app.get(None).await;
        assert_eq!(status, 401, "{backend:?}: {body}");
        assert!(body.get("permissions").is_none(), "{backend:?}");

        let (status, body) = app.as_user("did:plc:menobody").await;
        assert!(
            status == 401 || status == 403,
            "{backend:?}: {status} {body}"
        );
        assert!(body.get("permissions").is_none(), "{backend:?}");
    }
}
