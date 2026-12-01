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
//! - the session's granted scope (as the authorization server reported it,
//!   never the scopes the app registered) permits writing the repo's records
//!   in that space, as the job itself checks;
//! - the user's PDS serves spaces ([`Verdict::Present`]).
//!
//! The last one is what makes a PDS that gains spaces support trigger the
//! migration: the verdict is re-read at each check, so the next session use
//! after it turns `present` enqueues.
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
use crate::spaces::polyfill_consent::{self as consent, Verdict};

/// How often one session's use is checked again.
///
/// Every authenticated API-client request passes through here, and a check
/// reads the database, so a busy session is checked at most this often. It
/// also bounds how late a verdict flip is noticed, beside the verdict's own
/// one-hour cache.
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

/// When each session was last checked.
static LAST_CHECKED: LazyLock<std::sync::Mutex<HashMap<String, Instant>>> =
    LazyLock::new(Default::default);

/// Claim this session's check slot, unless it was checked within `interval`.
fn claim(session: &ApiSession, interval: Duration) -> bool {
    let now = Instant::now();
    let mut last = LAST_CHECKED.lock().unwrap_or_else(|e| e.into_inner());
    // Bound memory: forget sessions not seen for an interval.
    if last.len() > 10_000 {
        last.retain(|_, at| now.duration_since(*at) < interval);
    }
    let key = session.key();
    if last
        .get(&key)
        .is_some_and(|at| now.duration_since(*at) < interval)
    {
        return false;
    }
    last.insert(key, now);
    true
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
/// whose repo was enqueued; one already queued is not enqueued again.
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

    // What the authorization server granted. A session whose grant HappyView
    // has not read yet has none on record, and is checked again later.
    let Some((Some(granted), _)) = crate::oauth::sessions::get_granted_scope_and_expiry(
        &state.db,
        state.db_backend,
        &session.api_client_id,
        &session.did,
        &session.dpop_key_id,
    )
    .await?
    else {
        return Ok(Vec::new());
    };
    if !granted
        .split_whitespace()
        .any(happyview_scopes::is_space_scope)
    {
        return Ok(Vec::new());
    }

    let repos = crate::spaces::db::list_polyfill_repos_for_author(
        &state.db,
        state.db_backend,
        &session.did,
    )
    .await?;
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
        if crate::jobs::native::migrate_space_repo::scope_permits_migration(
            &granted,
            &author_did,
            &space,
            &collections,
        ) {
            covered.push(space_id);
        }
    }
    if covered.is_empty() {
        return Ok(Vec::new());
    }

    if pds_verdict(state, session).await? != Verdict::Present {
        return Ok(Vec::new());
    }

    let mut enqueued = Vec::new();
    for space_id in covered {
        match enqueue(state, session, &space_id).await {
            Ok(Some(job_id)) => {
                tracing::info!(
                    did = %session.did,
                    space_id,
                    job_id,
                    "enqueued space repo migration"
                );
                enqueued.push(space_id);
            }
            Ok(None) => {}
            Err(e) => {
                tracing::warn!(did = %session.did, space_id, error = %e, "failed to enqueue migration");
            }
        }
    }
    Ok(enqueued)
}

