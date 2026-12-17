//! `happyview::run`'s boot with the providers it is given: the record source
//! starts once with a working host, core asks it for backfills, and its admin
//! routes answer under `/admin` behind the admin auth layer.

mod common;

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use axum::Json;
use axum::body::Body;
use axum::http::{Request, StatusCode};
use axum::routing::get;
use happyview::AppState;
use happyview::run::Providers;
use happyview_provider::{
    AdminCaller, BackfillError, BackfillKind, BackfillRequest, Host, ProviderError, RecordSource,
};
use http_body_util::BodyExt;
use serde_json::{Value, json};
use tower::ServiceExt;

use common::fake_storage::FakeStorage;
use common::jetstream::{self as js, MockJetstream};
use happyview::config::{Ingest, PauseReason};

const ADMIN: &str = "did:plc:runentrypointadmin";
const JOB: &str = "double-job";
const GAME: &str = "games.gamesgamesgamesgames.game";

/// A source that records what HappyView asked of it.
#[derive(Default)]
struct Double {
    starts: AtomicUsize,
    paused_starts: AtomicUsize,
    /// What `start` read back through the host after writing it.
    host_roundtrip: Mutex<Option<Option<String>>>,
    backfills: Mutex<Vec<BackfillRequest>>,
}

#[async_trait]
impl RecordSource for Double {
    fn id(&self) -> &'static str {
        "double"
    }

    fn migrations(
        &self,
        _backend: happyview_provider::db::DatabaseBackend,
    ) -> Option<&'static sqlx::migrate::Migrator> {
        None
    }

    async fn start(self: Arc<Self>, host: Arc<dyn Host>) -> Result<(), ProviderError> {
        self.starts.fetch_add(1, Ordering::SeqCst);
        host.put_setting("run_entrypoint.double", "started")
            .await
            .expect("write a setting through the host");
        let read = host.setting("run_entrypoint.double").await;
        *self.host_roundtrip.lock().unwrap() = Some(read);
        Ok(())
    }

    async fn start_paused(self: Arc<Self>, _host: Arc<dyn Host>) -> Result<(), ProviderError> {
        self.paused_starts.fetch_add(1, Ordering::SeqCst);
        Ok(())
    }

    fn admin_routes(&self) -> axum::Router {
        axum::Router::new().route(
            "/backfill",
            get(|caller: AdminCaller| async move {
                Json(json!({ "answered_by": "double", "caller": caller.did }))
            })
            .post(|| async { Json(json!({ "id": JOB })) }),
        )
    }

    async fn start_backfill(&self, req: BackfillRequest) -> Result<Option<String>, BackfillError> {
        self.backfills.lock().unwrap().push(req);
        Ok(Some(JOB.to_string()))
    }

    async fn has_backfill(&self, _collection: &str) -> bool {
        false
    }

    async fn backfill_running(&self, _collection: &str) -> bool {
        false
    }

    async fn status(&self) -> Value {
        json!({})
    }

    async fn metrics(&self) -> Vec<(String, i64)> {
        Vec::new()
    }
}

/// A served instance's configuration on its own SQLite file.
fn config(dir: &std::path::Path) -> happyview::config::Config {
    let mut config = happyview::test_support::test_config(happyview::db::DatabaseBackend::Sqlite);
    config.database_url = format!("sqlite://{}?mode=rwc", dir.join("happyview.db").display());
    config.public_url = "http://127.0.0.1:0".into();
    config.plc_url = "http://127.0.0.1:1".into();
    config.session_secret = "test-session-secret-0123456789abcdef".into();
    config.plugin_dir = dir.join("plugins");
    config
}

async fn send(state: &AppState, request: Request<Body>) -> (StatusCode, Value) {
    let response = happyview::server::router(state.clone())
        .oneshot(request)
        .await
        .expect("serve the request");
    let status = response.status();
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    (
        status,
        serde_json::from_slice(&bytes).unwrap_or(Value::Null),
    )
}

fn admin(state: &AppState, request: axum::http::request::Builder) -> axum::http::request::Builder {
    let (name, value) = common::auth::admin_cookie_header(ADMIN, &state.cookie_key);
    request.header("host", "127.0.0.1").header(name, value)
}

