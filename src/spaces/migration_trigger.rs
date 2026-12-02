//! When to move a user's polyfill repos to their own PDS.
//!
//! A migration writes to the user's PDS on their behalf, so it needs a session
//! whose authorization server granted `space:` access to the space. The
//! sessions that carry one are API-client sessions (`happyview_dpop_sessions`):
//! an app signs its user in with a `space:` scope, and HappyView confirms the
//! grant with the authorization server (`granted_scope`). HappyView's own
//! dashboard sign-in asks for no `space:` scope and never triggers one.
//!
//! A session is checked when it is registered and, at most once per
//! [`USE_INTERVAL`], when it is used. A repo is enqueued when all of these
//! hold:
//!
//! - `feature.spaces_pds_migration` is on;
//! - the repo is `polyfill`;
//! - the session's grant, as the authorization server reported it within the
//!   current token's lifetime (never the scopes the app registered; a check
//!   never refreshes a session), permits
//!   creating the repo's records in that space, as the job itself checks. An
//!   empty repo needs a grant to create some record there;
//! - the user's PDS serves spaces ([`Verdict::Present`]), as last detected;
//! - the user's DID document names a `#atproto_kem` key, and that PDS as its
//!   PDS (`migrate_space_repo::kem_key_ready`).
//!
//! The last one is what lets a PDS that gains spaces support trigger the
//! migration: the verdict is read again at each check, so the first check
//! after the cached verdict turns `present` enqueues.
//!
//! A session registered on the polyfill path (`spaces::polyfill_consent`)
//! holds `space:` scopes the authorization server did not grant. Those never
//! count here: the PDS did not authorize them, so the PDS cannot be written
//! with them.

use std::collections::HashMap;
use std::sync::LazyLock;
use std::time::{Duration, Instant};

use crate::AppState;
use crate::db::adapt_sql;
use crate::error::AppError;
use crate::jobs::native::migrate_space_repo::{self as migrate, Enqueued, MigrationVia};
use crate::spaces::polyfill_consent::{self as consent, Verdict};
use crate::spaces::types::Space;

/// How often one session's use is checked again.
///
/// Every authenticated API-client request passes through here, and a check
/// reads the database, so a busy session is checked at most this often.
pub const USE_INTERVAL: Duration = Duration::from_secs(10 * 60);

/// The API-client session a check is about.
#[derive(Debug, Clone)]
pub struct ApiSession {
    pub api_client_id: String,
    pub did: String,
    pub dpop_key_id: String,
}

impl ApiSession {
    fn key(&self) -> String {
        // Unit separator: it occurs in none of the three.
        format!(
            "{}\u{1f}{}\u{1f}{}",
            self.api_client_id, self.did, self.dpop_key_id
        )
    }
}

/// When each session was last checked, and when the map was last swept.
struct Checked {
    at: HashMap<String, Instant>,
    swept: Instant,
}

static LAST_CHECKED: LazyLock<std::sync::Mutex<Checked>> = LazyLock::new(|| {
    std::sync::Mutex::new(Checked {
        at: HashMap::new(),
        swept: Instant::now(),
    })
});

/// Claim this session's check slot, unless it was checked within `interval`.
fn claim(session: &ApiSession, interval: Duration) -> bool {
    let now = Instant::now();
    let mut checked = LAST_CHECKED.lock().unwrap_or_else(|e| e.into_inner());
    // Bound memory: once an interval, forget sessions not checked within one.
    // The map then holds at most the sessions used in two intervals.
    if now.duration_since(checked.swept) >= USE_INTERVAL {
        checked
            .at
            .retain(|_, at| now.duration_since(*at) < USE_INTERVAL);
        checked.swept = now;
    }
    let key = session.key();
    if checked
        .at
        .get(&key)
        .is_some_and(|at| now.duration_since(*at) < interval)
    {
        return false;
    }
    checked.at.insert(key, now);
    true
}

/// Forget when every session was last checked, so the next use of each is
/// checked. For tests that use a session soon after registering it.
#[doc(hidden)]
pub fn forget_checks() {
    LAST_CHECKED
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .at
        .clear();
}

/// A session was registered: check it now, in the background. Never fails
/// the registration.
pub fn on_registered(state: &AppState, session: ApiSession) {
    // A registration brings a new grant, so it is checked whatever the last
    // check found, and it restarts the session's interval.
    claim(&session, Duration::ZERO);
    spawn(state, session);
}

/// A session was used: check it in the background, at most once per
/// [`USE_INTERVAL`].
pub fn on_used(state: &AppState, session: ApiSession) {
    if claim(&session, USE_INTERVAL) {
        spawn(state, session);
    }
}

