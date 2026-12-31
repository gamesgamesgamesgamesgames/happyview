use atrium_identity::did::{CommonDidResolver, CommonDidResolverConfig};
use atrium_identity::handle::{AtprotoHandleResolver, AtprotoHandleResolverConfig};
use atrium_oauth::{
    AtprotoLocalhostClientMetadata, KnownScope, OAuthClientConfig, OAuthResolverConfig, Scope,
};
use axum::Router;
use axum::body::Body;
use axum::http::Request;
use base64::Engine as _;
use happyview::catalog::LexiconCatalog;
use happyview::config::Config;
use happyview::db::{DatabaseBackend, adapt_sql, now_rfc3339};
use happyview::{AppState, server};
use http_body_util::BodyExt;
use p256::elliptic_curve::sec1::ToSec1Point;
use serde_json::Value;
use tokio::sync::watch;
use tower::ServiceExt;
use wiremock::MockServer;

/// See [`TestApp::build_router`].
async fn as_dashboard(mut req: Request<Body>) -> Request<Body> {
    let headers = req.headers();
    let cookie = format!("{}=", happyview::auth::COOKIE_NAME);
    let carries_session = headers
        .get_all(axum::http::header::COOKIE)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .any(|v| {
            v.split(';')
                .any(|pair| pair.trim_start().starts_with(&cookie))
        });
    if carries_session
        && !headers.contains_key("sec-fetch-site")
        && !headers.contains_key(axum::http::header::ORIGIN)
    {
        req.headers_mut().insert(
            "sec-fetch-site",
            axum::http::HeaderValue::from_static("same-origin"),
        );
    }
    req
}

use crate::common::{db, watchdog};

pub struct TestApp {
    pub router: Router,
    pub state: AppState,
    pub mock_server: MockServer,
    pub admin_did: String,
    pub admin_token: String,
    /// The replay settings the state's Jetstream source is given; set it,
    /// then [`TestApp::rebuild_router`].
    pub archive: happyview_source_jetstream::archive::ArchiveConfig,
    /// The state's Jetstream source.
    pub jetstream: std::sync::Arc<happyview_source_jetstream::JetstreamSource>,
    _db_lock: Option<db::TestLock>,
    /// Last, so it drops after everything else the app holds.
    _alive: watchdog::Alive,
}

impl TestApp {
    pub async fn new() -> Self {
        Self::new_with_registry_config(
            happyview::plugin::official_registry::RegistryConfig::production(),
        )
        .await
    }

    pub async fn new_with_registry_config(
        registry_config: happyview::plugin::official_registry::RegistryConfig,
    ) -> Self {
        Self::build(registry_config, false, None).await
    }

    /// A [`TestApp`] whose record store delegates the collections `external`
    /// claims to it, as a managed instance's does to the shared network
    /// store. It has to be given before the router is built, because the
    /// router holds its own clone of the state.
    pub async fn new_with_external_storage(
        external: std::sync::Arc<dyn happyview_provider::RecordStorage>,
    ) -> Self {
        Self::build(
            happyview::plugin::official_registry::RegistryConfig::production(),
            false,
            Some(external),
        )
        .await
    }

    /// A [`TestApp`] whose plugin registry writes `happyview_plugins` rows, as
    /// production's does, for tests that read what an install recorded. The
    /// table is cleared first; its child tables cascade.
    pub async fn new_with_persisted_plugins(
        registry_config: happyview::plugin::official_registry::RegistryConfig,
    ) -> Self {
        Self::build(registry_config, true, None).await
    }