#[tokio::test]
async fn boot_runs_the_given_source_and_routes_backfills_and_admin_requests_to_it() {
    let dir = tempfile::tempdir().unwrap();
    let double = Arc::new(Double::default());
    let state = happyview::run::boot_for_test(
        config(dir.path()),
        Providers {
            source: double.clone(),
            storage: None,
        },
    )
    .await;

    assert_eq!(double.starts.load(Ordering::SeqCst), 1, "start runs once");
    assert_eq!(
        *double.host_roundtrip.lock().unwrap(),
        Some(Some("started".to_string())),
        "the host start was given reads back what it wrote"
    );

    // The admin auth layer stands in front of the source's routes.
    let (status, _) = send(
        &state,
        Request::get("/admin/backfill")
            .header("host", "127.0.0.1")
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);

    // The first signed-in account becomes the super user.
    let (status, body) = send(
        &state,
        admin(&state, Request::get("/admin/backfill"))
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body, json!({ "answered_by": "double", "caller": ADMIN }));

    let (status, body) = send(
        &state,
        admin(&state, Request::post("/admin/lexicons"))
            .header("content-type", "application/json")
            .body(Body::from(
                json!({
                    "lexicon_json": common::fixtures::game_record_lexicon(),
                    "backfill": true,
                })
                .to_string(),
            ))
            .unwrap(),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    assert_eq!(body["backfill_job_id"], JOB);
    assert_eq!(
        *double.backfills.lock().unwrap(),
        [BackfillRequest {
            collection: Some(GAME.into()),
            dids: Vec::new(),
            source: None,
            actor: ADMIN.into(),
            kind: BackfillKind::Automatic,
        }]
    );
}

#[tokio::test]
async fn boot_routes_claimed_collections_to_the_given_storage() {
    let dir = tempfile::tempdir().unwrap();
    let storage = Arc::new(FakeStorage::claiming(&["com.example.claimed"]).await);
    let state = happyview::run::boot_for_test(
        config(dir.path()),
        Providers {
            source: Arc::new(Double::default()),
            storage: Some(storage),
        },
    )
    .await;
    assert!(state.records.external().is_some());
}

fn paused(dir: &std::path::Path) -> happyview::config::Config {
    let mut config = config(dir);
    config.ingest = Ingest::Paused(PauseReason::Configured);
    config
}

async fn boot_with(config: happyview::config::Config, source: Arc<Double>) -> AppState {
    happyview::run::boot_for_test(
        config,
        Providers {
            source,
            storage: None,
        },
    )
    .await
}

async fn get_as_admin(state: &AppState, uri: &str) -> (StatusCode, Value) {
    send(
        state,
        admin(state, Request::get(uri)).body(Body::empty()).unwrap(),
    )
    .await
}

async fn upload_game_lexicon(state: &AppState) -> Value {
    let (status, body) = send(
        state,
        admin(state, Request::post("/admin/lexicons"))
            .header("content-type", "application/json")
            .body(Body::from(
                json!({
                    "lexicon_json": common::fixtures::game_record_lexicon(),
                    "backfill": true,
                })
                .to_string(),
            ))
            .unwrap(),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    body
}

/// Paused, boot gives the source its host without starting it, starts no
/// backfill, and serves everything else; the source's routes only read.
#[tokio::test]
async fn a_paused_boot_starts_no_source_or_backfill_and_still_serves() {
    let dir = tempfile::tempdir().unwrap();
    let double = Arc::new(Double::default());
    let state = boot_with(paused(dir.path()), double.clone()).await;

    assert_eq!(double.starts.load(Ordering::SeqCst), 0);
    assert_eq!(double.paused_starts.load(Ordering::SeqCst), 1);

    let body = upload_game_lexicon(&state).await;
    assert!(body["backfill_job_id"].is_null(), "{body}");
    assert_eq!(body["backfill_deferred"], true, "{body}");
    assert!(double.backfills.lock().unwrap().is_empty());

    let (status, body) = get_as_admin(&state, "/admin/ingest").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body, json!({ "paused": true, "reason": "configured" }));

    let (status, body) = get_as_admin(&state, "/admin/backfill").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["answered_by"], "double");
    let (status, body) = send(
        &state,
        admin(&state, Request::post("/admin/backfill"))
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");

    let (status, body) = get_as_admin(&state, "/admin/stats").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["collections"][0]["collection"], GAME);

    let (status, _) = send(
        &state,
        Request::get("/health")
            .header("host", "127.0.0.1")
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
}

/// A backfill an upload asked for while paused starts on the first boot
/// that isn't, once.
#[tokio::test]
async fn a_backfill_deferred_while_paused_starts_once_ingest_resumes() {
    let dir = tempfile::tempdir().unwrap();
    let state = boot_with(paused(dir.path()), Arc::new(Double::default())).await;
    upload_game_lexicon(&state).await;
    drop(state);

    let resumed = Arc::new(Double::default());
    let state = boot_with(config(dir.path()), resumed.clone()).await;
    assert_eq!(resumed.starts.load(Ordering::SeqCst), 1);
    assert_eq!(
        *resumed.backfills.lock().unwrap(),
        [BackfillRequest {
            collection: Some(GAME.into()),
            dids: Vec::new(),
            source: None,
            actor: ADMIN.into(),
            kind: BackfillKind::Automatic,
        }]
    );
    drop(state);

    let again = Arc::new(Double::default());
    let _state = boot_with(config(dir.path()), again.clone()).await;
    assert!(again.backfills.lock().unwrap().is_empty());
}

#[tokio::test]
async fn admin_ingest_answers_stats_readers_and_the_platform() {
    use sha2::Digest;
    const PLATFORM_KEY: &str = "hv_00000000000000000000000000ingest";
    let dir = tempfile::tempdir().unwrap();
    let mut config = config(dir.path());
    config.platform_api_key_hash = Some(hex::encode(sha2::Sha256::digest(PLATFORM_KEY.as_bytes())));
    let state = boot_with(config, Arc::new(Double::default())).await;

    let (status, body) = get_as_admin(&state, "/admin/ingest").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body, json!({ "paused": false, "reason": null }));

    let bearer = |token: &str| {
        Request::get("/admin/ingest")
            .header("host", "127.0.0.1")
            .header("authorization", format!("Bearer {token}"))
            .body(Body::empty())
            .unwrap()
    };
    let (status, body) = send(&state, bearer(PLATFORM_KEY)).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["paused"], false);

    let (status, body) = send(
        &state,
        admin(&state, Request::post("/admin/api-keys"))
            .header("content-type", "application/json")
            .body(Body::from(
                json!({ "name": "reader", "permissions": ["lexicons:read"] }).to_string(),
            ))
            .unwrap(),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    let (status, _) = send(&state, bearer(body["key"].as_str().unwrap())).await;
    assert_eq!(status, StatusCode::FORBIDDEN);

    let (status, _) = send(
        &state,
        Request::get("/admin/ingest")
            .header("host", "127.0.0.1")
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
}

/// A value `INGEST_PAUSED` can't be read as pauses ingest, and says why.
#[tokio::test]
async fn an_unreadable_ingest_paused_is_reported() {
    let dir = tempfile::tempdir().unwrap();
    let mut config = config(dir.path());
    config.ingest = Ingest::Paused(PauseReason::InvalidValue);
    let double = Arc::new(Double::default());
    let state = boot_with(config, double.clone()).await;
    assert_eq!(double.starts.load(Ordering::SeqCst), 0);

    let (status, body) = get_as_admin(&state, "/admin/ingest").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body, json!({ "paused": true, "reason": "invalid_value" }));
    assert!(
        state
            .config
            .config_errors()
            .iter()
            .any(|e| e.contains("INGEST_PAUSED")),
    );
}