fn spawn(state: &AppState, session: ApiSession) {
    let state = state.clone();
    tokio::spawn(async move {
        if let Err(e) = check(&state, &session).await {
            tracing::warn!(
                did = %session.did,
                api_client_id = %session.api_client_id,
                error = %e,
                "could not check a session for space migrations"
            );
        }
    });
}

/// Enqueue a migration for each of the session user's polyfill repos the
/// session may migrate, when their PDS serves spaces. Answers the spaces
/// whose repo was newly enqueued.
pub async fn check(state: &AppState, session: &ApiSession) -> Result<Vec<String>, AppError> {
    if !crate::feature_flags::is_enabled(
        &state.db,
        crate::feature_flags::FeatureFlag::SPACES_PDS_MIGRATION,
        state.db_backend,
    )
    .await
    {
        return Ok(Vec::new());
    }

    // Checked before the grant, which may cost a token refresh: a user with
    // nothing on HappyView has nothing to migrate.
    let repos = crate::spaces::db::list_polyfill_repos_for_author(
        &state.db,
        state.db_backend,
        &session.did,
    )
    .await?;
    if repos.is_empty() {
        return Ok(Vec::new());
    }

    let Some(granted) = granted_scope(state, session).await else {
        return Ok(Vec::new());
    };
    if !granted
        .split_whitespace()
        .any(happyview_scopes::is_space_scope)
    {
        return Ok(Vec::new());
    }

    let mut covered = Vec::new();
    for (space_id, author_did) in repos {
        let space = {
            let mut conn =
                state.db.acquire().await.map_err(|e| {
                    AppError::Internal(format!("failed to acquire connection: {e}"))
                })?;
            crate::spaces::db::get_space(&mut *conn, state.db_backend, &space_id).await?
        };
        let Some(space) = space else { continue };
        let collections = repo_collections(state, &space_id, &author_did).await?;
        let declared = crate::spaces::scope::declared_collections(state, &space.type_nsid).await;
        if may_migrate(&granted, &author_did, &space, &collections, &declared) {
            covered.push(space_id);
        }
    }
    if covered.is_empty() {
        return Ok(Vec::new());
    }

    let Some(pds) =
        consent::session_pds(state, &session.api_client_id, &session.dpop_key_id).await?
    else {
        return Ok(Vec::new());
    };
    if pds_verdict(state, session, &pds).await != Verdict::Present {
        return Ok(Vec::new());
    }
    if !kem_key_ready(state, session, &pds).await {
        return Ok(Vec::new());
    }

    let mut enqueued = Vec::new();
    for space_id in covered {
        let via = MigrationVia::ApiClient {
            api_client_id: session.api_client_id.clone(),
            dpop_key_id: session.dpop_key_id.clone(),
        };
        match migrate::enqueue_space_migration(state, &space_id, &session.did, via).await {
            Ok(Enqueued::New(job_id)) => {
                tracing::info!(
                    did = %session.did,
                    space_id,
                    job_id,
                    "enqueued space repo migration"
                );
                enqueued.push(space_id);
            }
            Ok(Enqueued::CoolingDown { until, after }) => {
                tracing::debug!(did = %session.did, space_id, %until, %after, "migration cooling down");
            }
            Ok(Enqueued::Skipped(reason)) => {
                tracing::debug!(did = %session.did, space_id, %reason, "repo not migrated");
            }
            Ok(Enqueued::AlreadyPending(_)) => {}
            Err(e) => {
                tracing::warn!(did = %session.did, space_id, error = %e, "failed to enqueue migration");
            }
        }
    }
    Ok(enqueued)
}

/// The session's grant, as its authorization server reported it within the
/// current token's lifetime. `None` once that token has expired: this check
/// never refreshes a session itself (which could race a refresh on another
/// instance), and the app's next request through HappyView does.
async fn granted_scope(state: &AppState, session: &ApiSession) -> Option<String> {
    let (granted, expires_at) = crate::oauth::sessions::get_granted_scope_and_expiry(
        &state.db,
        state.db_backend,
        &session.api_client_id,
        &session.did,
        &session.dpop_key_id,
    )
    .await
    .ok()??;
    let current = expires_at
        .as_deref()
        .and_then(|e| chrono::DateTime::parse_from_rfc3339(e).ok())
        .is_some_and(|e| e > chrono::Utc::now());
    if !current {
        return None;
    }
    granted
}

/// Whether `granted` lets the job move this repo, by the rule the job itself
/// applies ([`migrate::scope_permits_migration`]).
fn may_migrate(
    granted: &str,
    author_did: &str,
    space: &Space,
    collections: &[String],
    declared: &[String],
) -> bool {
    migrate::scope_permits_migration(granted, author_did, space, collections, declared)
}