    async fn build(
        registry_config: happyview::plugin::official_registry::RegistryConfig,
        persist_plugins: bool,
        external: Option<std::sync::Arc<dyn happyview_provider::RecordStorage>>,
    ) -> Self {
        // Before the lock, which can wait on another test binary.
        let _alive = watchdog::Alive::new();
        let _db_lock = db::acquire_test_lock().await;
        let pool = db::test_pool().await;
        let backend = db::test_backend();
        db::truncate_all(&pool).await;
        let plugin_registry = if persist_plugins {
            happyview::db::query("DELETE FROM happyview_plugins")
                .execute(&pool)
                .await
                .expect("failed to clear happyview_plugins");
            happyview::plugin::PluginRegistry::with_db(pool.clone(), backend)
        } else {
            happyview::plugin::PluginRegistry::new()
        };

        let mock_server = MockServer::start().await;
        let mock_url = mock_server.uri();
        accept_space_did_genesis(&mock_server).await;

        let admin_did = "did:plc:testadmin".to_string();
        let admin_token = "test-admin-token".to_string();

        let config = Config {
            host: "127.0.0.1".into(),
            port: 0,
            // Real value (not the pool, which comes from `db::test_pool()`
            // above) so that code reading `config.database_url` directly —
            // e.g. `disk::report` behind `/admin/database/status` — sees a
            // file it can actually stat on SQLite. Nothing else in the
            // binary reads this field outside of `main.rs`'s own startup,
            // which `TestApp` bypasses entirely.
            database_url: std::env::var("TEST_DATABASE_URL").unwrap_or_default(),
            database_backend: backend,
            sqlite_journal_size_limit: happyview::db::DEFAULT_JOURNAL_SIZE_LIMIT,
            space_blob_max_bytes: happyview::spaces::blob_store::DEFAULT_MAX_BYTES,
            space_handoff_mailbox: None,
            public_url: "http://127.0.0.1:0".into(),
            user_agent: String::new(),
            session_secret: "test-session-secret-0123456789abcdef".into(),
            jetstream_url: "wss://jetstream1.us-east.bsky.network".into(),
            relay_url: mock_url.clone(),
            plc_url: mock_url.clone(),
            static_dir: Some("./dashboard/package/dist/embedded".into()),
            dashboard_url: None,
            base_path: None,
            app_name: None,
            logo_uri: None,
            // Space writes need this to decrypt the `#atproto_space` signing key.
            token_encryption_key: Some(db::TEST_ENCRYPTION_KEY),
            token_encryption_key_previous: None,
            // Far past what any test sends from one caller, so only a test that
            // sets its own limits meets one.
            default_rate_limit_capacity: 1_000_000,
            default_rate_limit_refill_rate: 2.0,
            trusted_proxies: Vec::new(),
            telemetry_collector_url: String::new(),
            telemetry_managed_by: None,
            plugin_cache_dir: None,
            plugin_pds_fallback: happyview::config::PdsFallback::Off,
            platform_api_key_hash: None,
            caller_assertions: None,
            management_tickets: None,
            did_web_host: None,
            management_return_origins: Vec::new(),
            job_worker_concurrency: 1,
            ingest: happyview::config::Ingest::Running,
            superadmin_did: None,
            project_root: None,
            project: None,
            plugin_dir: std::path::PathBuf::from("./plugins"),
            auto_backfill: true,
            script_env_file: None,
            default_plugins: Vec::new(),
            default_templates: Vec::new(),
        };

        let sql = adapt_sql(
            "INSERT INTO happyview_users (id, did, is_super, created_at) VALUES (?, ?, ?, ?) ON CONFLICT DO NOTHING",
            backend,
        );
        happyview::db::query(&sql)
            .bind(uuid::Uuid::new_v4().to_string())
            .bind(&admin_did)
            .bind(1_i32)
            .bind(now_rfc3339())
            .execute(&pool)
            .await
            .expect("failed to seed admin user");

        let mut state = happyview::state::state_with_pool_on(config, pool.clone(), backend);
        let project = state.project.clone();
        let lexicons = LexiconCatalog::new(project);
        lexicons
            .load_from_db(&pool)
            .await
            .expect("failed to load lexicons");

        let initial_collections = lexicons.get_record_collections().await;
        let (collections_tx, _collections_rx) = watch::channel(initial_collections);

        let atrium_http =
            std::sync::Arc::new(happyview::http_retry::HappyViewHttpClient::default());
        let did_resolver = CommonDidResolver::new(CommonDidResolverConfig {
            plc_directory_url: "https://plc.directory".into(),
            http_client: std::sync::Arc::clone(&atrium_http),
        });
        let handle_resolver = AtprotoHandleResolver::new(AtprotoHandleResolverConfig {
            dns_txt_resolver: happyview::dns::NativeDnsResolver::new(),
            http_client: atrium_http,
        });
        let oauth_pool = db::test_pool().await;
        let oauth_scopes = vec![
            Scope::Known(KnownScope::Atproto),
            Scope::Unknown("identity:*".to_string()),
        ];
        let oauth = atrium_oauth::OAuthClient::new(OAuthClientConfig {
            client_metadata: AtprotoLocalhostClientMetadata {
                redirect_uris: Some(vec!["http://127.0.0.1:0/auth/callback".into()]),
                scopes: Some(oauth_scopes.clone()),
            },
            keys: None,
            state_store: happyview::auth::oauth_store::DbStateStore::new(
                oauth_pool.clone(),
                backend,
                Some(db::TEST_ENCRYPTION_KEY.into()),
            ),
            session_store: happyview::auth::oauth_store::DbSessionStore::new(
                oauth_pool,
                backend,
                Some(db::TEST_ENCRYPTION_KEY.into()),
            ),
            resolver: OAuthResolverConfig {
                did_resolver,
                handle_resolver,
                authorization_server_metadata: Default::default(),
                protected_resource_metadata: Default::default(),
            },
            http_client: happyview::http_retry::HappyViewHttpClient::default(),
        })
        .expect("Failed to create test OAuth client");

        let domain_cache = happyview::domain::DomainCache::new();
        domain_cache
            .insert(happyview::domain::Domain {
                id: uuid::Uuid::new_v4().to_string(),
                url: "http://127.0.0.1:0".to_string(),
                is_primary: true,
                created_at: now_rfc3339(),
                updated_at: now_rfc3339(),
            })
            .await;

        state.records = happyview::record_store::RecordStore::shared(pool.clone(), backend)
            .await
            .expect("load record dictionaries");
        if let Some(external) = external {
            state.records = state.records.clone().with_external(external);
        }
        state.domain_cache = domain_cache;
        state.lexicons = lexicons;
        state.collections_tx = collections_tx;
        state.oauth = std::sync::Arc::new(happyview::auth::OAuthClientRegistry::new(
            std::sync::Arc::new(oauth),
            Some(db::TEST_ENCRYPTION_KEY.into()),
        ));
        state.linked_repos_client = std::sync::Arc::new(
            happyview::linked_repos::client::build(
                "https://plc.directory",
                "http://127.0.0.1:0/oauth-client-metadata.json",
                "http://127.0.0.1:0",
                "http://127.0.0.1:0/auth/callback".into(),
                true,
                oauth_scopes,
                happyview::auth::oauth_store::DbStateStore::new(
                    pool.clone(),
                    backend,
                    Some(db::TEST_ENCRYPTION_KEY.into()),
                ),
                pool.clone(),
                backend,
                None,
                Some(db::TEST_ENCRYPTION_KEY.into()),
            )
            .expect("Failed to create test linked-repo OAuth client"),
        );
        state.plugin_registry = std::sync::Arc::new(plugin_registry);
        state.official_registry_config = registry_config;

        if let Some(key) = state.config.token_encryption_key.as_ref() {
            db::provision_space_signing_key(&state.db, state.db_backend, key).await;
        }

        // The source holds the state it works on: give it this one, as
        // changed above.
        let archive = happyview_source_jetstream::archive::ArchiveConfig::default();
        let jetstream = happyview::host::attach_jetstream(&mut state, archive.clone());
        let router = Self::build_router(&state);

        Self {
            router,
            state,
            mock_server,
            admin_did,
            _db_lock,
            admin_token,
            archive,
            jetstream,
            _alive,
        }
    }