fn jetstream(mock: &MockJetstream) -> Arc<happyview_source_jetstream::JetstreamSource> {
    use happyview_source_jetstream::consumer::config::{
        DRAIN_TIMEOUT, ProtocolChoice, Settings, parse_endpoint,
    };
    happyview_source_jetstream::JetstreamSource::builder()
        .settings(Settings {
            endpoint: parse_endpoint(&mock.url()),
            protocol: ProtocolChoice::Auto,
            compression: true,
            workers: 2,
            invalid_request_retry: std::time::Duration::from_millis(100),
            drain_timeout: DRAIN_TIMEOUT,
            stall_timeout: None,
        })
        .build()
}

async fn settings(state: &AppState, keys: &[&str]) -> Vec<Option<String>> {
    let mut out = Vec::new();
    for key in keys {
        out.push(happyview::admin::settings::get_setting(&state.db, key, state.db_backend).await);
    }
    out
}

const CURSOR_KEYS: [&str; 3] = ["jetstream_seq", "jetstream_cursor", "jetstream_host"];

/// A Jetstream source booted paused, with the game lexicon tracked and the
/// cursor saved at seq 10.
async fn paused_jetstream(dir: &std::path::Path, mock: &MockJetstream) -> AppState {
    let state = happyview::run::boot_for_test(
        paused(dir),
        Providers {
            source: jetstream(mock),
            storage: None,
        },
    )
    .await;
    upload_game_lexicon(&state).await;
    let witnessed = js::witnessed_us(10).to_string();
    for (key, value) in
        CURSOR_KEYS
            .into_iter()
            .zip(["10", witnessed.as_str(), mock.host().as_str()])
    {
        happyview::db::query(
            "INSERT INTO happyview_instance_settings (key, value, updated_at) VALUES (?, ?, '2026-01-01T00:00:00+00:00')",
        )
        .bind(key)
        .bind(value)
        .execute(&state.db)
        .await
        .unwrap();
    }
    state
}