/// Whether the session user's PDS serves spaces, as last detected. Never
/// probes here: a missing or stale verdict starts the one background refresh
/// `cached_verdict` allows, and reads `Unknown` until it lands; a later check
/// picks it up.
async fn pds_verdict(state: &AppState, session: &ApiSession, pds: &str) -> Verdict {
    let probe = consent::ProbeSession {
        did: session.did.clone(),
        api_client_id: session.api_client_id.clone(),
        dpop_key_id: session.dpop_key_id.clone(),
    };
    consent::cached_verdict(state, pds, Some(probe)).await
}

/// Whether the user's account is ready for its repos to move to `pds`: its
/// DID document names a `#atproto_kem` key, and names `pds` as its PDS. Not
/// yet, or not known (the document can't be read), is no migration for now,
/// and a later check asks again.
async fn kem_key_ready(state: &AppState, session: &ApiSession, pds: &str) -> bool {
    match migrate::kem_key_ready(state, &session.did, Some(pds)).await {
        Ok(true) => true,
        Ok(false) => {
            tracing::debug!(did = %session.did, pds, "no #atproto_kem key on the account's PDS yet");
            false
        }
        Err(e) => {
            // One account's document failing is routine; the directory
            // failing for everyone would stall every migration in silence,
            // so that is said, at most once per interval.
            if warn_slot(&LAST_KEM_WARNING) {
                tracing::warn!(error = %e, "could not read DID documents to check #atproto_kem keys; migrations wait until they can be read");
            } else {
                tracing::debug!(did = %session.did, error = %e, "could not check the account's #atproto_kem key");
            }
            false
        }
    }
}

/// When a failure to read DID documents was last warned of.
static LAST_KEM_WARNING: std::sync::Mutex<Option<Instant>> = std::sync::Mutex::new(None);

/// Whether a warning last given at `slot` may be given again: at most once
/// per [`USE_INTERVAL`]. Claims the slot when it may.
fn warn_slot(slot: &std::sync::Mutex<Option<Instant>>) -> bool {
    let now = Instant::now();
    let mut last = slot.lock().unwrap_or_else(|e| e.into_inner());
    if last.is_some_and(|at| now.duration_since(at) < USE_INTERVAL) {
        return false;
    }
    *last = Some(now);
    true
}