    /// The instance's router, as the dashboard's own browser reaches it: a
    /// request carrying the session cookie and no fetch metadata is sent as
    /// `Sec-Fetch-Site: same-origin`, because outside `/admin` the cookie
    /// counts only on a same-origin request and a test request has no
    /// browser to say so. A test about fetch metadata sends its own headers,
    /// or uses [`TestApp::unmarked_router`] to send none.
    fn build_router(state: &AppState) -> axum::Router {
        happyview::testkit::app::router(state).layer(axum::middleware::map_request(as_dashboard))
    }

    /// The instance's router with nothing added to a request.
    pub fn unmarked_router(&self) -> axum::Router {
        happyview::testkit::app::router(&self.state)
    }

    pub fn rebuild_router(&mut self) {
        self.jetstream = happyview::host::attach_jetstream(&mut self.state, self.archive.clone());
        self.router = Self::build_router(&self.state);
    }

    pub async fn new_with_base_path(base_path: &str) -> Self {
        let mut app = Self::new().await;
        app.state.config.base_path = Some(base_path.to_string());
        app.rebuild_router();
        app
    }

    /// Point this app at a real PLC directory and the PDSes registered in it,
    /// with a loopback OAuth client that may request `scopes`.
    ///
    /// For end-to-end tests against a live stack: OAuth, DID resolution and
    /// PDS calls all go to real servers instead of the mock.
    pub fn point_at_real_identity(&mut self, plc_url: &str, scopes: &[&str]) {
        let backend = self.state.db_backend;
        let http = std::sync::Arc::new(happyview::http_retry::HappyViewHttpClient::default());
        // One store, shared: `/auth/login` reads back the state key the client
        // just stored through `oauth_state_store`.
        let state_store = happyview::auth::oauth_store::DbStateStore::new(
            self.state.db.clone(),
            backend,
            Some(db::TEST_ENCRYPTION_KEY.into()),
        );
        let scopes: Vec<Scope> = scopes
            .iter()
            .map(|s| match *s {
                "atproto" => Scope::Known(KnownScope::Atproto),
                other => Scope::Unknown(other.to_string()),
            })
            .collect();

        let oauth = atrium_oauth::OAuthClient::new(OAuthClientConfig {
            client_metadata: AtprotoLocalhostClientMetadata {
                redirect_uris: Some(vec!["http://127.0.0.1/auth/callback".into()]),
                scopes: Some(scopes),
            },
            keys: None,
            state_store: state_store.clone(),
            session_store: happyview::auth::oauth_store::DbSessionStore::new(
                self.state.db.clone(),
                backend,
                Some(db::TEST_ENCRYPTION_KEY.into()),
            ),
            resolver: OAuthResolverConfig {
                did_resolver: CommonDidResolver::new(CommonDidResolverConfig {
                    plc_directory_url: plc_url.to_string(),
                    http_client: std::sync::Arc::clone(&http),
                }),
                handle_resolver: AtprotoHandleResolver::new(AtprotoHandleResolverConfig {
                    dns_txt_resolver: happyview::dns::NativeDnsResolver::new(),
                    http_client: http,
                }),
                authorization_server_metadata: Default::default(),
                protected_resource_metadata: Default::default(),
            },
            http_client: happyview::http_retry::HappyViewHttpClient::default(),
        })
        .expect("failed to create loopback OAuth client");

        self.state.config.plc_url = plc_url.to_string();
        self.state.oauth = std::sync::Arc::new(happyview::auth::OAuthClientRegistry::new(
            std::sync::Arc::new(oauth),
            Some(db::TEST_ENCRYPTION_KEY.into()),
        ));
        self.state.oauth_state_store = state_store;
        self.rebuild_router();
    }

