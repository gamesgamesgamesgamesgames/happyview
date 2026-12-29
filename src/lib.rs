pub mod admin;
pub mod auth;
pub mod blobs;
pub mod catalog;
pub use happyview_provider::cid as cid_verify;
pub mod cli;
pub mod codemod;
pub mod config;
pub mod constant_time;
pub mod csrf;
pub mod dashboard;
pub mod db;
pub mod delegation;
pub mod dev;
pub mod dev_happyview;
pub mod did_web_probe;
pub mod dns;
pub mod domain;
pub mod domain_middleware;
#[cfg(test)]
mod encryption_rotation_tests;
pub mod error;
pub mod event_log;
pub mod external_auth;
pub mod feature_flags;
pub mod feature_middleware;
#[cfg(unix)]
pub(crate) mod fs_private;
pub mod host;
pub mod http_retry;
pub mod identity;
pub mod ingest;
#[cfg(test)]
mod jetstream_tests;
pub mod jobs;
pub mod labeler;
pub mod lexicon;
pub mod lexicon_publishing;
pub mod limits;
pub mod linked_repos;
pub mod lua;
pub mod lua_analysis;
pub mod maintenance;
pub mod metrics;
pub mod oauth;
pub mod outbound;
pub mod plc;
pub mod plugin;
pub mod profile;
pub mod project;
pub mod provider_migrations;
pub mod proxy_config;
pub mod rate_limit;
pub mod raw_sql_guard;
pub mod record_handler;
pub mod record_proof;
pub mod record_refs;
pub mod record_store;
pub mod repo;
pub mod repo_events;
pub mod reseal;
pub mod resolve;
pub mod run;
pub mod script;
pub mod server;
pub mod service_entries;
pub mod service_identity;
pub mod setup;
pub mod spaces;
pub mod state;
pub mod telemetry;
pub mod telemetry_middleware;
pub mod template;
pub mod test_support;
pub mod testing;
pub mod testkit;
pub mod tid;
pub mod tombstones;
pub mod update_check;
pub mod verification_methods;
pub mod version;
pub mod xrpc;
pub mod xrpc_cache;

pub use run::{Providers, run};

use auth::oauth_store::{DbSessionStore, DbStateStore};
use catalog::LexiconCatalog;
use config::Config;
use db::DatabaseBackend;
use dns::NativeDnsResolver;
use plugin::official_registry::{RegistryConfig, SharedRegistry};
use rate_limit::RateLimiter;
use std::sync::Arc;
use tokio::sync::watch;

use crate::http_retry::HappyViewHttpClient;
use atrium_identity::did::CommonDidResolver;
use atrium_identity::handle::AtprotoHandleResolver;

pub type HappyViewOAuthClient = atrium_oauth::OAuthClient<
    DbStateStore,
    DbSessionStore,
    CommonDidResolver<HappyViewHttpClient>,
    AtprotoHandleResolver<NativeDnsResolver, HappyViewHttpClient>,
    HappyViewHttpClient,
>;

pub type HappyViewOAuthSession = atrium_oauth::OAuthSession<
    HappyViewHttpClient,
    CommonDidResolver<HappyViewHttpClient>,
    AtprotoHandleResolver<NativeDnsResolver, HappyViewHttpClient>,
    DbSessionStore,
>;