async fn resume_jetstream(
    dir: &std::path::Path,
    mock: &MockJetstream,
    connections: usize,
) -> AppState {
    let state = happyview::run::boot_for_test(
        config(dir),
        Providers {
            source: jetstream(mock),
            storage: None,
        },
    )
    .await;
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
    while mock.connections().len() < connections {
        assert!(
            std::time::Instant::now() < deadline,
            "the unpaused instance made {} of {connections} connections",
            mock.connections().len()
        );
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    state
}

/// A paused instance leaves the Jetstream cursor alone and never connects,
/// while its backfill and status routes still read; unpaused and restarted,
/// it resumes from that cursor.
#[tokio::test]
async fn unpausing_resumes_jetstream_from_the_stored_cursor() {
    let dir = tempfile::tempdir().unwrap();
    let mock = MockJetstream::start().await;
    let state = paused_jetstream(dir.path(), &mock).await;
    let stored = settings(&state, &CURSOR_KEYS).await;

    let (status, body) = get_as_admin(&state, "/admin/jetstream/status").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let (status, body) = get_as_admin(&state, "/admin/backfill/status").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let (status, body) = send(
        &state,
        admin(&state, Request::post("/admin/backfill"))
            .header("content-type", "application/json")
            .body(Body::from(json!({ "collection": GAME }).to_string()))
            .unwrap(),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");

    tokio::time::sleep(std::time::Duration::from_secs(1)).await;
    assert!(mock.connections().is_empty(), "a paused instance connected");
    assert_eq!(settings(&state, &CURSOR_KEYS).await, stored);
    let (jobs,): (i64,) = happyview::db::query_as("SELECT COUNT(*) FROM happyview_backfill_jobs")
        .fetch_one(&state.db)
        .await
        .unwrap();
    assert_eq!(jobs, 0, "a paused instance started a backfill");
    drop(state);

    let _state = resume_jetstream(dir.path(), &mock, 1).await;
    assert_eq!(mock.connections()[0].param("cursor").as_deref(), Some("10"));
}

/// A pause that outlasted the Jetstream's retention resumes at the oldest
/// event it still has, and logs the gap.
#[tokio::test]
async fn unpausing_past_retention_logs_the_gap() {
    let dir = tempfile::tempdir().unwrap();
    let mock = MockJetstream::start().await;
    let state = paused_jetstream(dir.path(), &mock).await;
    drop(state);
    mock.set_retention_floor(90);

    let state = resume_jetstream(dir.path(), &mock, 2).await;
    let connections = mock.connections();
    assert_eq!(connections[0].param("cursor").as_deref(), Some("10"));
    assert_eq!(
        connections[1].param("cursor"),
        Some(js::witnessed_us(10).to_string()),
    );
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
    loop {
        let (gaps,): (i64,) = happyview::db::query_as(
            "SELECT COUNT(*) FROM happyview_event_logs WHERE event_type = 'jetstream.gap'",
        )
        .fetch_one(&state.db)
        .await
        .unwrap();
        if gaps > 0 {
            break;
        }
        assert!(std::time::Instant::now() < deadline, "no gap was logged");
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
}

/// Boot installs `HAPPYVIEW_DEFAULT_PLUGINS` in the background, after the
/// plugin runtime is up, and records what it applied.
#[tokio::test]
async fn boot_installs_the_default_plugins() {
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/lua/manifest.json"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "id": "lua", "name": "lua", "version": "1.0.0", "api_version": "2",
            "plugin_type": "library", "capabilities": [], "wasm_file": "plugin.wasm",
        })))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/lua/plugin.wasm"))
        .respond_with(ResponseTemplate::new(200).set_body_raw(
            wat::parse_str(r#"(module (memory (export "memory") 1))"#).unwrap(),
            "application/wasm",
        ))
        .mount(&server)
        .await;
    let source = format!("{}/lua/manifest.json", server.uri());

    let dir = tempfile::tempdir().unwrap();
    let mut config = config(dir.path());
    config.default_plugins = vec![source.clone()];
    let state = happyview::run::boot_for_test(
        config,
        Providers {
            source: Arc::new(Double::default()),
            storage: None,
        },
    )
    .await;

    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
    let applied = loop {
        let applied = happyview::admin::settings::get_setting(
            &state.db,
            happyview::admin::default_plugins::APPLIED_KEY,
            state.db_backend,
        )
        .await;
        if let Some(applied) = applied {
            break applied;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "the default plugin was not applied"
        );
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    };
    assert_eq!(
        serde_json::from_str::<Vec<String>>(&applied).unwrap(),
        [source]
    );
    assert!(state.plugin_registry.get("lua").await.is_some());
}