    pub async fn new_with_encryption() -> Self {
        let mut app = Self::new().await;
        app.state.config.token_encryption_key = Some(db::TEST_ENCRYPTION_KEY);
        app.rebuild_router();
        app
    }

    /// Put the instance into the "insecure SESSION_SECRET" state, in which
    /// cookie-based auth is disabled (C3). Other auth is unaffected.
    pub fn set_insecure_session_secret(&mut self) {
        self.state.config.session_secret = String::new();
        self.rebuild_router();
    }

    /// Create an API client in the database for testing.
    /// Returns (client_key, client_secret, api_client_id).
    pub async fn create_api_client(
        &self,
        client_type: &str,
        allowed_origins: Option<Vec<String>>,
    ) -> (String, String, String) {
        use happyview::db::{adapt_sql, now_rfc3339};
        use rand::Rng;
        use sha2::{Digest, Sha256};

        let mut key_bytes = [0u8; 16];
        rand::rng().fill_bytes(&mut key_bytes);
        let client_key = format!("hvc_{}", hex::encode(key_bytes));

        let mut secret_bytes = [0u8; 32];
        rand::rng().fill_bytes(&mut secret_bytes);
        let client_secret = format!("hvs_{}", hex::encode(secret_bytes));
        let secret_hash = hex::encode(Sha256::digest(client_secret.as_bytes()));

        let id = uuid::Uuid::new_v4().to_string();
        let now = now_rfc3339();
        let origins_json = allowed_origins
            .as_ref()
            .map(|o| serde_json::to_string(o).unwrap_or_else(|_| "[]".to_string()));

        let sql = adapt_sql(
            "INSERT INTO happyview_api_clients (id, client_key, client_secret_hash, name, client_id_url, client_uri, redirect_uris, scopes, client_type, allowed_origins, is_active, created_by, created_at, updated_at) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, 1, ?, ?, ?)",
            self.state.db_backend,
        );

        happyview::db::query(&sql)
            .bind(&id)
            .bind(&client_key)
            .bind(&secret_hash)
            .bind("test-client")
            .bind(format!("https://test.example.com/oauth/{}", &id[..8]))
            .bind("https://test.example.com")
            .bind("[]")
            .bind("atproto")
            .bind(client_type)
            .bind(&origins_json)
            .bind(&self.admin_did)
            .bind(&now)
            .bind(&now)
            .execute(&self.state.db)
            .await
            .expect("failed to create test API client");

        let secret_sql = adapt_sql(
            "INSERT INTO happyview_api_client_secrets (id, client_id, label, secret_hash, created_at) VALUES (?, ?, 'Original', ?, ?)",
            self.state.db_backend,
        );
        happyview::db::query(&secret_sql)
            .bind(uuid::Uuid::new_v4().to_string())
            .bind(&id)
            .bind(&secret_hash)
            .bind(&now)
            .execute(&self.state.db)
            .await
            .expect("failed to create test API client secret");

        (client_key, client_secret, id)
    }

    /// Build a Cookie header that authenticates as the admin user.
    pub fn admin_cookie(&self) -> (axum::http::HeaderName, axum::http::HeaderValue) {
        crate::common::auth::admin_cookie_header(&self.admin_did, &self.state.cookie_key)
    }

    /// Return a `Request::builder()` pre-configured with the admin auth cookie.
    pub fn authed_request(&self) -> axum::http::request::Builder {
        let cookie = self.admin_cookie();
        Request::builder().header(cookie.0, cookie.1)
    }

    pub async fn setup_did_web(&mut self) -> String {
        use p256::ecdsa::SigningKey;
        use rand::Rng;

        let encryption_key = [0x42u8; 32];
        self.state.config.token_encryption_key = Some(encryption_key);

        let mut key_bytes = [0u8; 32];
        rand::rng().fill_bytes(&mut key_bytes);
        let signing_key = SigningKey::from_slice(&key_bytes[..]).unwrap();
        let private_bytes = signing_key.to_bytes();
        let encrypted = happyview::plugin::encryption::encrypt(&encryption_key, &private_bytes)
            .expect("encryption failed");
        let enc_b64 = base64::engine::general_purpose::STANDARD.encode(encrypted);

        let url = &self.state.config.public_url;
        let host = url
            .strip_prefix("https://")
            .or_else(|| url.strip_prefix("http://"))
            .unwrap_or(url);
        let did = format!("did:web:{}", host.replace(':', "%3A"));

        happyview::service_identity::upsert_identity(
            &self.state.db,
            self.state.db_backend,
            &happyview::service_identity::IdentityMode::DidWeb,
            None,
            Some(&enc_b64),
            None,
            None,
        )
        .await
        .expect("failed to upsert service identity");

        happyview::service_identity::mark_setup_complete(&self.state.db, self.state.db_backend)
            .await
            .expect("failed to mark setup complete");

        self.rebuild_router();

        did
    }