/// The collections a repo holds records in.
async fn repo_collections(
    state: &AppState,
    space_id: &str,
    author_did: &str,
) -> Result<Vec<String>, AppError> {
    let sql = adapt_sql(
        "SELECT DISTINCT collection FROM happyview_space_records \
         WHERE space_id = ? AND author_did = ? ORDER BY collection",
        state.db_backend,
    );
    let rows: Vec<(String,)> = crate::db::query_as(&sql)
        .bind(space_id)
        .bind(author_did)
        .fetch_all(&state.db)
        .await
        .map_err(|e| AppError::Internal(format!("failed to list a repo's collections: {e}")))?;
    Ok(rows.into_iter().map(|(c,)| c).collect())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::{DatabaseBackend, now_rfc3339};

    const PDS: &str = "https://pds.example";

    /// Every test seeds its own ids, so the shared Postgres database can run
    /// them side by side.
    struct Fixture {
        state: AppState,
        session: ApiSession,
        space_id: String,
        /// The PLC directory the user's DID document is read from.
        plc: wiremock::MockServer,
    }

    /// Serve the fixture user's DID document, naming `pds` as their PDS and,
    /// with `kem`, a `#atproto_kem` key.
    async fn serve_did_doc(f: &Fixture, kem: bool, pds: &str) {
        let did = &f.session.did;
        let methods = if kem {
            serde_json::json!([{
                "id": format!("{did}#atproto_kem"),
                "type": "Multikey",
                "controller": did,
                "publicKeyMultibase": crate::test_support::kem_multikey(),
            }])
        } else {
            serde_json::json!([])
        };
        f.plc.reset().await;
        wiremock::Mock::given(wiremock::matchers::method("GET"))
            .and(wiremock::matchers::path(format!("/{did}")))
            .respond_with(
                wiremock::ResponseTemplate::new(200).set_body_json(serde_json::json!({
                    "id": did,
                    "verificationMethod": methods,
                    "service": [{
                        "id": "#atproto_pds",
                        "type": "AtprotoPersonalDataServer",
                        "serviceEndpoint": pds,
                    }],
                })),
            )
            .mount(&f.plc)
            .await;
    }

    /// The migration flag is instance-wide, and the Postgres database is
    /// shared, so these tests take turns.
    static SERIAL: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

    async fn fixtures() -> (tokio::sync::MutexGuard<'static, ()>, Vec<Fixture>) {
        let serial = SERIAL.lock().await;
        let mut out = Vec::new();
        for (pool, backend) in crate::test_support::test_pools().await {
            let mut state = crate::test_support::test_state_with_pool_on(pool, backend);
            let plc = wiremock::MockServer::start().await;
            state.config.plc_url = plc.uri();
            let n = uuid::Uuid::new_v4().simple().to_string();
            let session = ApiSession {
                api_client_id: format!("c-{n}"),
                did: format!("did:plc:{}", &n[..24]),
                dpop_key_id: format!("k-{n}"),
            };
            let f = Fixture {
                state,
                session,
                space_id: format!("space-{n}"),
                plc,
            };
            // Ready by default: a key, on the session's PDS.
            serve_did_doc(&f, true, PDS).await;
            out.push(f);
        }
        (serial, out)
    }

    async fn exec(state: &AppState, sql: &str, binds: &[&str]) {
        let sql = adapt_sql(sql, state.db_backend);
        let mut q = crate::db::query(&sql);
        for b in binds {
            q = q.bind(b.to_string());
        }
        q.execute(&state.db).await.expect(&sql);
    }

    async fn enable_flag(state: &AppState) {
        let sql = adapt_sql(
            "INSERT INTO happyview_instance_settings (key, value) VALUES (?, 'true') \
             ON CONFLICT (key) DO UPDATE SET value = 'true'",
            state.db_backend,
        );
        crate::db::query(&sql)
            .bind(crate::feature_flags::FeatureFlag::SPACES_PDS_MIGRATION)
            .execute(&state.db)
            .await
            .expect("enable flag");
    }

    async fn disable_flag(state: &AppState) {
        exec(
            state,
            "DELETE FROM happyview_instance_settings WHERE key = ?",
            &[crate::feature_flags::FeatureFlag::SPACES_PDS_MIGRATION],
        )
        .await;
    }

    /// An API-client session for the fixture's user, on [`PDS`], whose
    /// authorization server granted `granted`.
    async fn seed_api_session(f: &Fixture, granted: Option<&str>) {
        let s = &f.session;
        let now = now_rfc3339();
        exec(
            &f.state,
            "INSERT INTO happyview_api_clients (id, client_key, client_secret_hash, name, client_id_url, client_uri, redirect_uris, scopes, client_type, is_active, created_by, created_at, updated_at) \
             VALUES (?, ?, '', 'test', ?, '', '[]', '', 'confidential', 1, ?, ?, ?)",
            &[
                &s.api_client_id,
                &format!("hvc_{}", s.api_client_id),
                &format!("https://{}.example", s.api_client_id),
                &s.did,
                &now,
                &now,
            ],
        )
        .await;
        let sql = adapt_sql(
            "INSERT INTO happyview_dpop_keys (id, provision_id, api_client_id, private_key_enc, jwk_thumbprint, created_at) VALUES (?, ?, ?, ?, ?, ?)",
            f.state.db_backend,
        );
        crate::db::query(&sql)
            .bind(&s.dpop_key_id)
            .bind(format!("p-{}", s.dpop_key_id))
            .bind(&s.api_client_id)
            .bind(vec![0u8])
            .bind(format!("t-{}", s.dpop_key_id))
            .bind(&now)
            .execute(&f.state.db)
            .await
            .expect("seed key");
        let sql = adapt_sql(
            "INSERT INTO happyview_dpop_sessions (id, api_client_id, dpop_key_id, user_did, access_token_enc, scopes, granted_scope, token_expires_at, pds_url, created_at, updated_at) \
             VALUES (?, ?, ?, ?, ?, 'atproto', ?, ?, ?, ?, ?)",
            f.state.db_backend,
        );
        crate::db::query(&sql)
            .bind(format!("s-{}", s.dpop_key_id))
            .bind(&s.api_client_id)
            .bind(&s.dpop_key_id)
            .bind(&s.did)
            .bind(vec![0u8])
            .bind(granted)
            .bind((chrono::Utc::now() + chrono::Duration::hours(1)).to_rfc3339())
            .bind(PDS)
            .bind(&now)
            .bind(&now)
            .execute(&f.state.db)
            .await
            .expect("seed session");
    }

    /// A `polyfill` repo for the fixture's user in a space of type
    /// `com.example.forum` the user is the authority of, with one record.
    const MEMBER_LIST: &str = r#"{"$type":"com.atproto.simplespace.defs#memberListPolicy"}"#;
    const OPEN: &str = r#"{"$type":"com.atproto.simplespace.defs#open"}"#;

    async fn seed_polyfill_repo(f: &Fixture) {
        seed_empty_polyfill_repo(f).await;
        let (did, id) = (&f.session.did, &f.space_id);
        exec(
            &f.state,
            "INSERT INTO happyview_space_records (uri, space_id, author_did, collection, rkey, record, cid, indexed_at) \
             VALUES (?, ?, ?, 'com.example.forum.post', 'r1', '{}', 'bafyfake', ?)",
            &[&format!("at://{did}/space/{id}/r1"), id, did, &now_rfc3339()],
        )
        .await;
    }

    async fn seed_empty_polyfill_repo(f: &Fixture) {
        let (did, id) = (&f.session.did, &f.space_id);
        let space_did = format!("did:plc:s{}", &id[6..29]);
        let now = now_rfc3339();
        exec(
            &f.state,
            "INSERT INTO happyview_spaces (id, did, authority_did, creator_did, type_nsid, skey, read_policy, write_policy, app_access, config, created_at, updated_at) \
             VALUES (?, ?, ?, ?, 'com.example.forum', ?, ?, ?, ?, '{}', ?, ?)",
            // The space's own DID is its authority: an authority's repo
            // never migrates.
            &[id, &space_did, &space_did, did, id, MEMBER_LIST, MEMBER_LIST, OPEN, &now, &now],
        )
        .await;
        let sql = adapt_sql(
            "INSERT INTO happyview_space_repo_state (id, space_id, author_did, lthash_state, host_mode, updated_at) VALUES (?, ?, ?, ?, 'polyfill', ?)",
            f.state.db_backend,
        );
        crate::db::query(&sql)
            .bind(uuid::Uuid::new_v4().to_string())
            .bind(id)
            .bind(did)
            .bind(vec![0u8; 2048])
            .bind(&now)
            .execute(&f.state.db)
            .await
            .expect("seed repo");
    }

    async fn set_verdict(f: &Fixture, verdict: &str) {
        let sql = adapt_sql(
            "INSERT INTO happyview_space_pds_verdicts (pds_endpoint, did, verdict, checked_at) VALUES (?, '', ?, ?) \
             ON CONFLICT (pds_endpoint, did) DO UPDATE SET verdict = EXCLUDED.verdict, checked_at = EXCLUDED.checked_at",
            f.state.db_backend,
        );
        crate::db::query(&sql)
            .bind(PDS)
            .bind(verdict)
            .bind(now_rfc3339())
            .execute(&f.state.db)
            .await
            .expect("seed verdict");
    }

    async fn jobs_for(f: &Fixture) -> Vec<(String, Option<String>, Option<String>)> {
        let sql = adapt_sql(
            "SELECT input, api_client_id, dpop_key_id FROM happyview_jobs WHERE job_type = ? AND created_by = ?",
            f.state.db_backend,
        );
        crate::db::query_as(&sql)
            .bind(crate::jobs::native::migrate_space_repo::JOB_TYPE)
            .bind(&f.session.did)
            .fetch_all(&f.state.db)
            .await
            .expect("list jobs")
    }

    fn backend(f: &Fixture) -> &'static str {
        match f.state.db_backend {
            DatabaseBackend::Sqlite => "sqlite",
            DatabaseBackend::Postgres => "postgres",
        }
    }

    const COVERING: &str =
        "atproto space:com.example.forum?authority=*&collection=com.example.forum.post";

    #[tokio::test]
    async fn a_covering_grant_on_a_spaces_pds_enqueues_one_job_with_the_session() {
        let (_serial, fixtures) = fixtures().await;
        for f in fixtures {
            enable_flag(&f.state).await;
            seed_api_session(&f, Some(COVERING)).await;
            seed_polyfill_repo(&f).await;
            set_verdict(&f, "present").await;

            let first = check(&f.state, &f.session).await.unwrap();
            assert_eq!(first, vec![f.space_id.clone()], "{}", backend(&f));
            // A later use of the session finds the job queued.
            let second = check(&f.state, &f.session).await.unwrap();
            assert!(second.is_empty(), "{}", backend(&f));

            let jobs = jobs_for(&f).await;
            assert_eq!(jobs.len(), 1, "{}", backend(&f));
            let (input, client, key) = &jobs[0];
            let input: serde_json::Value = serde_json::from_str(input).unwrap();
            assert_eq!(input["space_id"], f.space_id.as_str());
            assert_eq!(input["author_did"], f.session.did.as_str());
            assert_eq!(client.as_deref(), Some(f.session.api_client_id.as_str()));
            assert_eq!(key.as_deref(), Some(f.session.dpop_key_id.as_str()));
            disable_flag(&f.state).await;
        }
    }

    /// A repo whose last migration failed a moment ago is cooling down: the
    /// next check enqueues nothing.
    #[tokio::test]
    async fn a_repo_cooling_down_after_a_failed_run_is_not_enqueued() {
        let (_serial, fixtures) = fixtures().await;
        for f in fixtures {
            enable_flag(&f.state).await;
            seed_api_session(&f, Some(COVERING)).await;
            seed_polyfill_repo(&f).await;
            set_verdict(&f, "present").await;
            assert_eq!(
                check(&f.state, &f.session).await.unwrap(),
                vec![f.space_id.clone()]
            );
            exec(
                &f.state,
                "UPDATE happyview_jobs SET status = 'failed', completed_at = ? WHERE input LIKE ?",
                &[&now_rfc3339(), &format!("%{}%", f.space_id)],
            )
            .await;
            assert!(
                check(&f.state, &f.session).await.unwrap().is_empty(),
                "{}",
                backend(&f)
            );
            assert_eq!(jobs_for(&f).await.len(), 1, "{}", backend(&f));
            disable_flag(&f.state).await;
        }
    }

    /// The user's own repo in a space whose authority they are is never
    /// enqueued.
    #[tokio::test]
    async fn the_authoritys_own_repo_is_not_enqueued() {
        let (_serial, fixtures) = fixtures().await;
        for f in fixtures {
            enable_flag(&f.state).await;
            seed_api_session(&f, Some(COVERING)).await;
            seed_polyfill_repo(&f).await;
            set_verdict(&f, "present").await;
            // Everything else lets it through: as a member's repo, it
            // would be enqueued.
            assert_eq!(
                check(&f.state, &f.session).await.unwrap(),
                vec![f.space_id.clone()]
            );
            exec(
                &f.state,
                "DELETE FROM happyview_jobs WHERE input LIKE ?",
                &[&format!("%{}%", f.space_id)],
            )
            .await;
            exec(
                &f.state,
                "UPDATE happyview_spaces SET did = ?, authority_did = ? WHERE id = ?",
                &[&f.session.did, &f.session.did, &f.space_id],
            )
            .await;
            assert!(
                check(&f.state, &f.session).await.unwrap().is_empty(),
                "{}",
                backend(&f)
            );
            assert!(jobs_for(&f).await.is_empty(), "{}", backend(&f));
            disable_flag(&f.state).await;
        }
    }

    #[tokio::test]
    async fn a_grant_for_another_space_type_enqueues_nothing() {
        let (_serial, fixtures) = fixtures().await;
        for f in fixtures {
            enable_flag(&f.state).await;
            seed_api_session(
                &f,
                Some(
                    "atproto space:com.example.chat?authority=*&collection=com.example.forum.post",
                ),
            )
            .await;
            seed_polyfill_repo(&f).await;
            set_verdict(&f, "present").await;

            assert!(check(&f.state, &f.session).await.unwrap().is_empty());
            assert!(jobs_for(&f).await.is_empty(), "{}", backend(&f));
            disable_flag(&f.state).await;
        }
    }

    #[tokio::test]
    async fn a_read_only_grant_enqueues_nothing() {
        let (_serial, fixtures) = fixtures().await;
        for f in fixtures {
            enable_flag(&f.state).await;
            seed_api_session(
                &f,
                Some(
                    "atproto space:com.example.forum?authority=*&collection=com.example.forum.post&action=read",
                ),
            )
            .await;
            seed_polyfill_repo(&f).await;
            set_verdict(&f, "present").await;

            assert!(check(&f.state, &f.session).await.unwrap().is_empty());
            assert!(jobs_for(&f).await.is_empty(), "{}", backend(&f));
            disable_flag(&f.state).await;
        }
    }

    /// The scopes an app registered on the polyfill path are not a grant.
    #[tokio::test]
    async fn registered_scopes_without_a_granted_space_scope_enqueue_nothing() {
        let (_serial, fixtures) = fixtures().await;
        for f in fixtures {
            enable_flag(&f.state).await;
            seed_api_session(&f, Some("atproto repo:com.example.post")).await;
            exec(
                &f.state,
                "UPDATE happyview_dpop_sessions SET scopes = ? WHERE dpop_key_id = ?",
                &[COVERING, &f.session.dpop_key_id],
            )
            .await;
            seed_polyfill_repo(&f).await;
            set_verdict(&f, "present").await;

            assert!(check(&f.state, &f.session).await.unwrap().is_empty());
            assert!(jobs_for(&f).await.is_empty(), "{}", backend(&f));
            disable_flag(&f.state).await;
        }
    }

    /// A dashboard sign-in's session is not an API-client session: holding a
    /// covering grant there enqueues nothing.
    #[tokio::test]
    async fn a_dashboard_session_alone_enqueues_nothing() {
        let (_serial, fixtures) = fixtures().await;
        for f in fixtures {
            enable_flag(&f.state).await;
            let data = serde_json::json!({ "token_set": { "scope": COVERING } }).to_string();
            exec(
                &f.state,
                "INSERT INTO happyview_oauth_sessions (did, session_data) VALUES (?, ?)",
                &[&f.session.did, &data],
            )
            .await;
            seed_api_session(&f, None).await;
            seed_polyfill_repo(&f).await;
            set_verdict(&f, "present").await;

            assert!(check(&f.state, &f.session).await.unwrap().is_empty());
            assert!(jobs_for(&f).await.is_empty(), "{}", backend(&f));
            disable_flag(&f.state).await;
        }
    }

    #[tokio::test]
    async fn nothing_is_enqueued_with_the_flag_off() {
        let (_serial, fixtures) = fixtures().await;
        for f in fixtures {
            seed_api_session(&f, Some(COVERING)).await;
            seed_polyfill_repo(&f).await;
            set_verdict(&f, "present").await;
            // The Postgres database is shared with tests that turn it on.
            exec(
                &f.state,
                "DELETE FROM happyview_instance_settings WHERE key = ?",
                &[crate::feature_flags::FeatureFlag::SPACES_PDS_MIGRATION],
            )
            .await;

            assert!(check(&f.state, &f.session).await.unwrap().is_empty());
            assert!(jobs_for(&f).await.is_empty(), "{}", backend(&f));
            enable_flag(&f.state).await;
            disable_flag(&f.state).await;
        }
    }

    #[tokio::test]
    async fn a_pds_without_spaces_enqueues_nothing_until_its_verdict_flips() {
        let (_serial, fixtures) = fixtures().await;
        for f in fixtures {
            enable_flag(&f.state).await;
            seed_api_session(&f, Some(COVERING)).await;
            seed_polyfill_repo(&f).await;
            set_verdict(&f, "absent").await;

            assert!(check(&f.state, &f.session).await.unwrap().is_empty());
            assert!(jobs_for(&f).await.is_empty(), "{}", backend(&f));

            set_verdict(&f, "present").await;
            assert_eq!(
                check(&f.state, &f.session).await.unwrap(),
                vec![f.space_id.clone()],
                "{}",
                backend(&f)
            );
            disable_flag(&f.state).await;
        }
    }

    #[tokio::test]
    async fn a_repo_not_in_polyfill_is_not_enqueued() {
        let (_serial, fixtures) = fixtures().await;
        for f in fixtures {
            enable_flag(&f.state).await;
            seed_api_session(&f, Some(COVERING)).await;
            seed_polyfill_repo(&f).await;
            set_verdict(&f, "present").await;
            exec(
                &f.state,
                "UPDATE happyview_space_repo_state SET host_mode = 'native' WHERE space_id = ?",
                &[&f.space_id],
            )
            .await;

            assert!(check(&f.state, &f.session).await.unwrap().is_empty());
            assert!(jobs_for(&f).await.is_empty(), "{}", backend(&f));
            disable_flag(&f.state).await;
        }
    }

    /// A grant read in an earlier token's lifetime doesn't count until the
    /// session's tokens are refreshed.
    #[tokio::test]
    async fn a_grant_from_an_earlier_token_does_not_count() {
        let (_serial, fixtures) = fixtures().await;
        for f in fixtures {
            enable_flag(&f.state).await;
            seed_api_session(&f, Some(COVERING)).await;
            exec(
                &f.state,
                "UPDATE happyview_dpop_sessions SET token_expires_at = ? WHERE dpop_key_id = ?",
                &["2020-01-01T00:00:00+00:00", &f.session.dpop_key_id],
            )
            .await;
            seed_polyfill_repo(&f).await;
            set_verdict(&f, "present").await;

            assert!(check(&f.state, &f.session).await.unwrap().is_empty());
            assert!(jobs_for(&f).await.is_empty(), "{}", backend(&f));
            disable_flag(&f.state).await;
        }
    }

    /// With no verdict on record, nothing is enqueued now; a later check,
    /// once detection has answered, may.
    #[tokio::test]
    async fn an_unknown_pds_enqueues_nothing() {
        let (_serial, fixtures) = fixtures().await;
        for f in fixtures {
            enable_flag(&f.state).await;
            seed_api_session(&f, Some(COVERING)).await;
            // A PDS no other test has a verdict for, which answers nothing
            // conclusive to the background probe.
            let pds = wiremock::MockServer::start().await;
            exec(
                &f.state,
                "UPDATE happyview_dpop_sessions SET pds_url = ? WHERE dpop_key_id = ?",
                &[&pds.uri(), &f.session.dpop_key_id],
            )
            .await;
            seed_polyfill_repo(&f).await;

            assert!(check(&f.state, &f.session).await.unwrap().is_empty());
            assert!(jobs_for(&f).await.is_empty(), "{}", backend(&f));
            disable_flag(&f.state).await;
        }
    }

    /// An empty repo moves only for a grant to create records in its space.
    #[tokio::test]
    async fn an_empty_repo_needs_a_grant_to_create_in_its_space() {
        let (_serial, fixtures) = fixtures().await;
        for f in fixtures {
            enable_flag(&f.state).await;
            seed_api_session(
                &f,
                Some(
                    "atproto space:com.example.forum?authority=*&collection=com.example.forum.post&action=read",
                ),
            )
            .await;
            seed_empty_polyfill_repo(&f).await;
            set_verdict(&f, "present").await;
            assert!(check(&f.state, &f.session).await.unwrap().is_empty());

            exec(
                &f.state,
                "UPDATE happyview_dpop_sessions SET granted_scope = ? WHERE dpop_key_id = ?",
                &[COVERING, &f.session.dpop_key_id],
            )
            .await;
            assert_eq!(
                check(&f.state, &f.session).await.unwrap(),
                vec![f.space_id.clone()],
                "{}",
                backend(&f)
            );
            disable_flag(&f.state).await;
        }
    }

    /// An account whose DID document names no `#atproto_kem` key isn't
    /// ready, and nothing is enqueued.
    #[tokio::test]
    async fn an_account_without_a_kem_key_enqueues_nothing() {
        let (_serial, fixtures) = fixtures().await;
        for f in fixtures {
            enable_flag(&f.state).await;
            seed_api_session(&f, Some(COVERING)).await;
            seed_polyfill_repo(&f).await;
            set_verdict(&f, "present").await;
            serve_did_doc(&f, false, PDS).await;

            assert!(check(&f.state, &f.session).await.unwrap().is_empty());
            assert!(jobs_for(&f).await.is_empty(), "{}", backend(&f));
            disable_flag(&f.state).await;
        }
    }

    /// A key published with another PDS named isn't ready for this one.
    #[tokio::test]
    async fn a_kem_key_on_another_pds_enqueues_nothing() {
        let (_serial, fixtures) = fixtures().await;
        for f in fixtures {
            enable_flag(&f.state).await;
            seed_api_session(&f, Some(COVERING)).await;
            seed_polyfill_repo(&f).await;
            set_verdict(&f, "present").await;
            serve_did_doc(&f, true, "https://other-pds.example").await;

            assert!(check(&f.state, &f.session).await.unwrap().is_empty());
            assert!(jobs_for(&f).await.is_empty(), "{}", backend(&f));
            disable_flag(&f.state).await;
        }
    }

    /// A DID document that can't be read enqueues nothing, and is no error.
    #[tokio::test]
    async fn an_unreadable_did_document_enqueues_nothing() {
        let (_serial, fixtures) = fixtures().await;
        for f in fixtures {
            enable_flag(&f.state).await;
            seed_api_session(&f, Some(COVERING)).await;
            seed_polyfill_repo(&f).await;
            set_verdict(&f, "present").await;
            f.plc.reset().await;

            assert!(check(&f.state, &f.session).await.unwrap().is_empty());
            assert!(jobs_for(&f).await.is_empty(), "{}", backend(&f));
            disable_flag(&f.state).await;
        }
    }

    #[test]
    fn a_warning_is_given_at_most_once_per_interval() {
        let slot = std::sync::Mutex::new(None);
        assert!(warn_slot(&slot));
        assert!(!warn_slot(&slot));
    }

    #[test]
    fn a_session_is_checked_on_use_at_most_once_per_interval() {
        let session = ApiSession {
            api_client_id: "c".into(),
            did: format!("did:plc:{}", uuid::Uuid::new_v4().simple()),
            dpop_key_id: "k".into(),
        };
        assert!(claim(&session, USE_INTERVAL));
        assert!(!claim(&session, USE_INTERVAL));
        // A registration always checks.
        assert!(claim(&session, Duration::ZERO));
    }
}