/// Variables stored before an instance had a key are encrypted by the first
/// boot that has one, and scripts still read them.
#[tokio::test]
async fn boot_encrypts_stored_script_variables() {
    let dir = tempfile::tempdir().unwrap();
    let boot = |key| {
        let mut config = config(dir.path());
        config.token_encryption_key = key;
        happyview::run::boot_for_test(
            config,
            Providers {
                source: Arc::new(Double::default()),
                storage: None,
            },
        )
    };
    let state = boot(None).await;
    happyview::db::query(
        "INSERT INTO happyview_script_variables (key, value) VALUES ('API_KEY', 'secret')",
    )
    .execute(&state.db)
    .await
    .unwrap();
    happyview::db::query(
        "INSERT INTO happyview_oauth_sessions (did, session_data) VALUES ('did:plc:a', 'session-secret')",
    )
    .execute(&state.db)
    .await
    .unwrap();

    let key = [5u8; 32];
    let state = boot(Some(key)).await;

    let (value,): (String,) = happyview::db::query_as(
        "SELECT value FROM happyview_script_variables WHERE key = 'API_KEY'",
    )
    .fetch_one(&state.db)
    .await
    .unwrap();
    assert!(!value.contains("secret"));
    let env =
        happyview::script::variables::load(&state.db, state.db_backend, Some(&key.into())).await;
    assert_eq!(env["API_KEY"], "secret");

    let (session,): (String,) = happyview::db::query_as(
        "SELECT session_data FROM happyview_oauth_sessions WHERE did = 'did:plc:a'",
    )
    .fetch_one(&state.db)
    .await
    .unwrap();
    assert!(!session.contains("session-secret"));
}

async fn boot_in(dir: &std::path::Path) -> AppState {
    happyview::run::boot_for_test(
        config(dir),
        Providers {
            source: Arc::new(Double::default()),
            storage: None,
        },
    )
    .await
}

/// Boot, and let the boot's promotion task finish its first pass, so a key
/// staged afterwards is left to the next boot rather than to that task,
/// which then sleeps for a minute.
async fn boot_and_settle(dir: &std::path::Path) -> AppState {
    let state = boot_in(dir).await;
    tokio::time::sleep(std::time::Duration::from_secs(1)).await;
    state
}

/// The kid of the instance key the boot built its clients around.
fn booted_kid(state: &AppState) -> String {
    serde_json::to_value(&state.client_jwks[0]).unwrap()["kid"]
        .as_str()
        .unwrap()
        .to_string()
}

async fn stage_instance_key_due_at(state: &AppState, at: chrono::DateTime<chrono::Utc>) -> String {
    let (staged, _) = happyview::oauth::client_keys::stage_key(
        &state.db,
        state.db_backend,
        state.config.keyring().as_ref(),
        happyview::oauth::client_keys::INSTANCE_OWNER,
    )
    .await
    .unwrap();
    happyview::db::query(&happyview::db::adapt_sql(
        "UPDATE happyview_oauth_client_keys SET activates_at = ? WHERE kid = ?",
        state.db_backend,
    ))
    .bind(at.to_rfc3339_opts(chrono::SecondsFormat::Millis, true))
    .bind(&staged.kid)
    .execute(&state.db)
    .await
    .unwrap();
    staged.kid
}