    pub async fn create_service_entry(
        &self,
        fragment_id: &str,
        service_type: &str,
        access_mode: &str,
    ) -> i64 {
        let entry = happyview::service_entries::create_entry(
            &self.state.db,
            self.state.db_backend,
            &happyview::service_entries::CreateServiceEntry {
                fragment_id: fragment_id.to_string(),
                service_type: service_type.to_string(),
            },
        )
        .await
        .expect("failed to create service entry");

        if access_mode != "all" {
            happyview::service_entries::update_entry(
                &self.state.db,
                self.state.db_backend,
                entry.id,
                &happyview::service_entries::UpdateServiceEntry {
                    fragment_id: None,
                    service_type: None,
                    access_mode: Some(access_mode.to_string()),
                },
            )
            .await
            .expect("failed to update service entry access mode");
        }

        entry.id
    }

    pub async fn add_entry_xrpcs(&self, entry_id: i64, xrpcs: &[&str]) {
        let xrpc_strings: Vec<String> = xrpcs.iter().map(|s| s.to_string()).collect();
        happyview::service_entries::add_entry_xrpcs(
            &self.state.db,
            self.state.db_backend,
            entry_id,
            &xrpc_strings,
        )
        .await
        .expect("failed to add entry xrpcs");
    }

    /// A service-auth token bound to `lxm`, the method it will call.
    pub async fn service_auth_jwt(
        &self,
        plc_store: &crate::common::plc::PlcStore,
        issuer_did: &str,
        instance_did: &str,
        aud_fragment: &str,
        lxm: &str,
    ) -> String {
        self.service_auth_jwt_for(plc_store, issuer_did, instance_did, aud_fragment, Some(lxm))
            .await
    }

    /// A service-auth token bound to one XRPC method through `lxm`, or to
    /// none when `lxm` is `None`.
    pub async fn service_auth_jwt_for(
        &self,
        plc_store: &crate::common::plc::PlcStore,
        issuer_did: &str,
        instance_did: &str,
        aud_fragment: &str,
        lxm: Option<&str>,
    ) -> String {
        use base64::Engine;
        use base64::engine::general_purpose::URL_SAFE_NO_PAD;
        use p256::ecdsa::{SigningKey, signature::Signer};
        use rand::Rng;

        let mut key_bytes = [0u8; 32];
        rand::rng().fill_bytes(&mut key_bytes);
        let signing_key = SigningKey::from_slice(&key_bytes[..]).unwrap();
        let public_key = signing_key.verifying_key();
        let compressed = public_key.to_sec1_point(true);

        let did_doc = crate::common::plc::test_did_document(issuer_did, compressed.as_bytes());
        plc_store
            .write()
            .await
            .insert(issuer_did.to_string(), did_doc);

        let header = serde_json::json!({"alg": "ES256"});
        let mut payload = serde_json::json!({
            "iss": issuer_did,
            "aud": format!("{}{}", instance_did, aud_fragment),
            "exp": chrono::Utc::now().timestamp() as u64 + 60,
        });
        if let Some(lxm) = lxm {
            payload["lxm"] = serde_json::json!(lxm);
        }

        let header_b64 = URL_SAFE_NO_PAD.encode(serde_json::to_vec(&header).unwrap());
        let payload_b64 = URL_SAFE_NO_PAD.encode(serde_json::to_vec(&payload).unwrap());
        let message = format!("{}.{}", header_b64, payload_b64);

        let signature: p256::ecdsa::Signature = signing_key.sign(message.as_bytes());
        let sig_b64 = URL_SAFE_NO_PAD.encode(signature.to_bytes());

        format!("Bearer {}.{}.{}", header_b64, payload_b64, sig_b64)
    }

    pub async fn setup_not_exposed(&mut self) {
        happyview::service_identity::upsert_identity(
            &self.state.db,
            self.state.db_backend,
            &happyview::service_identity::IdentityMode::NotExposed,
            None,
            None,
            None,
            None,
        )
        .await
        .expect("failed to upsert not_exposed identity");

        happyview::service_identity::mark_setup_complete(&self.state.db, self.state.db_backend)
            .await
            .expect("failed to mark setup complete");

        self.rebuild_router();
    }