#[derive(Clone)]
pub struct AppState {
    pub config: Config,
    pub http: reqwest::Client,
    /// Where NSIDs find their authorities.
    pub lexicon_authorities: Arc<resolve::LexiconAuthorities>,
    pub db: sqlx::AnyPool,
    pub backfill_db: sqlx::AnyPool,
    pub db_backend: DatabaseBackend,
    /// The record tables' one reader and writer (see `record_store`).
    pub records: record_store::RecordStore,
    /// Where records come from: live ingest, backfills and their admin
    /// routes (`happyview::run`'s `Providers::source`).
    pub source: Arc<dyn happyview_provider::RecordSource>,
    pub domain_cache: domain::DomainCache,
    /// The current project build. Readers that must not see a swap mid-run
    /// take `load_full()` once and keep it.
    pub project: Arc<arc_swap::ArcSwap<project::ProjectSnapshot>>,
    pub lexicons: LexiconCatalog,
    pub scripts: catalog::ScriptCatalog,
    pub collections_tx: watch::Sender<Vec<String>>,
    pub labeler_subscriptions_tx: watch::Sender<()>,
    pub labeler_subscription_cache: Arc<labeler::SubscriptionCache>,
    /// Which DIDs `identity:*`, `account:*` and `repo:*` scripts fire for.
    pub repo_event_held: Arc<repo_events::HeldCache>,
    /// Each `notifyRepoUpdate` sender's calls in its current hour and day.
    pub repo_update_senders: Arc<spaces::notifications::SenderLimits>,
    /// Service-auth issuers' signing keys, as their DID documents gave them.
    pub signing_keys: Arc<auth::service_auth::SigningKeyCache>,
    /// Record counts and lexicon DNS answers the admin lists show.
    pub list_caches: Arc<admin::list_caches::ListCaches>,
    pub xrpc_caches: Arc<xrpc_cache::XrpcCaches>,
    /// `checkAccess` calls per space authority, when this instance is a
    /// space's managing app.
    pub managing_app_issuers: Arc<spaces::managing_app::IssuerLimits>,
    pub rate_limiter: Arc<RateLimiter>,
    pub oauth: Arc<auth::OAuthClientRegistry>,
    pub oauth_state_store: DbStateStore,
    pub linked_repos_client: Arc<HappyViewOAuthClient>,
    pub linked_repos_client_kid: Option<String>,
    pub cookie_key: axum_extra::extract::cookie::Key,
    pub plugin_registry: Arc<plugin::PluginRegistry>,
    pub wasm_runtime: Arc<plugin::WasmRuntime>,
    pub attestation_signer: Option<Arc<plugin::attestation::AttestationSigner>>,
    pub official_registry: SharedRegistry,
    pub official_registry_config: RegistryConfig,
    /// What the last check for a newer HappyView found.
    pub update_status: update_check::SharedUpdateStatus,
    pub proxy_config: Arc<arc_swap::ArcSwap<proxy_config::ProxyConfig>>,
    pub verbose_event_logging: std::sync::Arc<std::sync::atomic::AtomicBool>,
    /// Ignored keep-on-delete reports, rate-limited per collection.
    pub ignored_keeps: Arc<ingest::IgnoredKeeps>,
    /// Record key mismatches, logged at most once an interval per collection.
    pub key_mismatches: Arc<lexicon::record_key::KeyMismatches>,
    pub client_jwks: Vec<jose_jwk::Jwk>,
    pub telemetry_counters: std::sync::Arc<telemetry::counters::Counters>,
    pub script_limits: Arc<lua::limits::ScriptLimits>,
    /// The `xrpc_caller_budgets` setting.
    pub caller_budgets: Arc<rate_limit::CallerBudgetsSetting>,
    /// What this instance may hold or do (`limits`); unlimited unless set.
    pub limits: Arc<dyn happyview_provider::LimitsProvider>,
    /// Per-script run metrics: the last day in memory, longer in
    /// `happyview_script_metrics`.
    pub metrics: Arc<metrics::ScriptMetrics>,
    /// Present only in a state the test command built for one test file.
    /// Every behaviour a test run changes — the in-process PDS, forged
    /// callers, mocks, single-attempt record scripts — is keyed on this, and
    /// no other code path constructs one, so a serving binary never has it.
    pub test: Option<Arc<testing::TestHarness>>,

    /// How plugin raw SQL is isolated on Postgres, decided once at boot. See
    /// [`PluginSqlAccess`].
    pub plugin_sql: PluginSqlAccess,
}

/// How plugin raw SQL runs on Postgres (the mode reported at
/// `/admin/database/status`). Decided at boot and fixed for the process.
#[derive(Clone)]
pub enum PluginSqlAccess {
    /// Its own pool, logged in as the unprivileged `happyview_plugin` role —
    /// `session_user` has no access to the protected tables.
    LoginPool(sqlx::AnyPool),
    /// The main pool, restricted per statement with `SET LOCAL ROLE`.
    Role,
    /// The main pool, no role change; the parser is the whole boundary. SQLite
    /// also uses this (the value is ignored there).
    ParserOnly,
    /// Plugin raw SQL is refused on Postgres: `PLUGIN_SQL_DATABASE_URL` was set
    /// but the login pool could not be opened or verified, or the plugin schema
    /// holds code from an earlier login-pool session. HappyView still boots;
    /// only plugin raw SQL is refused.
    Refused,
}