async fn instance_key_status(
    state: &AppState,
    kid: &str,
) -> Option<happyview::oauth::client_keys::KeyStatus> {
    happyview::oauth::client_keys::list_keys_for_owner(
        &state.db,
        state.db_backend,
        happyview::oauth::client_keys::INSTANCE_OWNER,
    )
    .await
    .unwrap()
    .into_iter()
    .find(|k| k.kid == kid)
    .map(|k| k.status)
}

/// A staged key that came due while the instance was down takes over before
/// the boot builds its clients, not a poll later.
#[tokio::test]
async fn boot_promotes_a_staged_key_that_came_due_while_it_was_down() {
    let dir = tempfile::tempdir().unwrap();
    let first = boot_and_settle(dir.path()).await;
    let old = booted_kid(&first);
    let staged =
        stage_instance_key_due_at(&first, chrono::Utc::now() - chrono::Duration::minutes(1)).await;

    let second = boot_in(dir.path()).await;

    assert_ne!(staged, old);
    assert_eq!(
        booted_kid(&second),
        staged,
        "the boot must build its clients around the key that is due"
    );
}

/// The boot starts the task that promotes a staged key when it comes due.
#[tokio::test]
async fn boot_starts_promoting_staged_keys_as_they_come_due() {
    let dir = tempfile::tempdir().unwrap();
    let first = boot_and_settle(dir.path()).await;
    let old = booted_kid(&first);
    let staged =
        stage_instance_key_due_at(&first, chrono::Utc::now() + chrono::Duration::seconds(2)).await;

    let second = boot_in(dir.path()).await;
    assert_eq!(booted_kid(&second), old, "not due at boot");

    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
    while instance_key_status(&second, &staged).await
        != Some(happyview::oauth::client_keys::KeyStatus::Current)
    {
        assert!(
            std::time::Instant::now() < deadline,
            "nothing promoted the staged key once it came due"
        );
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
    assert_eq!(
        instance_key_status(&second, &old).await,
        Some(happyview::oauth::client_keys::KeyStatus::Retiring)
    );
}

/// A rotation's first boot: the instance's stored keys and sessions were
/// sealed under the old key, the new key is now current and the old one is
/// `TOKEN_ENCRYPTION_KEY_PREVIOUS`. The instance boots around the same OAuth
/// client key, which it opens with the previous key, and what it stored is
/// still read. On SQLite, and on Postgres when `TEST_DATABASE_URL` names one.
#[tokio::test]
async fn boot_opens_what_the_previous_key_sealed() {
    let old = [0x31u8; 32];
    let new = [0x32u8; 32];
    for target in BootTarget::all().await {
        let boot = |current, previous| {
            let mut config = target.config();
            config.token_encryption_key = Some(current);
            config.token_encryption_key_previous = previous;
            happyview::run::boot_for_test(
                config,
                Providers {
                    source: Arc::new(Double::default()),
                    storage: None,
                },
            )
        };

        let state = boot(old, None).await;
        let kid = booted_kid(&state);
        let sealed = happyview::script::variables::seal(Some(&old.into()), "secret").unwrap();
        happyview::db::query(&happyview::db::adapt_sql(
            "INSERT INTO happyview_script_variables (key, value, encrypted, created_at) VALUES ('API_KEY', ?, ?, ?)",
            state.db_backend,
        ))
        .bind(&sealed.value)
        .bind(sealed.encrypted)
        .bind(happyview::db::now_rfc3339())
        .execute(&state.db)
        .await
        .unwrap();
        state.db.close().await;

        let state = boot(new, Some(old)).await;
        assert_eq!(booted_kid(&state), kid, "{}", target.name());
        let env = happyview::script::variables::load(
            &state.db,
            state.db_backend,
            state.config.keyring().as_ref(),
        )
        .await;
        assert_eq!(env["API_KEY"], "secret", "{}", target.name());
        state.db.close().await;
        target.finish().await;
    }
}

/// A whole rotation through boot: under the old key, then with the new key
/// current and the old one previous, which starts a re-seal; once it has
/// run, the old key is removed and the instance boots on the new key alone,
/// around the same OAuth client key, and still reads what it stored.
#[tokio::test]
async fn a_rotation_ends_with_the_old_key_removed() {
    let old = [0x41u8; 32];
    let new = [0x42u8; 32];
    for target in BootTarget::all().await {
        let boot = |current, previous| {
            let mut config = target.config();
            config.token_encryption_key = Some(current);
            config.token_encryption_key_previous = previous;
            happyview::run::boot_for_test(
                config,
                Providers {
                    source: Arc::new(Double::default()),
                    storage: None,
                },
            )
        };

        let state = boot(old, None).await;
        let kid = booted_kid(&state);
        let sealed = happyview::script::variables::seal(Some(&old.into()), "secret").unwrap();
        happyview::db::query(&happyview::db::adapt_sql(
            "INSERT INTO happyview_script_variables (key, value, encrypted, created_at) VALUES ('API_KEY', ?, ?, ?)",
            state.db_backend,
        ))
        .bind(&sealed.value)
        .bind(sealed.encrypted)
        .bind(happyview::db::now_rfc3339())
        .execute(&state.db)
        .await
        .unwrap();
        state.db.close().await;

        let state = boot(new, Some(old)).await;
        // What `run` starts once a serving instance has booted.
        let workers = happyview::jobs::worker::spawn_workers(state.clone(), 1);
        happyview::reseal::spawn_boot_check(state.clone());
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(60);
        loop {
            let keys = state.config.keyring().unwrap();
            let left: u64 = happyview::reseal::status(&state.db, state.db_backend, &keys)
                .await
                .unwrap()
                .iter()
                .map(|s| s.previous)
                .sum();
            if left == 0 {
                break;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "{}: {left} values still need the previous key",
                target.name()
            );
            tokio::time::sleep(std::time::Duration::from_millis(200)).await;
        }
        for worker in workers {
            worker.abort();
        }
        state.db.close().await;

        let state = boot(new, None).await;
        assert_eq!(booted_kid(&state), kid, "{}", target.name());
        let env = happyview::script::variables::load(
            &state.db,
            state.db_backend,
            state.config.keyring().as_ref(),
        )
        .await;
        assert_eq!(env["API_KEY"], "secret", "{}", target.name());
        state.db.close().await;
        target.finish().await;
    }
}

/// Where a boot test runs: its own SQLite file, and a scratch Postgres
/// database when `TEST_DATABASE_URL` names a Postgres server.
enum BootTarget {
    Sqlite(tempfile::TempDir),
    Postgres {
        dir: tempfile::TempDir,
        server: String,
        name: String,
        admin: sqlx::AnyPool,
    },
}

impl BootTarget {
    async fn all() -> Vec<Self> {
        let mut out = vec![Self::Sqlite(tempfile::tempdir().unwrap())];
        if let Ok(url) = std::env::var("TEST_DATABASE_URL")
            && happyview::db::DatabaseBackend::from_url(&url)
                == happyview::db::DatabaseBackend::Postgres
        {
            happyview::db::install_drivers();
            let admin = sqlx::AnyPool::connect(&url).await.unwrap();
            let name = format!("hv_boot_{}", uuid::Uuid::new_v4().simple());
            happyview::db::query(&format!("CREATE DATABASE {name}"))
                .execute(&admin)
                .await
                .unwrap();
            let (server, _) = url.rsplit_once('/').unwrap();
            out.push(Self::Postgres {
                dir: tempfile::tempdir().unwrap(),
                server: server.to_string(),
                name,
                admin,
            });
        }
        out
    }

    fn name(&self) -> &'static str {
        match self {
            Self::Sqlite(_) => "sqlite",
            Self::Postgres { .. } => "postgres",
        }
    }

    fn config(&self) -> happyview::config::Config {
        match self {
            Self::Sqlite(dir) => config(dir.path()),
            Self::Postgres {
                dir, server, name, ..
            } => {
                let mut config = config(dir.path());
                config.database_url = format!("{server}/{name}");
                config.database_backend = happyview::db::DatabaseBackend::Postgres;
                config
            }
        }
    }

    async fn finish(self) {
        if let Self::Postgres { name, admin, .. } = self {
            let _ = happyview::db::query(&format!("DROP DATABASE {name} WITH (FORCE)"))
                .execute(&admin)
                .await;
            admin.close().await;
        }
    }
}