    pub async fn setup_did_plc(&mut self) -> String {
        use p256::ecdsa::SigningKey;
        use rand::Rng;

        let encryption_key = [0x42u8; 32];
        self.state.config.token_encryption_key = Some(encryption_key);

        let mut key_bytes = [0u8; 32];
        rand::rng().fill_bytes(&mut key_bytes);
        let signing_key = SigningKey::from_slice(&key_bytes[..]).unwrap();
        let private_bytes = signing_key.to_bytes();
        let encrypted = happyview::plugin::encryption::encrypt(&encryption_key, &private_bytes)
            .expect("encryption failed");
        let enc_b64 = base64::engine::general_purpose::STANDARD.encode(encrypted);

        let did = "did:plc:testinstance".to_string();

        happyview::service_identity::upsert_identity(
            &self.state.db,
            self.state.db_backend,
            &happyview::service_identity::IdentityMode::DidPlc,
            Some(&did),
            Some(&enc_b64),
            None,
            None,
        )
        .await
        .expect("failed to upsert did:plc identity");

        happyview::service_identity::mark_setup_complete(&self.state.db, self.state.db_backend)
            .await
            .expect("failed to mark setup complete");

        self.rebuild_router();

        did
    }

    pub async fn raw_service_auth_jwt(
        &self,
        plc_store: &crate::common::plc::PlcStore,
        issuer_did: &str,
        aud: &str,
        exp: u64,
    ) -> String {
        use base64::Engine;
        use base64::engine::general_purpose::URL_SAFE_NO_PAD;
        use p256::ecdsa::{SigningKey, signature::Signer};
        use rand::Rng;

        let mut key_bytes = [0u8; 32];
        rand::rng().fill_bytes(&mut key_bytes);
        let signing_key = SigningKey::from_slice(&key_bytes[..]).unwrap();
        let public_key = signing_key.verifying_key();
        let compressed = public_key.to_sec1_point(true);

        let did_doc = crate::common::plc::test_did_document(issuer_did, compressed.as_bytes());
        plc_store
            .write()
            .await
            .insert(issuer_did.to_string(), did_doc);

        let header = serde_json::json!({"alg": "ES256"});
        let payload = serde_json::json!({
            "iss": issuer_did,
            "aud": aud,
            "exp": exp,
        });

        let header_b64 = URL_SAFE_NO_PAD.encode(serde_json::to_vec(&header).unwrap());
        let payload_b64 = URL_SAFE_NO_PAD.encode(serde_json::to_vec(&payload).unwrap());
        let message = format!("{}.{}", header_b64, payload_b64);

        let signature: p256::ecdsa::Signature = signing_key.sign(message.as_bytes());
        let sig_b64 = URL_SAFE_NO_PAD.encode(signature.to_bytes());

        format!("Bearer {}.{}.{}", header_b64, payload_b64, sig_b64)
    }

    pub async fn custom_service_auth_jwt(
        &self,
        plc_store: &crate::common::plc::PlcStore,
        issuer_did: &str,
        header: serde_json::Value,
        payload: serde_json::Value,
    ) -> String {
        use base64::Engine;
        use base64::engine::general_purpose::URL_SAFE_NO_PAD;
        use p256::ecdsa::{SigningKey, signature::Signer};
        use rand::Rng;

        let mut key_bytes = [0u8; 32];
        rand::rng().fill_bytes(&mut key_bytes);
        let signing_key = SigningKey::from_slice(&key_bytes[..]).unwrap();
        let public_key = signing_key.verifying_key();
        let compressed = public_key.to_sec1_point(true);

        let did_doc = crate::common::plc::test_did_document(issuer_did, compressed.as_bytes());
        plc_store
            .write()
            .await
            .insert(issuer_did.to_string(), did_doc);

        let header_b64 = URL_SAFE_NO_PAD.encode(serde_json::to_vec(&header).unwrap());
        let payload_b64 = URL_SAFE_NO_PAD.encode(serde_json::to_vec(&payload).unwrap());
        let message = format!("{}.{}", header_b64, payload_b64);

        let signature: p256::ecdsa::Signature = signing_key.sign(message.as_bytes());
        let sig_b64 = URL_SAFE_NO_PAD.encode(signature.to_bytes());

        format!("Bearer {}.{}.{}", header_b64, payload_b64, sig_b64)
    }

    pub fn use_permissive_http_client(&mut self) {
        self.state.http = reqwest::Client::builder()
            .danger_accept_invalid_certs(true)
            .build()
            .expect("failed to build permissive http client");
        self.rebuild_router();
    }

    pub fn did_web_service_auth_jwt(
        &self,
        signing_key: &p256::ecdsa::SigningKey,
        issuer_did: &str,
        instance_did: &str,
        aud_fragment: &str,
        lxm: &str,
    ) -> String {
        use base64::engine::general_purpose::URL_SAFE_NO_PAD;
        use p256::ecdsa::signature::Signer;

        let header = serde_json::json!({"alg": "ES256"});
        let payload = serde_json::json!({
            "iss": issuer_did,
            "aud": format!("{}{}", instance_did, aud_fragment),
            "exp": chrono::Utc::now().timestamp() as u64 + 60,
            "lxm": lxm,
        });

        let header_b64 = URL_SAFE_NO_PAD.encode(serde_json::to_vec(&header).unwrap());
        let payload_b64 = URL_SAFE_NO_PAD.encode(serde_json::to_vec(&payload).unwrap());
        let message = format!("{}.{}", header_b64, payload_b64);

        let signature: p256::ecdsa::Signature = signing_key.sign(message.as_bytes());
        let sig_b64 = URL_SAFE_NO_PAD.encode(signature.to_bytes());

        format!("Bearer {}.{}.{}", header_b64, payload_b64, sig_b64)
    }