/// An automatic backfill deferred while ingest is paused, keyed by
/// collection, holding the actor who asked.
const DEFERRED_BACKFILL_PREFIX: &str = "deferred_backfill:";

impl AppState {
    /// The one way to start a backfill nobody explicitly asked for (an
    /// upload's or a project lexicon's `backfill = true`), so that
    /// `HAPPYVIEW_DEV_BACKFILL` (`auto_backfill`) is honoured in one place.
    /// `None` means it was not started.
    pub async fn start_automatic_backfill(
        &self,
        collection: String,
        actor: &str,
    ) -> Result<Option<String>, happyview_provider::BackfillError> {
        if !self.config.auto_backfill {
            tracing::info!(
                collection = collection.as_str(),
                "automatic backfill is off; not backfilling"
            );
            return Ok(None);
        }
        if self.config.ingest.is_paused() {
            let key = format!("{DEFERRED_BACKFILL_PREFIX}{collection}");
            admin::settings::put_setting(&self.db, &key, actor, self.db_backend)
                .await
                .map_err(|e| {
                    happyview_provider::BackfillError::Internal(format!(
                        "failed to defer the backfill: {e}"
                    ))
                })?;
            tracing::info!(
                collection = collection.as_str(),
                "ingest is paused; the backfill starts once it resumes"
            );
            return Ok(None);
        }
        self.source
            .start_backfill(happyview_provider::BackfillRequest {
                collection: Some(collection),
                dids: Vec::new(),
                source: None,
                actor: actor.to_string(),
                kind: happyview_provider::BackfillKind::Automatic,
            })
            .await
    }

    /// Start the automatic backfills deferred while ingest was paused, for
    /// each collection still an indexed record lexicon that has none yet.
    pub async fn start_deferred_backfills(&self) {
        let sql = db::adapt_sql(
            "SELECT key, value FROM happyview_instance_settings WHERE key LIKE ?",
            self.db_backend,
        );
        let deferred: Vec<(String, String)> = match db::query_as(&sql)
            .bind(format!("{DEFERRED_BACKFILL_PREFIX}%"))
            .fetch_all(&self.db)
            .await
        {
            Ok(rows) => rows,
            Err(e) => {
                tracing::warn!(error = %e, "failed to read the deferred backfills");
                return;
            }
        };
        for (key, actor) in deferred {
            let Some(collection) = key.strip_prefix(DEFERRED_BACKFILL_PREFIX) else {
                continue;
            };
            let wanted = self
                .lexicons
                .get(collection)
                .await
                .is_some_and(|l| l.lexicon_type == lexicon::LexiconType::Record)
                && self.lexicons.is_indexed(collection)
                && !self.source.has_backfill(collection).await;
            if wanted
                && let Err(e) = self
                    .start_automatic_backfill(collection.to_string(), &actor)
                    .await
            {
                tracing::warn!(collection, error = %e, "failed to start the deferred backfill");
                continue;
            }
            let sql = db::adapt_sql(
                "DELETE FROM happyview_instance_settings WHERE key = ?",
                self.db_backend,
            );
            if let Err(e) = db::query(&sql).bind(&key).execute(&self.db).await {
                tracing::warn!(collection, error = %e, "failed to clear the deferred backfill");
            }
        }
    }

    /// A dispatcher over this instance's plugin registry. Cheap: every field
    /// is a handle. Built per use rather than stored so the registry, key,
    /// and pools stay the single source of truth.
    pub fn plugin_executor(&self) -> plugin::PluginExecutor {
        plugin::PluginExecutor::new(
            self.wasm_runtime.clone(),
            self.plugin_registry.clone(),
            self.db.clone(),
            self.db_backend,
            self.http.clone(),
            Arc::new(self.lexicons.clone()),
        )
        .with_encryption_key(self.config.keyring())
        .with_app_state(self.clone())
    }
}

impl axum::extract::FromRef<AppState> for axum_extra::extract::cookie::Key {
    fn from_ref(state: &AppState) -> Self {
        state.cookie_key.clone()
    }
}