/// Whether the session user's PDS serves spaces. The cached verdict, or, when
/// there is no conclusive one, a probe now: this runs off the request path.
async fn pds_verdict(state: &AppState, session: &ApiSession) -> Result<Verdict, AppError> {
    let Some(pds) =
        consent::session_pds(state, &session.api_client_id, &session.dpop_key_id).await?
    else {
        return Ok(Verdict::Unknown);
    };
    let probe = consent::ProbeSession {
        did: session.did.clone(),
        api_client_id: session.api_client_id.clone(),
        dpop_key_id: session.dpop_key_id.clone(),
    };
    let cached = consent::cached_verdict(state, &pds, Some(probe.clone())).await;
    if cached != Verdict::Unknown {
        return Ok(cached);
    }
    Ok(consent::refresh_verdict(state, &pds, Some(&probe)).await)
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

/// Enqueue one repo's migration with this session, unless one is queued.
///
/// TODO(HAP-584): call migrate-core's `enqueue_space_migration` once it lands;
/// this stand-in only exists so the trigger can be built and tested first.
async fn enqueue(
    state: &AppState,
    session: &ApiSession,
    space_id: &str,
) -> Result<Option<String>, AppError> {
    let sql = adapt_sql(
        "SELECT COUNT(*) FROM happyview_jobs WHERE job_type = ? AND created_by = ? \
         AND status IN ('pending', 'running', 'paused') AND input LIKE ?",
        state.db_backend,
    );
    let (active,): (i64,) = crate::db::query_as(&sql)
        .bind(crate::jobs::native::migrate_space_repo::JOB_TYPE)
        .bind(&session.did)
        .bind(format!("%\"space_id\":\"{space_id}\"%"))
        .fetch_one(&state.db)
        .await
        .map_err(|e| AppError::Internal(format!("failed to read queued migrations: {e}")))?;
    if active > 0 {
        return Ok(None);
    }
    let input = serde_json::json!({ "space_id": space_id, "author_did": session.did });
    crate::jobs::db::create_job(
        state,
        crate::jobs::native::migrate_space_repo::JOB_TYPE,
        &input,
        &session.did,
        false,
        Some(&session.api_client_id),
        Some(&session.dpop_key_id),
    )
    .await
    .map(Some)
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
    }

    /// The migration flag is instance-wide, and the Postgres database is
    /// shared, so these tests take turns.
    static SERIAL: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

    async fn fixtures() -> (tokio::sync::MutexGuard<'static, ()>, Vec<Fixture>) {
        let serial = SERIAL.lock().await;
        let mut out = Vec::new();
        for (pool, backend) in crate::test_support::test_pools().await {
            let state = crate::test_support::test_state_with_pool_on(pool, backend);
            let n = uuid::Uuid::new_v4().simple().to_string();
            let session = ApiSession {
                api_client_id: format!("c-{n}"),
                did: format!("did:plc:{}", &n[..24]),
                dpop_key_id: format!("k-{n}"),
            };
            out.push(Fixture {
                state,
                session,
                space_id: format!("space-{n}"),
            });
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
            "INSERT INTO happyview_dpop_sessions (id, api_client_id, dpop_key_id, user_did, access_token_enc, scopes, granted_scope, pds_url, created_at, updated_at) \
             VALUES (?, ?, ?, ?, ?, 'atproto', ?, ?, ?, ?)",
            f.state.db_backend,
        );
        crate::db::query(&sql)
            .bind(format!("s-{}", s.dpop_key_id))
            .bind(&s.api_client_id)
            .bind(&s.dpop_key_id)
            .bind(&s.did)
            .bind(vec![0u8])
            .bind(granted)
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
        let (did, id) = (&f.session.did, &f.space_id);
        let now = now_rfc3339();
        exec(
            &f.state,
            "INSERT INTO happyview_spaces (id, did, authority_did, creator_did, type_nsid, skey, read_policy, write_policy, app_access, config, created_at, updated_at) \
             VALUES (?, ?, ?, ?, 'com.example.forum', ?, ?, ?, ?, '{}', ?, ?)",
            &[id, did, did, did, id, MEMBER_LIST, MEMBER_LIST, OPEN, &now, &now],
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
        exec(
            &f.state,
            "INSERT INTO happyview_space_records (uri, space_id, author_did, collection, rkey, record, cid, indexed_at) \
             VALUES (?, ?, ?, 'com.example.forum.post', 'r1', '{}', 'bafyfake', ?)",
            &[&format!("at://{did}/space/{id}/r1"), id, did, &now],
        )
        .await;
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

    const COVERING: &str = "atproto space:com.example.forum?collection=com.example.forum.post";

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
        }
    }

    #[tokio::test]
    async fn a_grant_for_another_space_type_enqueues_nothing() {
        let (_serial, fixtures) = fixtures().await;
        for f in fixtures {
            enable_flag(&f.state).await;
            seed_api_session(
                &f,
                Some("atproto space:com.example.chat?collection=com.example.forum.post"),
            )
            .await;
            seed_polyfill_repo(&f).await;
            set_verdict(&f, "present").await;

            assert!(check(&f.state, &f.session).await.unwrap().is_empty());
            assert!(jobs_for(&f).await.is_empty(), "{}", backend(&f));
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
                    "atproto space:com.example.forum?collection=com.example.forum.post&action=read",
                ),
            )
            .await;
            seed_polyfill_repo(&f).await;
            set_verdict(&f, "present").await;

            assert!(check(&f.state, &f.session).await.unwrap().is_empty());
            assert!(jobs_for(&f).await.is_empty(), "{}", backend(&f));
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
        }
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