    /// Mount mock PLC + PDS responses so that registering a DPoP session for
    /// `did` passes access-token verification.
    ///
    /// The mock PLC (== `plc_url`) serves a DID document for `did` whose
    /// `#atproto_pds` service points back at the mock server, and
    /// `com.atproto.server.getSession` on the mock server reports `resolved_did`
    /// for the presented token. For a legitimate session, pass the same value
    /// for both arguments; for a spoofing attempt, make them differ.
    pub async fn mock_session_verification(&self, did: &str, resolved_did: &str) {
        use wiremock::matchers::{method, path};
        use wiremock::{Mock, ResponseTemplate};

        // Give each DID its own PDS path so several sessions can be mocked on the
        // single shared mock server without their getSession mocks colliding
        // (the getSession request itself carries no DID to disambiguate on).
        let pds_path = format!("/pds/{did}");
        let pds_url = format!("{}{}", self.mock_server.uri(), pds_path);

        let did_doc = serde_json::json!({
            "id": did,
            "service": [{
                "id": "#atproto_pds",
                "type": "AtprotoPersonalDataServer",
                "serviceEndpoint": pds_url,
            }]
        });

        Mock::given(method("GET"))
            .and(path(format!("/{did}")))
            .respond_with(ResponseTemplate::new(200).set_body_json(did_doc))
            .mount(&self.mock_server)
            .await;

        Mock::given(method("GET"))
            .and(path(format!(
                "{pds_path}/xrpc/com.atproto.server.getSession"
            )))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_json(serde_json::json!({ "did": resolved_did })),
            )
            .mount(&self.mock_server)
            .await;
    }

    /// Make the PDS [`Self::mock_session_verification`] resolves for `did`
    /// name `issuer` as its authorization server, which a session
    /// registration naming `issuer` checks.
    pub async fn mock_pds_names_issuer(&self, did: &str, issuer: &str) {
        use wiremock::matchers::{method, path};
        use wiremock::{Mock, ResponseTemplate};

        Mock::given(method("GET"))
            .and(path(format!(
                "/pds/{did}/.well-known/oauth-protected-resource"
            )))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_json(serde_json::json!({ "authorization_servers": [issuer] })),
            )
            .mount(&self.mock_server)
            .await;
    }

    /// Install a fake plugin directly into the registry at the given version.
    pub async fn install_fake_plugin(&self, id: &str, version: &str) {
        self.install_fake_plugin_from(id, version, &format!("https://example.com/{id}.wasm"))
            .await;
    }

    /// [`Self::install_fake_plugin`], recording `url` as where its module
    /// came from.
    pub async fn install_fake_plugin_from(&self, id: &str, version: &str, url: &str) {
        use happyview::plugin::{LoadedPlugin, PluginInfo, PluginManifest, PluginSource};

        let manifest: PluginManifest = serde_json::from_value(serde_json::json!({
            "id": id, "name": id, "version": version, "api_version": "2", "capabilities": [],
        }))
        .unwrap();

        let plugin = LoadedPlugin {
            info: PluginInfo {
                id: id.to_string(),
                name: id.to_string(),
                version: version.to_string(),
                api_version: "2".to_string(),
                icon_url: None,
                required_secrets: vec![],
                auth_type: "openid".to_string(),
                config_schema: None,
            },
            source: PluginSource::Url {
                url: url.to_string(),
                sha256: None,
                registry: None,
            },
            // Valid, trivial WASM — not `vec![]`, which `analyze_imports`
            // (and so `capabilities::report`) rejects as unparseable,
            // leaving a parser error in `capabilities.undeclared` for
            // every caller that lists this fake plugin.
            wasm_bytes: wat::parse_str(r#"(module (memory (export "memory") 1))"#).unwrap(),
            manifest: Some(manifest),
        };
        self.state.plugin_registry.register(plugin).await;
    }

    /// GET `path` as the admin user and parse the response body as JSON.
    pub async fn get_json(&self, path: &str) -> Value {
        let cookie = self.admin_cookie();
        let req = Request::builder()
            .uri(path)
            .header(cookie.0, cookie.1)
            .body(Body::empty())
            .unwrap();
        let resp = self.router.clone().oneshot(req).await.unwrap();
        Self::response_json(resp).await
    }

    /// GET `path` as the admin user, returning the status code and the
    /// response body as JSON, or as a JSON string when it is plain text (an
    /// extractor's refusal).
    pub async fn get_json_status(&self, path: &str) -> (u16, Value) {
        let cookie = self.admin_cookie();
        let req = Request::builder()
            .uri(path)
            .header(cookie.0, cookie.1)
            .body(Body::empty())
            .unwrap();
        let resp = self.router.clone().oneshot(req).await.unwrap();
        let status = resp.status().as_u16();
        let bytes = resp.into_body().collect().await.unwrap().to_bytes();
        let body = serde_json::from_slice(&bytes)
            .unwrap_or_else(|_| Value::String(String::from_utf8_lossy(&bytes).into_owned()));
        (status, body)
    }

    /// DELETE `path` as the admin user, returning the status code and the
    /// response body as JSON (`Value::Null` for an empty body).
    pub async fn delete_json(&self, path: &str) -> (u16, Value) {
        let cookie = self.admin_cookie();
        let req = Request::builder()
            .method("DELETE")
            .uri(path)
            .header(cookie.0, cookie.1)
            .body(Body::empty())
            .unwrap();
        let resp = self.router.clone().oneshot(req).await.unwrap();
        let status = resp.status().as_u16();
        (status, Self::response_json(resp).await)
    }

    /// POST `body` as JSON to `path` as the admin user, returning the parsed
    /// response body. Use `post_json_status` when the status code matters.
    pub async fn post_json(&self, path: &str, body: Value) -> Value {
        let (_, body) = self.post_json_status(path, body).await;
        body
    }

    /// POST `body` as JSON to `path` as the admin user, returning the status
    /// code and the parsed response body.
    pub async fn post_json_status(&self, path: &str, body: Value) -> (u16, Value) {
        let cookie = self.admin_cookie();
        let req = Request::builder()
            .method("POST")
            .uri(path)
            .header(cookie.0, cookie.1)
            .header("content-type", "application/json")
            .body(Body::from(serde_json::to_vec(&body).unwrap()))
            .unwrap();
        let resp = self.router.clone().oneshot(req).await.unwrap();
        let status = resp.status().as_u16();
        (status, Self::response_json(resp).await)
    }

    async fn response_json(resp: axum::response::Response) -> Value {
        let bytes = resp.into_body().collect().await.unwrap().to_bytes();
        if bytes.is_empty() {
            Value::Null
        } else {
            serde_json::from_slice(&bytes).unwrap()
        }
    }
}

/// Accept every space DID's genesis operation at the mock PLC (`plc_url`), since
/// creating a space publishes a did:plc. Mounted at the lowest priority, so a
/// test that mounts its own PLC (`plc::setup_mock_plc`) still receives the
/// operations it records.
async fn accept_space_did_genesis(server: &MockServer) {
    use wiremock::matchers::{method, path_regex};
    use wiremock::{Mock, ResponseTemplate};

    Mock::given(method("POST"))
        .and(path_regex(r"^/did:plc:[a-z2-7]{24}$"))
        .respond_with(ResponseTemplate::new(200))
        .with_priority(u8::MAX)
        .mount(server)
        .await;
}

impl TestApp {
    /// The `#atproto` key a space DID's genesis operation published, read from
    /// the operation the mock PLC (`plc_url`) received, whichever mock
    /// answered it.
    pub async fn published_atproto_key(&self, did: &str) -> p256::ecdsa::VerifyingKey {
        let genesis: serde_json::Value = self
            .mock_server
            .received_requests()
            .await
            .unwrap()
            .into_iter()
            .find(|r| r.method.as_str() == "POST" && r.url.path() == format!("/{did}"))
            .map(|r| serde_json::from_slice(&r.body).unwrap())
            .unwrap_or_else(|| panic!("no genesis operation was published for {did}"));
        let did_key = genesis["verificationMethods"]["atproto"].as_str().unwrap();
        let (_, multikey) = multibase::decode(did_key.trim_start_matches("did:key:")).unwrap();
        assert_eq!(&multikey[..2], &[0x80, 0x24], "a P-256 key");
        p256::ecdsa::VerifyingKey::from_sec1_bytes(&multikey[2..]).unwrap()
    }

    /// Assert `authorization` (`Bearer <jwt>`) is service auth issued by the
    /// space DID `did`, signed with the key its genesis operation published.
    pub async fn assert_signed_as_space(&self, authorization: &str, did: &str) {
        use base64::Engine;
        use p256::ecdsa::signature::Verifier;

        let token = authorization
            .strip_prefix("Bearer ")
            .expect("a Bearer token");
        let parts: Vec<&str> = token.split('.').collect();
        let b64 = base64::engine::general_purpose::URL_SAFE_NO_PAD;
        let payload: serde_json::Value =
            serde_json::from_slice(&b64.decode(parts[1]).unwrap()).unwrap();
        assert_eq!(
            payload["iss"],
            serde_json::json!(did),
            "issued as the space DID"
        );
        let signature = p256::ecdsa::Signature::from_slice(&b64.decode(parts[2]).unwrap()).unwrap();
        self.published_atproto_key(did)
            .await
            .verify(format!("{}.{}", parts[0], parts[1]).as_bytes(), &signature)
            .expect("signed with the space DID's published #atproto key");
    }
}
