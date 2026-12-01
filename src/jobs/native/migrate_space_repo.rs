//! `happyview.migrate-space-repo`: move one permissioned repo to the user's PDS.
//!
//! HappyView's spaces storage is a polyfill for PDSes that cannot host spaces
//! themselves. This job moves a repo off it: replay the repo's records into the
//! user's PDS, verify the handoff, and only then switch the source of truth.
//!
//! The job keeps three properties:
//!
//! - **Nothing is deleted.** The local copy becomes the index, which is also
//!   what makes the switch reversible if a PDS later drops support.
//! - **Every migration is verified.** The PDS's signed commit must both
//!   authenticate *and* agree with a fold over the records we sent. If either
//!   check fails, the repo returns to `polyfill`.
//! - **Consent is the OAuth grant.** Without a session carrying `space:` scope
//!   the job cannot write to the PDS, and it is skipped rather than failed.

use crate::AppState;
use crate::error::AppError;
use crate::spaces::host_mode::{HostMode, can_transition};
use crate::spaces::lthash::{self, LtHashState};
use crate::spaces::types::SpaceRecord;
use crate::spaces::{db, native_client};

use super::super::{Job, db as jobs_db};
use super::NativeOutcome;

pub const JOB_TYPE: &str = "happyview.migrate-space-repo";

/// Records per `applyWrites` call.
///
/// Sized so a large repo is not sent as one request the PDS may refuse, and so
/// progress is visible while the job runs.
const BATCH_SIZE: usize = 50;

struct Input {
    space_id: String,
    author_did: String,
}

fn parse_input(input: &serde_json::Value) -> Option<Input> {
    Some(Input {
        space_id: input.get("space_id")?.as_str()?.to_string(),
        author_did: input.get("author_did")?.as_str()?.to_string(),
    })
}

/// The session a migration job writes to the PDS with.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MigrationVia {
    /// The author's HappyView sign-in session (`happyview_oauth_sessions`).
    OAuthSession,
    /// An API client's DPoP session for the author
    /// (`happyview_dpop_sessions`), named by its client and key.
    ApiClient {
        api_client_id: String,
        dpop_key_id: String,
    },
}

/// What [`enqueue_space_migration`] did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Enqueued {
    /// A new migration job, with its id.
    New(String),
    /// A migration of this repo is already pending, running, pausing, paused
    /// or cancelling; nothing was enqueued. Carries that job's id.
    AlreadyPending(String),
    /// The repo's last migration runs ended without moving it, the latest
    /// within its backoff ([`COOLDOWNS`]); nothing was enqueued before
    /// `until`. `reason` is how the latest one ended.
    CoolingDown {
        until: chrono::DateTime<chrono::Utc>,
        reason: String,
    },
    /// The repo is not one to migrate automatically, for `reason`
    /// (`authority_repo`); nothing was enqueued.
    Skipped(&'static str),
}

/// How long after a migration run that didn't move the repo the next one
/// waits, by how many such runs came in a row: the last entry for any more.
/// A run that moved the repo resets the count.
pub const COOLDOWNS: [chrono::Duration; 4] = [
    chrono::Duration::minutes(10),
    chrono::Duration::hours(1),
    chrono::Duration::hours(6),
    chrono::Duration::hours(24),
];

/// Skip reasons that wait on something outside HappyView, always given the
/// shortest cooldown.
pub const WAITING_ON_OTHERS: [&str; 4] = [
    "awaiting_authorization",
    "no_kem_key",
    "did_unresolved",
    "pds_mismatch",
];

/// The dedupe key of the migration of one repo: `space_id` and `author_did`,
/// joined by the unit separator, which occurs in neither.
fn dedupe_key(space_id: &str, author_did: &str) -> String {
    format!("{space_id}\u{1f}{author_did}")
}

/// Whether `author_did`'s repo in `space` is the space authority's own.
/// HappyView hosts the space and writes its published records there, so it
/// never migrates automatically.
pub fn is_authority_repo(space: &crate::spaces::types::Space, author_did: &str) -> bool {
    space.authority_did == author_did || space.did == author_did
}

/// Whether a finished migration job moved the repo (or found it moved).
fn moved_the_repo(status: &str, result: Option<&str>) -> bool {
    status == "completed"
        && result
            .and_then(|r| serde_json::from_str::<serde_json::Value>(r).ok())
            .and_then(|r| r.get("status").and_then(|s| s.as_str()).map(str::to_string))
            .is_some_and(|s| s == "migrated" || s == "already-native")
}

/// How a finished job that didn't move the repo ended, for
/// [`Enqueued::CoolingDown`]: its result's reason or status, or its job status.
fn how_it_ended(status: &str, result: Option<&str>) -> String {
    let result = result.and_then(|r| serde_json::from_str::<serde_json::Value>(r).ok());
    let field = |name: &str| {
        result
            .as_ref()
            .and_then(|r| r.get(name))
            .and_then(|v| v.as_str())
            .map(str::to_string)
    };
    field("reason")
        .or_else(|| field("status"))
        .unwrap_or_else(|| status.to_string())
}

/// When the repo may next be migrated, if its recent runs ended without
/// moving it: the latest's end plus the backoff for how many came in a row.
async fn cooling_down(
    state: &AppState,
    key: &str,
) -> Result<Option<(chrono::DateTime<chrono::Utc>, String)>, AppError> {
    let sql = crate::db::adapt_sql(
        "SELECT status, result, completed_at FROM happyview_jobs \
          WHERE job_type = ? AND dedupe_key = ? AND completed_at IS NOT NULL \
          ORDER BY completed_at DESC LIMIT ?",
        state.db_backend,
    );
    let rows: Vec<(String, Option<String>, String)> = crate::db::query_as(&sql)
        .bind(JOB_TYPE)
        .bind(key)
        .bind(COOLDOWNS.len() as i64)
        .fetch_all(&state.db)
        .await
        .map_err(|e| AppError::Internal(format!("failed to read past migrations: {e}")))?;
    let in_a_row = rows
        .iter()
        .take_while(|(status, result, _)| !moved_the_repo(status, result.as_deref()))
        .count();
    let Some((status, result, ended)) = rows.first().filter(|_| in_a_row > 0) else {
        return Ok(None);
    };
    let Ok(ended) = chrono::DateTime::parse_from_rfc3339(ended) else {
        return Ok(None);
    };
    let reason = how_it_ended(status, result.as_deref());
    // A run skipped while waiting on something outside HappyView wrote
    // nothing, and what ends the wait (a new grant, the PDS publishing the
    // account's key, the DID document readable again, a session at the
    // account's PDS) can't be waited on for a day: it always waits the
    // shortest time.
    let tier = if WAITING_ON_OTHERS.contains(&reason.as_str()) {
        1
    } else {
        in_a_row.min(COOLDOWNS.len())
    };
    let until = ended.with_timezone(&chrono::Utc) + COOLDOWNS[tier - 1];
    Ok((chrono::Utc::now() < until).then_some((until, reason)))
}

/// The id of the repo's active migration job, if any.
async fn active_migration(state: &AppState, key: &str) -> Result<Option<String>, AppError> {
    let sql = crate::db::adapt_sql(
        "SELECT id FROM happyview_jobs WHERE job_type = ? AND dedupe_key = ? \
           AND status IN ('pending', 'running', 'pausing', 'paused', 'cancelling')",
        state.db_backend,
    );
    let row: Option<(String,)> = crate::db::query_as(&sql)
        .bind(JOB_TYPE)
        .bind(key)
        .fetch_optional(&state.db)
        .await
        .map_err(|e| AppError::Internal(format!("failed to read active migration: {e}")))?;
    Ok(row.map(|(id,)| id))
}

/// Enqueue the migration of `author_did`'s repo in `space_id`, unless one is
/// already active for that repo.
///
/// Every path that starts a migration goes through here, so two jobs never
/// move the same repo at once. The guard is a unique index, so it holds
/// across instances sharing one database. The caller checks the
/// `feature.spaces_pds_migration` flag and the author's grant; this checks
/// neither.
///
/// When a migration is already active, `via` is dropped: that job keeps the
/// session it was enqueued with. Should that session no longer work, the job
/// ends, and the next enqueue creates one with the newer session.
///
/// Nothing is enqueued for the space authority's own repo
/// ([`Enqueued::Skipped`]), or while the repo's recent runs ended without
/// moving it ([`Enqueued::CoolingDown`]): a run that failed, stopped, or was
/// cancelled waits 10 minutes, then 1 hour, 6 hours and 24 hours as more come
/// in a row. One skipped while waiting on something outside HappyView
/// ([`WAITING_ON_OTHERS`]) always waits 10 minutes, so a new grant, or an
/// account its PDS made ready, is acted on soon.
pub async fn enqueue_space_migration(
    state: &AppState,
    space_id: &str,
    author_did: &str,
    via: MigrationVia,
) -> Result<Enqueued, AppError> {
    let space = {
        let mut conn = state
            .db
            .acquire()
            .await
            .map_err(|e| AppError::Internal(format!("failed to acquire connection: {e}")))?;
        db::get_space(&mut *conn, state.db_backend, space_id).await?
    };
    if space.is_some_and(|space| is_authority_repo(&space, author_did)) {
        return Ok(Enqueued::Skipped("authority_repo"));
    }
    let key = dedupe_key(space_id, author_did);
    if let Some(id) = active_migration(state, &key).await? {
        return Ok(Enqueued::AlreadyPending(id));
    }
    if let Some((until, reason)) = cooling_down(state, &key).await? {
        return Ok(Enqueued::CoolingDown { until, reason });
    }

    let input = serde_json::json!({ "space_id": space_id, "author_did": author_did });
    let (api_client_id, dpop_key_id) = match &via {
        MigrationVia::OAuthSession => (None, None),
        MigrationVia::ApiClient {
            api_client_id,
            dpop_key_id,
        } => (Some(api_client_id.as_str()), Some(dpop_key_id.as_str())),
    };
    let created = jobs_db::create_job_once(
        state,
        JOB_TYPE,
        &key,
        &input,
        author_did,
        api_client_id,
        dpop_key_id,
    )
    .await?;
    Ok(match created {
        jobs_db::CreatedOnce::Created(id) => Enqueued::New(id),
        jobs_db::CreatedOnce::AlreadyActive(id) => Enqueued::AlreadyPending(id),
    })
}

/// The scope string a stored OAuth session was granted.
///
/// Read from the persisted session rather than from what was *requested* at
/// login: the two differ whenever a user declines part of a consent screen, and
/// acting on the request would enqueue migrations that cannot run.
pub async fn granted_scope(state: &AppState, did: &str) -> Result<Option<String>, AppError> {
    let data = crate::auth::oauth_store::stored_session_json(
        &state.db,
        state.db_backend,
        crate::auth::oauth_store::SESSIONS_TABLE,
        did,
        state.config.keyring().as_ref(),
    )
    .await
    .map_err(|e| AppError::Internal(format!("failed to read oauth session: {e}")))?;

    let Some(data) = data else {
        return Ok(None);
    };
    let parsed: serde_json::Value = serde_json::from_str(&data)
        .map_err(|e| AppError::Internal(format!("oauth session is not valid JSON: {e}")))?;

    Ok(parsed
        .get("token_set")
        .and_then(|t| t.get("scope"))
        .and_then(|s| s.as_str())
        .map(str::to_string))
}

/// Whether a session may write this space's records on the user's behalf.
///
/// Replay creates every record, so this checks create permission for each
/// collection under the space's type.
pub fn scope_permits_migration(
    scope: &str,
    author_did: &str,
    space: &crate::spaces::types::Space,
    collections: &[String],
) -> bool {
    let granted = happyview_scopes::ScopePermissions::parse(scope);
    // An empty repo has no collection to test, so a covering read grant is
    // enough to establish the app was given this space at all.
    if collections.is_empty() {
        return granted.allows_space_for_user(
            author_did,
            &space.type_nsid,
            &space.authority_did,
            &space.skey,
            happyview_scopes::SpaceTarget::Read,
        );
    }
    collections.iter().all(|collection| {
        granted.allows_space_for_user(
            author_did,
            &space.type_nsid,
            &space.authority_did,
            &space.skey,
            happyview_scopes::SpaceTarget::Write {
                action: happyview_scopes::SpaceAction::Create,
                collection,
            },
        )
    })
}

/// Move a repo's mode, refusing transitions the flow does not define.
async fn set_mode(state: &AppState, input: &Input, to: HostMode) -> Result<(), AppError> {
    let mut conn = state
        .db
        .acquire()
        .await
        .map_err(|e| AppError::Internal(format!("failed to acquire connection: {e}")))?;
    let mut repo_state = db::get_or_create_repo_state(
        &mut conn,
        state.db_backend,
        &input.space_id,
        &input.author_did,
    )
    .await?;

    if repo_state.host_mode == to {
        return Ok(());
    }
    if !can_transition(repo_state.host_mode, to) {
        return Err(AppError::Internal(format!(
            "illegal host mode transition {} -> {to}",
            repo_state.host_mode
        )));
    }

    repo_state.host_mode = to;
    db::update_repo_state(&mut *conn, state.db_backend, &repo_state).await
}

/// Return the repo to polyfill after a run that did not hand off, and release
/// any hold on its writes.
///
/// Only a `migrating` repo goes back, and under the space's write lock, the
/// one the hand-off flips under: a run that failed late, after another run
/// that took its job over finished the move, leaves the native repo alone.
async fn revert(state: &AppState, input: &Input) -> Result<(), AppError> {
    use crate::spaces::service;
    let mut tx = service::begin_space_write(state, &input.space_id).await?;
    if let Some(mut repo_state) = db::read_repo_state(
        &mut tx,
        state.db_backend,
        &input.space_id,
        &input.author_did,
    )
    .await?
        && repo_state.host_mode == HostMode::Migrating
    {
        repo_state.host_mode = HostMode::Polyfill;
        db::update_repo_state(&mut *tx, state.db_backend, &repo_state).await?;
    }
    service::release_writes(
        &mut *tx,
        state.db_backend,
        &input.space_id,
        &input.author_did,
    )
    .await?;
    tx.commit()
        .await
        .map_err(|e| AppError::Internal(format!("failed to return the repo: {e}")))
}

/// Whether `author_did`'s repo in `space` is the space authority's own.
pub fn is_authority_repo(space: &crate::spaces::types::Space, author_did: &str) -> bool {
    space.authority_did == author_did || space.did == author_did
}

/// [`skipped`], with the repo returned to polyfill first: a run resumed after
/// an interruption may have moved it to `migrating` before it found reason
/// to skip.
async fn skipped_after_revert(
    state: &AppState,
    input: &Input,
    reason: &str,
    detail: &str,
) -> NativeOutcome {
    if let Err(e) = revert(state, input).await {
        tracing::error!(
            space_id = %input.space_id,
            author_did = %input.author_did,
            error = %e,
            "failed to return repo to polyfill before skipping its migration"
        );
    }
    skipped(reason, detail)
}

fn skipped(reason: &str, detail: &str) -> NativeOutcome {
    // A skip completes the job rather than failing it. An account that has not
    // authorized HappyView is an expected state, and reporting it as an error
    // would send operators after a problem that does not exist.
    NativeOutcome::Completed(serde_json::json!({
        "status": "skipped",
        "reason": reason,
        "detail": detail,
    }))
}

pub async fn run(state: &AppState, job: &Job) -> NativeOutcome {
    let Some(input) = parse_input(&job.input) else {
        return NativeOutcome::Failed("input must carry space_id and author_did".to_string());
    };

    match migrate(state, job, &input).await {
        Ok(outcome) => outcome,
        Err(e) => failed(state, job, &input, e).await,
    }
}

/// The outcome of a run that failed. A failure returns the repo to
/// polyfill: migration never modifies the local copy, so the user's repo
/// keeps working as it did. Unless the run's job was taken over while it
/// failed (a run stuck in a call to the PDS across the takeover): the run
/// that took it may have moved the repo on already, and the mode is its.
async fn failed(state: &AppState, job: &Job, input: &Input, e: AppError) -> NativeOutcome {
    // A run whose job was taken over leaves the repo to the run that took
    // it, holds included: a hold row is the repo's, likely the new run's own
    // by now, and one this run left runs out on its own.
    if jobs_db::should_stop(state, &job.id).await != Some("lost")
        && let Err(revert) = revert(state, input).await
    {
        tracing::error!(
            space_id = %input.space_id,
            author_did = %input.author_did,
            error = %revert,
            "failed to return repo to polyfill after a failed migration"
        );
    }
    NativeOutcome::Failed(format!("{e}"))
}

async fn migrate(state: &AppState, job: &Job, input: &Input) -> Result<NativeOutcome, AppError> {
    let space = {
        let mut conn = state
            .db
            .acquire()
            .await
            .map_err(|e| AppError::Internal(format!("failed to acquire connection: {e}")))?;
        db::get_space(&mut *conn, state.db_backend, &input.space_id)
            .await?
            .ok_or_else(|| AppError::NotFound(format!("space {} not found", input.space_id)))?
    };

    // The space's own authority repo stays on HappyView, which hosts the
    // space: its published records are written here.
    if is_authority_repo(&space, &input.author_did) {
        return Ok(skipped_after_revert(
            state,
            input,
            "authority_repo",
            "a space's authority repo is not migrated automatically",
        )
        .await);
    }

    // Idempotent: the worker resumes interrupted jobs, and a repo already moved
    // must not be moved again.
    {
        let mut conn = state
            .db
            .acquire()
            .await
            .map_err(|e| AppError::Internal(format!("failed to acquire connection: {e}")))?;
        let repo_state = db::get_or_create_repo_state(
            &mut conn,
            state.db_backend,
            &input.space_id,
            &input.author_did,
        )
        .await?;
        if repo_state.host_mode == HostMode::Native {
            return Ok(NativeOutcome::Completed(serde_json::json!({
                "status": "already-native",
            })));
        }
    }

    let records = db::list_all_space_records(
        &state.db,
        state.db_backend,
        &input.space_id,
        &input.author_did,
    )
    .await?;

    let collections: Vec<String> = {
        let mut c: Vec<String> = records.iter().map(|r| r.collection.clone()).collect();
        c.sort();
        c.dedup();
        c
    };

    // Consent gate. Records written through an API client may belong to a DID
    // with no session here at all.
    let Some(scope) = granted_scope(state, &input.author_did).await? else {
        return Ok(skipped_after_revert(
            state,
            input,
            "awaiting_authorization",
            "no OAuth session is held for this account",
        )
        .await);
    };
    if !scope_permits_migration(&scope, &input.author_did, &space, &collections) {
        return Ok(skipped_after_revert(
            state,
            input,
            "awaiting_authorization",
            "the account's session does not grant space: access for this space",
        )
        .await);
    }

    let session = crate::repo::get_oauth_session(state, &input.author_did).await?;

    set_mode(state, input, HostMode::Migrating).await?;

    let space_uri = format!(
        "at://{}/space/{}/{}",
        space.did, space.type_nsid, space.skey
    );
    // The author's host, the one the session calls, to name the space in
    // the form it takes.
    let pds = Some(atrium_xrpc::XrpcClient::base_uri(&session));
    let send = |body: serde_json::Value| {
        let session = &session;
        let pds = pds.as_deref();
        async move {
            let space = body["space"].as_str().unwrap_or_default().to_string();
            crate::spaces::pds_support::with_space_uri_form(state, pds, &space, |space| {
                let mut body = body.clone();
                body["space"] = space.into();
                async move {
                    let resp = crate::repo::pds::pds_post_json_raw(
                        state,
                        session,
                        "com.atproto.space.applyWrites",
                        &body,
                    )
                    .await?;
                    if !resp.status().is_success() {
                        let detail = resp.text().await.unwrap_or_default();
                        return Err(AppError::Internal(format!(
                            "applyWrites rejected a batch: {detail}"
                        )));
                    }
                    Ok(())
                }
            })
            .await
        }
    };

    upload_blobs(state, &session, &input.author_did, &records).await?;

    // Replay in (collection, rkey) order, which is the order
    // `list_all_space_records` returns, so a resumed run repeats the same
    // sequence.
    let total = records.len();
    let batches = replay_batches(&space_uri, &input.author_did, &records)
        .into_iter()
        .zip(records.chunks(BATCH_SIZE).map(<[SpaceRecord]>::len));
    let replayed = replay(state, job, batches, total, &send).await?;
    if let Replayed::Stopped { reason, written } = replayed {
        return Ok(stopped(state, input, reason, written, total).await);
    }

    // Writes keep landing here while the repo is `migrating`. Each round
    // checks the PDS holds what was sent, then, under the space's write lock,
    // that nothing changed here since: if so the repo flips while no write
    // can land; if not, the change is sent and the round repeats.
    let mut sent = records;
    for round in 0..=CATCH_UP_ROUNDS {
        // Verify with two independent checks. Both must pass.
        // Authenticity: the commit is signed by, or MACed under, the author's key.
        let commit =
            native_client::get_verified_commit(state, &session, &space_uri, &input.author_did)
                .await?;

        // Agreement: the authenticated hash describes the records we sent. An
        // authentic commit can still summarise a different record set.
        if *commit.hash() != expected_commit_hash(&sent) {
            return Err(AppError::Internal(format!(
                "the PDS's commit does not describe the {} records we replayed; \
                 leaving this repo on HappyView",
                sent.len()
            )));
        }

        // The first catch-up leaves writes open; from the second, a repo
        // that keeps changing has its writes held for the round, so the
        // next hand-off finds it as sent.
        let hold = round >= 1;
        let now = match hand_off(state, job, input, &sent, commit.rev(), hold).await? {
            HandOff::Done => {
                // Writes made on the PDS since the verified commit, and any
                // notification of them dropped while the repo was migrating.
                if let Err(e) =
                    crate::spaces::native_sync::sync_repo(state, &space, &input.author_did).await
                {
                    tracing::warn!(
                        space_id = %input.space_id,
                        author_did = %input.author_did,
                        error = %e,
                        "first sync after a migration failed; the next one catches up"
                    );
                }
                return Ok(NativeOutcome::Completed(serde_json::json!({
                    "status": "migrated",
                    "records": sent.len(),
                    "rev": commit.rev(),
                })));
            }
            HandOff::AlreadyNative => {
                return Ok(NativeOutcome::Completed(serde_json::json!({
                    "status": "already-native",
                })));
            }
            HandOff::Stopped(reason) => {
                return Ok(stopped(state, input, reason, sent.len(), sent.len()).await);
            }
            HandOff::Changed(now) => now,
        };
        if round == CATCH_UP_ROUNDS {
            return Err(AppError::Internal(format!(
                "the repo kept changing while it was being moved; still different after \
                 {CATCH_UP_ROUNDS} catch-up rounds"
            )));
        }

        let changes = delta_writes(&sent, &now);
        let changed: Vec<SpaceRecord> = changes.iter().filter_map(|(_, r)| r.cloned()).collect();
        upload_blobs(state, &session, &input.author_did, &changed).await?;
        let count = changes.len();
        let batches = delta_batches(&space_uri, &input.author_did, &changes);
        if let Replayed::Stopped { reason, .. } = replay(state, job, batches, count, &send).await? {
            return Ok(stopped(state, input, reason, sent.len(), now.len()).await);
        }
        sent = now;
    }
    unreachable!("the last round returns")
}

/// How many times the hand-off sends the writes that landed during the
/// previous round before giving up. From the second round the repo's writes
/// are held, so a round normally finds nothing new; running out means the PDS
/// was slower than the hold several times over. The repo then stays on
/// HappyView, and a later run tries again.
const CATCH_UP_ROUNDS: usize = 5;

/// How long a catch-up round holds the repo's writes. Taken again each round,
/// and released by the hand-off or a failed or stopped run; a hold whose run
/// died runs out on its own.
const WRITE_HOLD: std::time::Duration = std::time::Duration::from_secs(30);

/// Upload the blobs `records` reference, which only HappyView holds: the PDS
/// needs them before it takes the writes that reference them, and it keeps
/// an upload only until a record does. One at a time, so only one copy is in
/// memory.
async fn upload_blobs(
    state: &AppState,
    session: &crate::HappyViewOAuthSession,
    author_did: &str,
    records: &[SpaceRecord],
) -> Result<(), AppError> {
    for cid in crate::spaces::blob_store::referenced_cids(records) {
        let Some((bytes, mime)) =
            crate::spaces::blob_store::get(&state.db, state.db_backend, author_did, &cid).await?
        else {
            continue;
        };
        let resp = crate::repo::pds::pds_post_blob(state, session, &mime, bytes).await?;
        if !resp.status().is_success() {
            return Err(AppError::Internal(format!(
                "the PDS refused blob {cid} ({})",
                resp.status()
            )));
        }
    }
    Ok(())
}

/// What [`hand_off`] found under the space's write lock.
#[derive(Debug)]
enum HandOff {
    /// The repo is native now.
    Done,
    /// The run was asked to stop, or lost its job; nothing was written.
    Stopped(&'static str),
    /// The repo here no longer matches what was sent; nothing was written.
    /// Carries the records as they are now.
    Changed(Vec<SpaceRecord>),
    /// Already native: another run, which took this one's job over, moved it.
    AlreadyNative,
}

/// Make the PDS the repo's source of truth, if the repo here is still exactly
/// `sent`, the set the PDS was just verified to hold.
///
/// Runs under the space's write lock, the one every write takes, and the
/// writes check the host mode again under it
/// ([`crate::spaces::service::ensure_still_hosted_here`]). So no write lands
/// between the comparison and the flip, and none lands here after it. The
/// cursor and the mode are written in one transaction, so a native repo is
/// never left without a cursor. A run asked to stop, or whose job was taken
/// over, writes neither.
async fn hand_off(
    state: &AppState,
    job: &Job,
    input: &Input,
    sent: &[SpaceRecord],
    rev: &str,
    hold_if_changed: bool,
) -> Result<HandOff, AppError> {
    use crate::spaces::service;
    if let Some(reason) = jobs_db::should_stop(state, &job.id).await {
        return Ok(HandOff::Stopped(reason));
    }
    let mut tx = service::begin_space_write(state, &input.space_id).await?;
    let mut repo_state = db::get_or_create_repo_state(
        &mut tx,
        state.db_backend,
        &input.space_id,
        &input.author_did,
    )
    .await?;
    // The mode first: a repo another run moved is not this run's to
    // compare, hold or send to.
    match repo_state.host_mode {
        HostMode::Migrating => {}
        // A run that took this one's job over finished the move.
        HostMode::Native => return Ok(HandOff::AlreadyNative),
        HostMode::Polyfill => {
            return Err(AppError::Internal(
                "the repo was returned to HappyView during its hand-off".into(),
            ));
        }
    }
    let now = db::list_all_space_records(
        &mut *tx,
        state.db_backend,
        &input.space_id,
        &input.author_did,
    )
    .await?;
    if !delta_writes(sent, &now).is_empty() {
        // Held in the transaction that read `now`, so no write lands
        // between the two.
        if hold_if_changed {
            let until = chrono::Utc::now().timestamp_millis() + WRITE_HOLD.as_millis() as i64;
            service::hold_writes(
                &mut tx,
                state.db_backend,
                &input.space_id,
                &input.author_did,
                until,
            )
            .await?;
            tx.commit()
                .await
                .map_err(|e| AppError::Internal(format!("failed to hold writes: {e}")))?;
        }
        return Ok(HandOff::Changed(now));
    }

    repo_state.sync_cursor = Some(rev.to_string());
    repo_state.host_mode = HostMode::Native;
    db::update_repo_state(&mut *tx, state.db_backend, &repo_state).await?;
    service::release_writes(
        &mut *tx,
        state.db_backend,
        &input.space_id,
        &input.author_did,
    )
    .await?;
    tx.commit()
        .await
        .map_err(|e| AppError::Internal(format!("failed to commit the hand-off: {e}")))?;
    Ok(HandOff::Done)
}

/// The writes that take a host holding `before` to `after`: each paired with
/// the record it writes, or `None` for a delete. In (collection, rkey) order.
fn delta_writes<'a>(
    before: &[SpaceRecord],
    after: &'a [SpaceRecord],
) -> Vec<(serde_json::Value, Option<&'a SpaceRecord>)> {
    use std::collections::BTreeMap;
    let key = |r: &SpaceRecord| (r.collection.clone(), r.rkey.clone());
    let before: BTreeMap<_, _> = before.iter().map(|r| (key(r), r.cid.as_str())).collect();
    let after: BTreeMap<_, _> = after.iter().map(|r| (key(r), r)).collect();

    let mut keys: Vec<&(String, String)> = before.keys().chain(after.keys()).collect();
    keys.sort();
    keys.dedup();
    keys.into_iter()
        .filter_map(|k| match (before.get(k), after.get(k)) {
            (None, Some(r)) => Some((write_op("create", r), Some(*r))),
            (Some(cid), Some(r)) if *cid != r.cid => Some((write_op("update", r), Some(*r))),
            (Some(_), None) => Some((
                serde_json::json!({
                    "$type": "com.atproto.space.applyWrites#delete",
                    "collection": k.0,
                    "rkey": k.1,
                }),
                None,
            )),
            _ => None,
        })
        .collect()
}

fn write_op(action: &str, r: &SpaceRecord) -> serde_json::Value {
    serde_json::json!({
        "$type": format!("com.atproto.space.applyWrites#{action}"),
        "collection": r.collection,
        "rkey": r.rkey,
        "value": r.record,
    })
}

/// [`delta_writes`] as `(applyWrites body, writes in it)` batches.
fn delta_batches(
    space_uri: &str,
    author_did: &str,
    writes: &[(serde_json::Value, Option<&SpaceRecord>)],
) -> Vec<(serde_json::Value, usize)> {
    writes
        .chunks(BATCH_SIZE)
        .map(|chunk| {
            let writes: Vec<serde_json::Value> = chunk.iter().map(|(w, _)| w.clone()).collect();
            (
                serde_json::json!({
                    "space": space_uri,
                    "repo": author_did,
                    "writes": writes,
                }),
                chunk.len(),
            )
        })
        .collect()
}

/// How far a replay got.
#[derive(Debug, PartialEq)]
enum Replayed {
    All,
    /// The run was asked to stop, or lost its job, after `written` records.
    Stopped {
        reason: &'static str,
        written: usize,
    },
}

/// Send each `(body, records in it)` batch in order with `send`, recording
/// progress after each, and asking before each whether the run is to stop: a
/// paused or cancelled job, or a run whose job was taken over, sends no more.
async fn replay<F, Fut>(
    state: &AppState,
    job: &Job,
    batches: impl IntoIterator<Item = (serde_json::Value, usize)>,
    total: usize,
    send: F,
) -> Result<Replayed, AppError>
where
    F: Fn(serde_json::Value) -> Fut,
    Fut: std::future::Future<Output = Result<(), AppError>>,
{
    let mut written = 0usize;
    for (body, records) in batches {
        if let Some(reason) = jobs_db::should_stop(state, &job.id).await {
            return Ok(Replayed::Stopped { reason, written });
        }
        send(body).await?;
        written += records;
        let _ = jobs_db::update_progress(
            state,
            &job.id,
            &serde_json::json!({ "records_written": written, "records_total": total }),
        )
        .await;
    }
    Ok(Replayed::All)
}

/// The outcome of a run that stopped before the handoff. Paused or
/// cancelled, the repo goes back to `polyfill`, as after a failure, since the
/// PDS holds only part of it; a resumed job replays from the start. A run
/// whose job was taken over leaves the mode to the run that took it.
async fn stopped(
    state: &AppState,
    input: &Input,
    reason: &'static str,
    written: usize,
    total: usize,
) -> NativeOutcome {
    if reason != "lost"
        && let Err(e) = revert(state, input).await
    {
        tracing::error!(
            space_id = %input.space_id,
            author_did = %input.author_did,
            error = %e,
            "failed to return repo to polyfill after a stopped migration"
        );
    }
    NativeOutcome::Completed(serde_json::json!({
        "status": "stopped",
        "stopped": reason,
        "records_written": written,
        "records_total": total,
    }))
}

/// The `applyWrites` bodies that replay a repo's records onto its new host.
///
/// Pure, so interop tests can send the migration's request bodies to real hosts
/// without an OAuth session.
pub fn replay_batches(
    space_uri: &str,
    author_did: &str,
    records: &[SpaceRecord],
) -> Vec<serde_json::Value> {
    records
        .chunks(BATCH_SIZE)
        .map(|chunk| {
            let writes: Vec<serde_json::Value> =
                chunk.iter().map(|r| write_op("create", r)).collect();
            serde_json::json!({
                "space": space_uri,
                "repo": author_did,
                "writes": writes,
            })
        })
        .collect()
}

/// The `applyWrites` bodies of a catch-up round: the writes that take a host
/// holding `before` to `after`.
///
/// Pure, like [`replay_batches`], so interop tests can send them to real hosts.
pub fn catch_up_batches(
    space_uri: &str,
    author_did: &str,
    before: &[SpaceRecord],
    after: &[SpaceRecord],
) -> Vec<serde_json::Value> {
    delta_batches(space_uri, author_did, &delta_writes(before, after))
        .into_iter()
        .map(|(body, _)| body)
        .collect()
}

/// The set hash a host must sign once it holds `records` and nothing else.
///
/// Folded over the CIDs HappyView stored, not ones the host reports: the check
/// is that the host re-derived the same CID from the same record value.
pub fn expected_commit_hash(records: &[SpaceRecord]) -> [u8; 32] {
    let mut fold = LtHashState::new();
    for r in records {
        fold.add(&lthash::record_element(&r.collection, &r.rkey, &r.cid));
    }
    fold.hash()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::spaces::types::{AppAccess, Policy, Space, SpaceConfig};

    const USER: &str = "did:plc:aaaaaaaaaaaaaaaaaaaaaaaa";

    fn a_space() -> Space {
        Space {
            id: "sp1".into(),
            did: USER.into(),
            authority_did: USER.into(),
            creator_did: USER.into(),
            type_nsid: "com.example.forum".into(),
            skey: "main".into(),
            display_name: None,
            description: None,
            read_policy: Policy::MemberList,
            write_policy: Policy::MemberList,
            app_access: AppAccess::Open,
            config: SpaceConfig::default(),
            revision: None,
            created_at: String::new(),
            updated_at: String::new(),
        }
    }

    #[test]
    fn input_requires_both_fields() {
        assert!(parse_input(&serde_json::json!({ "space_id": "s" })).is_none());
        assert!(parse_input(&serde_json::json!({ "author_did": "d" })).is_none());
        assert!(parse_input(&serde_json::json!({ "space_id": "s", "author_did": "d" })).is_some());
    }

    #[test]
    fn a_self_grant_permits_migrating_the_users_own_space() {
        // No `authority`: it defaults to `self`, the form a PDS stores.
        let scope = "space:com.example.forum?collection=com.example.a";
        let collections = vec!["com.example.a".to_string()];
        assert!(scope_permits_migration(
            scope,
            USER,
            &a_space(),
            &collections
        ));
        assert!(!scope_permits_migration(
            scope,
            "did:plc:bbbbbbbbbbbbbbbbbbbbbbbb",
            &a_space(),
            &collections
        ));
    }

    #[test]
    fn a_grant_covering_every_collection_permits_migration() {
        let scope = format!(
            "space:com.example.forum?authority={USER}&collection=com.example.a&collection=com.example.b"
        );
        let collections = vec!["com.example.a".to_string(), "com.example.b".to_string()];
        assert!(scope_permits_migration(
            &scope,
            USER,
            &a_space(),
            &collections
        ));
    }

    #[test]
    fn a_grant_missing_one_collection_does_not_permit_migration() {
        // Partial replay would leave the PDS holding a subset, which
        // verification rejects. Skipping first avoids the wasted writes.
        let scope = format!("space:com.example.forum?authority={USER}&collection=com.example.a");
        let collections = vec!["com.example.a".to_string(), "com.example.b".to_string()];
        assert!(!scope_permits_migration(
            &scope,
            USER,
            &a_space(),
            &collections
        ));
    }

    #[test]
    fn a_read_only_grant_does_not_permit_migration() {
        let scope = format!(
            "space:com.example.forum?authority={USER}&collection=com.example.a&action=read"
        );
        let collections = vec!["com.example.a".to_string()];
        assert!(!scope_permits_migration(
            &scope,
            USER,
            &a_space(),
            &collections
        ));
    }

    #[test]
    fn an_empty_repo_needs_only_a_covering_grant() {
        let scope = format!("space:com.example.forum?authority={USER}");
        assert!(scope_permits_migration(&scope, USER, &a_space(), &[]));

        let other = format!("space:com.example.other?authority={USER}");
        assert!(!scope_permits_migration(&other, USER, &a_space(), &[]));
    }

    #[test]
    fn a_grant_for_another_authority_does_not_permit_migration() {
        let scope = "space:com.example.forum?authority=did:plc:bbbbbbbbbbbbbbbbbbbbbbbb&collection=com.example.a";
        let collections = vec!["com.example.a".to_string()];
        assert!(!scope_permits_migration(
            scope,
            USER,
            &a_space(),
            &collections
        ));
    }

    /// A job to migrate `USER`'s repo in space `sp1`, and the state it runs
    /// on, with the repo mid-migration.
    async fn migrating() -> (AppState, Job, Input) {
        let state = crate::test_support::test_state_with_pool(
            crate::test_support::migrated_memory_pool().await,
        );
        let id = jobs_db::create_job(
            &state,
            JOB_TYPE,
            &serde_json::json!({ "space_id": "sp1", "author_did": USER }),
            USER,
            false,
            None,
            None,
        )
        .await
        .unwrap();
        let job = jobs_db::get_job(&state, &id).await.unwrap().unwrap();
        db::create_space(&state.db, state.db_backend, &a_space())
            .await
            .unwrap();
        let input = Input {
            space_id: "sp1".into(),
            author_did: USER.into(),
        };
        set_mode(&state, &input, HostMode::Migrating).await.unwrap();
        (state, job, input)
    }

    async fn ask(state: &AppState, job: &Job, status: &str) {
        crate::db::query("UPDATE happyview_jobs SET status = ? WHERE id = ?")
            .bind(status)
            .bind(&job.id)
            .execute(&state.db)
            .await
            .unwrap();
    }

    async fn repo(state: &AppState, input: &Input) -> crate::spaces::types::RepoState {
        let mut conn = state.db.acquire().await.unwrap();
        db::get_or_create_repo_state(
            &mut conn,
            state.db_backend,
            &input.space_id,
            &input.author_did,
        )
        .await
        .unwrap()
    }

    async fn set_job_status(state: &AppState, id: &str, status: &str) {
        let sql = crate::db::adapt_sql(
            "UPDATE happyview_jobs SET status = ? WHERE id = ?",
            state.db_backend,
        );
        crate::db::query(&sql)
            .bind(status)
            .bind(id)
            .execute(&state.db)
            .await
            .unwrap();
    }

    /// A state per backend under test, and a space id no other test uses
    /// (the Postgres database is shared).
    async fn enqueue_states() -> Vec<(AppState, String)> {
        crate::test_support::test_pools()
            .await
            .into_iter()
            .map(|(pool, backend)| {
                (
                    crate::test_support::test_state_with_pool_on(pool, backend),
                    format!("sp-{}", uuid::Uuid::new_v4().simple()),
                )
            })
            .collect()
    }

    /// End job `id` as `status`, with `result`, `ago` before now.
    async fn end_job(
        state: &AppState,
        id: &str,
        status: &str,
        result: serde_json::Value,
        ago: chrono::Duration,
    ) {
        let sql = crate::db::adapt_sql(
            "UPDATE happyview_jobs SET status = ?, result = ?, completed_at = ? WHERE id = ?",
            state.db_backend,
        );
        crate::db::query(&sql)
            .bind(status)
            .bind(result.to_string())
            .bind((chrono::Utc::now() - ago).to_rfc3339())
            .bind(id)
            .execute(&state.db)
            .await
            .unwrap();
    }

    async fn enqueue_new(state: &AppState, space: &str) -> String {
        match enqueue_space_migration(state, space, USER, MigrationVia::OAuthSession)
            .await
            .unwrap()
        {
            Enqueued::New(id) => id,
            other => panic!("expected a new job, got {other:?}"),
        }
    }

    /// A run skipped for want of authorization holds the next enqueue off
    /// for ten minutes, and says why.
    #[tokio::test]
    async fn a_skipped_run_cools_the_repo_down() {
        for (state, space) in enqueue_states().await {
            let id = enqueue_new(&state, &space).await;
            let skipped =
                serde_json::json!({ "status": "skipped", "reason": "awaiting_authorization" });
            end_job(
                &state,
                &id,
                "completed",
                skipped.clone(),
                chrono::Duration::zero(),
            )
            .await;
            let Enqueued::CoolingDown { until, reason } =
                enqueue_space_migration(&state, &space, USER, MigrationVia::OAuthSession)
                    .await
                    .unwrap()
            else {
                panic!("{:?}: cooling down", state.db_backend);
            };
            assert_eq!(reason, "awaiting_authorization");
            let wait = until - chrono::Utc::now();
            assert!(wait > chrono::Duration::minutes(9) && wait <= chrono::Duration::minutes(10));

            // Once the wait is over, the next one is enqueued.
            end_job(
                &state,
                &id,
                "completed",
                skipped,
                chrono::Duration::minutes(11),
            )
            .await;
            enqueue_new(&state, &space).await;
        }
    }

    /// A finished migration run of `space`'s repo, `ago` before now.
    async fn past_run(
        state: &AppState,
        space: &str,
        status: &str,
        result: serde_json::Value,
        ago: chrono::Duration,
    ) {
        let sql = crate::db::adapt_sql(
            "INSERT INTO happyview_jobs (id, job_type, status, input, result, created_by, \
             created_at, completed_at, dedupe_key) VALUES (?, ?, ?, '{}', ?, ?, ?, ?, ?)",
            state.db_backend,
        );
        let at = (chrono::Utc::now() - ago).to_rfc3339();
        crate::db::query(&sql)
            .bind(uuid::Uuid::new_v4().to_string())
            .bind(JOB_TYPE)
            .bind(status)
            .bind(result.to_string())
            .bind(USER)
            .bind(&at)
            .bind(&at)
            .bind(dedupe_key(space, USER))
            .execute(&state.db)
            .await
            .unwrap();
    }

    async fn wait_left(state: &AppState, space: &str) -> Option<chrono::Duration> {
        match enqueue_space_migration(state, space, USER, MigrationVia::OAuthSession)
            .await
            .unwrap()
        {
            Enqueued::CoolingDown { until, .. } => Some(until - chrono::Utc::now()),
            Enqueued::New(_) => None,
            other => panic!("{other:?}"),
        }
    }

    /// Each further run in a row that doesn't move the repo waits longer,
    /// up to a day; one that moves it starts over.
    #[tokio::test]
    async fn runs_that_keep_failing_back_off_until_one_moves_the_repo() {
        let null = serde_json::Value::Null;
        let migrated = serde_json::json!({ "status": "migrated" });
        let hours = chrono::Duration::hours;
        for (state, space) in enqueue_states().await {
            let backend = state.db_backend;
            // Two failures in a row: an hour after the latest.
            past_run(&state, &space, "failed", null.clone(), hours(3)).await;
            past_run(
                &state,
                &space,
                "failed",
                null.clone(),
                chrono::Duration::minutes(30),
            )
            .await;
            let left = wait_left(&state, &space).await.expect("cooling down");
            assert!(
                left > chrono::Duration::minutes(29) && left <= chrono::Duration::minutes(30),
                "{backend:?} {left}"
            );

            // Five in a row: a day after the latest.
            let other = format!("{space}-b");
            for ago in [50, 40, 30, 25] {
                past_run(&state, &other, "failed", null.clone(), hours(ago)).await;
            }
            past_run(&state, &other, "cancelled", null.clone(), hours(23)).await;
            let left = wait_left(&state, &other).await.expect("cooling down");
            assert!(left > hours(0) && left <= hours(1), "{backend:?} {left}");

            // A run that moved the repo starts over: failures before it
            // don't count.
            let third = format!("{space}-c");
            for ago in [50, 40, 30] {
                past_run(&state, &third, "failed", null.clone(), hours(ago)).await;
            }
            past_run(&state, &third, "completed", migrated.clone(), hours(20)).await;
            past_run(&state, &third, "failed", null.clone(), hours(1)).await;
            assert_eq!(wait_left(&state, &third).await, None, "{backend:?}");
        }
    }

    /// Skips for want of authorization never wait longer than the first
    /// tier, however many came in a row: a new grant must be acted on soon.
    /// An active job wins over a cooldown, and `already-native` resets one.
    #[tokio::test]
    async fn authorization_skips_wait_briefly_and_other_outcomes_reset_or_win() {
        let null = serde_json::Value::Null;
        let skipped =
            serde_json::json!({ "status": "skipped", "reason": "awaiting_authorization" });
        let minutes = chrono::Duration::minutes;
        for (state, space) in enqueue_states().await {
            for reason in WAITING_ON_OTHERS {
                let key = format!("{space}-{reason}");
                let waiting = serde_json::json!({ "status": "skipped", "reason": reason });
                for ago in [300, 200, 100, 5] {
                    past_run(&state, &key, "completed", waiting.clone(), minutes(ago)).await;
                }
                let left = wait_left(&state, &key).await.expect("cooling down");
                assert!(left <= minutes(5), "{reason}: {left}");
            }
        }
        for (state, space) in enqueue_states().await {
            let backend = state.db_backend;
            for ago in [300, 200, 100] {
                past_run(&state, &space, "completed", skipped.clone(), minutes(ago)).await;
            }
            past_run(&state, &space, "completed", skipped.clone(), minutes(5)).await;
            let left = wait_left(&state, &space).await.expect("cooling down");
            assert!(left <= minutes(5), "{backend:?} {left}");

            // A stopped run counts as not moved; an active job wins.
            let other = format!("{space}-b");
            past_run(
                &state,
                &other,
                "completed",
                serde_json::json!({ "status": "stopped" }),
                minutes(1),
            )
            .await;
            assert!(wait_left(&state, &other).await.is_some(), "{backend:?}");
            let sql = crate::db::adapt_sql(
                "INSERT INTO happyview_jobs (id, job_type, status, input, created_by, created_at, dedupe_key) \
                 VALUES (?, ?, 'pending', '{}', ?, ?, ?)",
                backend,
            );
            crate::db::query(&sql)
                .bind(format!("active-{other}"))
                .bind(JOB_TYPE)
                .bind(USER)
                .bind(crate::db::now_rfc3339())
                .bind(dedupe_key(&other, USER))
                .execute(&state.db)
                .await
                .unwrap();
            assert!(matches!(
                enqueue_space_migration(&state, &other, USER, MigrationVia::OAuthSession).await.unwrap(),
                Enqueued::AlreadyPending(id) if id == format!("active-{other}")
            ));

            // already-native resets.
            let third = format!("{space}-c");
            past_run(&state, &third, "failed", null.clone(), minutes(300)).await;
            past_run(
                &state,
                &third,
                "completed",
                serde_json::json!({ "status": "already-native" }),
                minutes(200),
            )
            .await;
            assert_eq!(wait_left(&state, &third).await, None, "{backend:?}");
        }
    }

    /// A space with a DID of its own enqueues its members' repos.
    #[tokio::test]
    async fn a_members_repo_in_a_space_with_its_own_did_is_enqueued() {
        for (state, space) in enqueue_states().await {
            let mut own = a_space();
            own.id = space.clone();
            own.skey = space.clone();
            own.did = "did:plc:spacespacespacespacespace".into();
            own.authority_did = own.did.clone();
            db::create_space(&state.db, state.db_backend, &own)
                .await
                .unwrap();
            enqueue_new(&state, &space).await;
            assert_eq!(
                enqueue_space_migration(
                    &state,
                    &space,
                    "did:plc:spacespacespacespacespace",
                    MigrationVia::OAuthSession
                )
                .await
                .unwrap(),
                Enqueued::Skipped("authority_repo")
            );
        }
    }

    /// The space authority's own repo is never enqueued.
    #[tokio::test]
    async fn an_authority_repo_is_never_enqueued() {
        for (state, space) in enqueue_states().await {
            let mut authored = a_space();
            authored.id = space.clone();
            authored.skey = space.clone();
            db::create_space(&state.db, state.db_backend, &authored)
                .await
                .unwrap();
            assert_eq!(
                enqueue_space_migration(&state, &space, USER, MigrationVia::OAuthSession)
                    .await
                    .unwrap(),
                Enqueued::Skipped("authority_repo")
            );
        }
    }

    /// The backfill keys finished migration jobs and the oldest active one
    /// per repo, and moves keys to the unit separator.
    #[tokio::test]
    async fn the_backfill_keys_older_migration_jobs() {
        for db in crate::test_support::pre_upgrade_pools().await {
            let state = crate::test_support::test_state_with_pool_on(db.pool.clone(), db.backend);
            let insert = |id: &'static str,
                          status: &'static str,
                          at: &'static str,
                          key: Option<&'static str>| {
                let sql = crate::db::adapt_sql(
                    "INSERT INTO happyview_jobs (id, job_type, status, input, created_by, created_at, dedupe_key) \
                     VALUES (?, ?, ?, ?, ?, ?, ?)",
                    db.backend,
                );
                let pool = db.pool.clone();
                async move {
                    crate::db::query(&sql)
                        .bind(id)
                        .bind(JOB_TYPE)
                        .bind(status)
                        .bind(
                            serde_json::json!({ "space_id": "sp", "author_did": USER }).to_string(),
                        )
                        .bind(USER)
                        .bind(at)
                        .bind(key)
                        .execute(&pool)
                        .await
                        .unwrap();
                }
            };
            insert("done", "failed", "2026-11-01T00:00:00Z", None).await;
            insert("older", "pending", "2026-11-02T00:00:00Z", None).await;
            insert("newer", "pending", "2026-11-03T00:00:00Z", None).await;
            let dir = match db.backend {
                crate::db::DatabaseBackend::Postgres => "postgres",
                crate::db::DatabaseBackend::Sqlite => "sqlite",
            };
            let file = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join(format!(
                "migrations/{dir}/20261201000004_migration_dedupe_backfill.sql"
            ));
            let sql = std::fs::read_to_string(file).unwrap();
            for statement in sql.split(";\n").filter(|s| {
                s.lines()
                    .any(|l| !l.trim().is_empty() && !l.starts_with("--"))
            }) {
                crate::db::query(statement).execute(&db.pool).await.unwrap();
            }
            let key = |id: &'static str| {
                let sql = crate::db::adapt_sql(
                    "SELECT dedupe_key FROM happyview_jobs WHERE id = ?",
                    db.backend,
                );
                let pool = db.pool.clone();
                async move {
                    let (k,): (Option<String>,) = crate::db::query_as(&sql)
                        .bind(id)
                        .fetch_one(&pool)
                        .await
                        .unwrap();
                    k
                }
            };
            let want = Some(dedupe_key("sp", USER));
            assert_eq!(key("done").await, want, "{:?}", db.backend);
            assert_eq!(key("older").await, want, "{:?}", db.backend);
            assert_eq!(key("newer").await, None, "{:?}", db.backend);
            // A new enqueue finds the keyed active job.
            assert!(matches!(
                enqueue_space_migration(&state, "sp", USER, MigrationVia::OAuthSession)
                    .await
                    .unwrap(),
                Enqueued::AlreadyPending(id) if id == "older"
            ));
            db.finish().await;
        }
    }

    /// Keys join their parts with the unit separator.
    #[test]
    fn a_dedupe_key_is_unambiguous() {
        assert_eq!(dedupe_key("a b", "c"), "a b\u{1f}c");
        assert_ne!(dedupe_key("a b", "c"), dedupe_key("a", "b c"));
    }

    fn api_client(client: &str, key: &str) -> MigrationVia {
        MigrationVia::ApiClient {
            api_client_id: client.into(),
            dpop_key_id: key.into(),
        }
    }

    /// One active migration per repo: a second enqueue answers the first
    /// job, whichever state short of finished it is in.
    #[tokio::test]
    async fn a_repo_has_at_most_one_active_migration() {
        for (state, space) in enqueue_states().await {
            let backend = state.db_backend;
            let Enqueued::New(first) =
                enqueue_space_migration(&state, &space, USER, MigrationVia::OAuthSession)
                    .await
                    .unwrap()
            else {
                panic!("{backend:?}: the first enqueue creates a job");
            };
            for status in ["pending", "running", "pausing", "paused", "cancelling"] {
                set_job_status(&state, &first, status).await;
                let again = enqueue_space_migration(&state, &space, USER, api_client("c", "k"))
                    .await
                    .unwrap();
                assert_eq!(
                    again,
                    Enqueued::AlreadyPending(first.clone()),
                    "{backend:?} {status}"
                );
            }

            // Another repo, by space or by author, is not a duplicate.
            let other_space = format!("{space}-2");
            assert!(matches!(
                enqueue_space_migration(&state, &other_space, USER, MigrationVia::OAuthSession)
                    .await
                    .unwrap(),
                Enqueued::New(_)
            ));
            assert!(matches!(
                enqueue_space_migration(
                    &state,
                    &space,
                    "did:plc:bbbbbbbbbbbbbbbbbbbbbbbb",
                    MigrationVia::OAuthSession
                )
                .await
                .unwrap(),
                Enqueued::New(_)
            ));
        }
    }

    /// Once the active job finishes, however it finishes, a new one can be
    /// enqueued, and it carries the session it was enqueued with.
    #[tokio::test]
    async fn a_finished_migration_does_not_block_the_next() {
        for (state, space) in enqueue_states().await {
            let backend = state.db_backend;
            for status in ["completed", "failed", "cancelled"] {
                let Enqueued::New(id) =
                    enqueue_space_migration(&state, &space, USER, MigrationVia::OAuthSession)
                        .await
                        .unwrap()
                else {
                    panic!("{backend:?} {status}: no active job, so a new one");
                };
                set_job_status(&state, &id, status).await;
            }
            let Enqueued::New(id) =
                enqueue_space_migration(&state, &space, USER, api_client("client", "key"))
                    .await
                    .unwrap()
            else {
                panic!("{backend:?}: no active job, so a new one");
            };
            let job = jobs_db::get_job(&state, &id).await.unwrap().unwrap();
            assert_eq!(job.status, "pending");
            assert_eq!(job.created_by, USER);
            assert!(!job.inherit_auth);
            assert_eq!(job.api_client_id.as_deref(), Some("client"));
            assert_eq!(job.dpop_key_id.as_deref(), Some("key"));
            assert_eq!(job.input["space_id"], space.as_str());
            assert_eq!(job.input["author_did"], USER);
        }
    }

    /// Enqueues racing on one repo create one job between them.
    #[tokio::test]
    async fn concurrent_enqueues_create_one_job() {
        for (state, space) in enqueue_states().await {
            let results = futures::future::join_all((0..8).map(|_| {
                enqueue_space_migration(&state, &space, USER, MigrationVia::OAuthSession)
            }))
            .await;
            let new = results
                .iter()
                .filter(|r| matches!(r, Ok(Enqueued::New(_))))
                .count();
            assert_eq!(new, 1, "{:?} {results:?}", state.db_backend);
            assert!(results.iter().all(Result::is_ok), "{results:?}");
        }
    }

    /// A pause or cancel asked mid-replay sends no batch after it.
    #[tokio::test]
    async fn a_replay_asked_to_stop_sends_no_more_batches() {
        for asked in ["cancelling", "pausing"] {
            let (state, job, _) = migrating().await;
            let sent = std::cell::Cell::new(0);
            let batches = (0..4).map(|i| (serde_json::json!({ "batch": i }), 50));
            let replayed = replay(&state, &job, batches, 200, |_| {
                sent.set(sent.get() + 1);
                let now = sent.get();
                let (state, job) = (&state, &job);
                async move {
                    if now == 2 {
                        ask(state, job, asked).await;
                    }
                    Ok(())
                }
            })
            .await
            .unwrap();

            assert_eq!(sent.get(), 2, "{asked}");
            assert_eq!(
                replayed,
                Replayed::Stopped {
                    reason: asked,
                    written: 100,
                }
            );
        }
    }

    /// A run asked to stop after the handoff was checked neither records a
    /// cursor nor makes the PDS the source of truth.
    #[tokio::test]
    async fn a_handoff_asked_to_stop_does_not_flip_the_repo() {
        let (state, job, input) = migrating().await;
        ask(&state, &job, "cancelling").await;

        let stopped_for = hand_off(&state, &job, &input, &[], "rev1", false)
            .await
            .unwrap();

        assert!(matches!(stopped_for, HandOff::Stopped("cancelling")));
        let repo = repo(&state, &input).await;
        assert_eq!(repo.host_mode, HostMode::Migrating);
        assert_eq!(repo.sync_cursor, None);
    }

    #[tokio::test]
    async fn a_handoff_not_asked_to_stop_flips_the_repo() {
        let (state, job, input) = migrating().await;

        assert!(matches!(
            hand_off(&state, &job, &input, &[], "rev1", false)
                .await
                .unwrap(),
            HandOff::Done
        ));
        let repo = repo(&state, &input).await;
        assert_eq!(repo.host_mode, HostMode::Native);
        assert_eq!(repo.sync_cursor.as_deref(), Some("rev1"));
    }

    fn record(collection: &str, rkey: &str, cid: &str) -> SpaceRecord {
        SpaceRecord {
            uri: format!("at://{USER}/space/com.example.forum/main/{USER}/{collection}/{rkey}"),
            space_id: "sp1".into(),
            author_did: USER.into(),
            collection: collection.into(),
            rkey: rkey.into(),
            record: serde_json::json!({ "$type": collection, "v": cid }),
            cid: cid.into(),
            indexed_at: String::new(),
        }
    }

    /// The catch-up sends a create for a new record, an update for a changed
    /// one and a delete for a removed one, and nothing for the rest.
    #[test]
    fn the_delta_carries_creates_updates_and_deletes() {
        let before = vec![
            record("a.b", "1", "c1"),
            record("a.b", "2", "c2"),
            record("a.b", "3", "c3"),
        ];
        let after = vec![
            record("a.b", "1", "c1"),
            record("a.b", "2", "c2x"),
            record("a.c", "9", "c9"),
        ];
        let writes = delta_writes(&before, &after);
        let summary: Vec<(String, String)> = writes
            .iter()
            .map(|(w, _)| {
                (
                    w["$type"]
                        .as_str()
                        .unwrap()
                        .rsplit('#')
                        .next()
                        .unwrap()
                        .to_string(),
                    format!(
                        "{}/{}",
                        w["collection"].as_str().unwrap(),
                        w["rkey"].as_str().unwrap()
                    ),
                )
            })
            .collect();
        assert_eq!(
            summary,
            vec![
                ("update".to_string(), "a.b/2".to_string()),
                ("delete".to_string(), "a.b/3".to_string()),
                ("create".to_string(), "a.c/9".to_string()),
            ]
        );
        assert!(writes[1].1.is_none());
        assert_eq!(writes[2].0["value"], after[2].record);
        assert!(delta_writes(&after, &after).is_empty());

        let batches = delta_batches("at://s", USER, &writes);
        assert_eq!(batches.len(), 1);
        assert_eq!(batches[0].1, 3);
        assert_eq!(batches[0].0["repo"], USER);
    }

    /// A write that landed after the replay's snapshot stops the hand-off:
    /// the repo stays `migrating` without a cursor, and the run is handed
    /// the records as they are now, to send.
    #[tokio::test]
    async fn a_handoff_of_a_repo_that_changed_does_not_flip_it() {
        let (state, job, input) = migrating().await;
        let mut conn = state.db.acquire().await.unwrap();
        db::insert_space_record(
            &mut conn,
            state.db_backend,
            &record("com.example.note", "late", "c1"),
        )
        .await
        .unwrap();
        drop(conn);

        let HandOff::Changed(now) = hand_off(&state, &job, &input, &[], "rev1", false)
            .await
            .unwrap()
        else {
            panic!("the repo changed, so no hand-off");
        };
        assert_eq!(now.len(), 1);
        assert_eq!(now[0].rkey, "late");
        let repo = repo(&state, &input).await;
        assert_eq!(repo.host_mode, HostMode::Migrating);
        assert_eq!(repo.sync_cursor, None);

        // Sent, the same set hands off.
        assert!(matches!(
            hand_off(&state, &job, &input, &now, "rev2", false)
                .await
                .unwrap(),
            HandOff::Done
        ));
        assert_eq!(repo_mode(&state, &input).await, HostMode::Native);
    }

    async fn holds(state: &AppState) -> i64 {
        let (n,): (i64,) = crate::db::query_as("SELECT COUNT(*) FROM happyview_space_write_holds")
            .fetch_one(&state.db)
            .await
            .unwrap();
        n
    }

    async fn write_check(state: &AppState) -> Result<(), AppError> {
        let mut tx = crate::spaces::service::begin_space_write(state, "sp1")
            .await
            .unwrap();
        crate::spaces::service::ensure_still_hosted_here(&mut tx, state.db_backend, "sp1", USER)
            .await
    }

    /// From the second catch-up, a repo that changed has its writes held:
    /// they answer 503 with Retry-After until the hand-off, which releases
    /// the hold as it flips the repo.
    #[tokio::test]
    async fn a_held_catch_up_refuses_writes_until_the_handoff() {
        let (state, job, input) = migrating().await;
        let mut conn = state.db.acquire().await.unwrap();
        db::insert_space_record(
            &mut conn,
            state.db_backend,
            &record("com.example.note", "late", "c1"),
        )
        .await
        .unwrap();
        drop(conn);

        let HandOff::Changed(now) = hand_off(&state, &job, &input, &[], "rev1", true)
            .await
            .unwrap()
        else {
            panic!("the repo changed");
        };
        let refused = write_check(&state).await.unwrap_err();
        assert!(
            matches!(refused, AppError::Unavailable { retry_after, .. } if retry_after > 0),
            "{refused:?}"
        );
        let response = axum::response::IntoResponse::into_response(refused);
        assert_eq!(
            response.status(),
            axum::http::StatusCode::SERVICE_UNAVAILABLE
        );
        assert!(response.headers().contains_key("Retry-After"));

        assert!(matches!(
            hand_off(&state, &job, &input, &now, "rev2", true)
                .await
                .unwrap(),
            HandOff::Done
        ));
        assert_eq!(holds(&state).await, 0);
    }

    /// A run that fails or stops while holding writes releases them.
    #[tokio::test]
    async fn a_run_that_does_not_hand_off_releases_held_writes() {
        for outcome in ["failed", "stopped"] {
            let (state, job, input) = migrating().await;
            let mut conn = state.db.acquire().await.unwrap();
            let until = chrono::Utc::now().timestamp_millis() + 60_000;
            crate::spaces::service::hold_writes(&mut conn, state.db_backend, "sp1", USER, until)
                .await
                .unwrap();
            drop(conn);
            assert!(write_check(&state).await.is_err(), "{outcome}");

            if outcome == "failed" {
                failed(&state, &job, &input, AppError::Internal("boom".into())).await;
            } else {
                stopped(&state, &input, "cancelling", 0, 0).await;
            }
            assert_eq!(holds(&state).await, 0, "{outcome}");
            assert!(write_check(&state).await.is_ok(), "{outcome}");
        }
    }

    /// A hold whose run died runs out on its own.
    #[tokio::test]
    async fn an_expired_hold_lets_writes_through() {
        let (state, _, _) = migrating().await;
        let mut conn = state.db.acquire().await.unwrap();
        let past = chrono::Utc::now().timestamp_millis() - 1;
        crate::spaces::service::hold_writes(&mut conn, state.db_backend, "sp1", USER, past)
            .await
            .unwrap();
        drop(conn);
        assert!(write_check(&state).await.is_ok());
    }

    async fn repo_mode(state: &AppState, input: &Input) -> HostMode {
        repo(state, input).await.host_mode
    }

    async fn force_mode(state: &AppState, input: &Input, mode: HostMode) {
        let mut conn = state.db.acquire().await.unwrap();
        let mut st = db::get_or_create_repo_state(
            &mut conn,
            state.db_backend,
            &input.space_id,
            &input.author_did,
        )
        .await
        .unwrap();
        st.host_mode = mode;
        db::update_repo_state(&mut *conn, state.db_backend, &st)
            .await
            .unwrap();
    }

    /// A run that failed or stopped late returns only a migrating repo: one
    /// that another run already moved stays native.
    #[tokio::test]
    async fn returning_a_repo_never_undoes_a_finished_move() {
        for (from, to) in [
            (HostMode::Migrating, HostMode::Polyfill),
            (HostMode::Polyfill, HostMode::Polyfill),
            (HostMode::Native, HostMode::Native),
        ] {
            let (state, _, input) = migrating().await;
            force_mode(&state, &input, from).await;
            revert(&state, &input).await.unwrap();
            assert_eq!(repo_mode(&state, &input).await, to, "{from}");
        }
    }

    /// A hand-off that finds the repo already native, moved by the run that
    /// took its job over, writes nothing and says so.
    #[tokio::test]
    async fn a_handoff_of_a_repo_already_native_changes_nothing() {
        let (state, job, input) = migrating().await;
        force_mode(&state, &input, HostMode::Native).await;
        assert!(matches!(
            hand_off(&state, &job, &input, &[], "rev1", false)
                .await
                .unwrap(),
            HandOff::AlreadyNative
        ));
        let repo = repo(&state, &input).await;
        assert_eq!(repo.host_mode, HostMode::Native);
        assert_eq!(repo.sync_cursor, None);
    }

    /// The authority's own repo in a space never migrates.
    #[tokio::test]
    async fn an_authority_repo_is_skipped() {
        let (state, job, input) = migrating().await;
        // `a_space()`'s authority is USER, the job's author.
        let out = migrate(&state, &job, &input).await.unwrap();
        assert!(
            matches!(&out, NativeOutcome::Completed(v) if v["reason"] == "authority_repo"),
            "{:?}",
            match &out {
                NativeOutcome::Completed(v) => v.to_string(),
                NativeOutcome::Failed(e) => e.clone(),
            }
        );
        // `migrating()` left the repo migrating, as an interrupted run would.
        assert_eq!(repo_mode(&state, &input).await, HostMode::Polyfill);
        assert!(is_authority_repo(&a_space(), USER));
        assert!(!is_authority_repo(
            &a_space(),
            "did:plc:bbbbbbbbbbbbbbbbbbbbbbbb"
        ));
    }

    /// A write that read the repo as hosted here, and took the space's lock
    /// only after the hand-off, is refused rather than committed to a copy
    /// the PDS never sees.
    #[tokio::test]
    async fn a_write_that_takes_the_lock_after_the_handoff_is_refused() {
        for mode in [HostMode::Polyfill, HostMode::Migrating, HostMode::Native] {
            let (state, _, input) = migrating().await;
            if mode != HostMode::Migrating {
                let mut conn = state.db.acquire().await.unwrap();
                let mut st = db::get_or_create_repo_state(
                    &mut conn,
                    state.db_backend,
                    &input.space_id,
                    &input.author_did,
                )
                .await
                .unwrap();
                st.host_mode = mode;
                db::update_repo_state(&mut *conn, state.db_backend, &st)
                    .await
                    .unwrap();
            }
            let mut tx = crate::spaces::service::begin_space_write(&state, "sp1")
                .await
                .unwrap();
            let checked = crate::spaces::service::ensure_still_hosted_here(
                &mut tx,
                state.db_backend,
                "sp1",
                USER,
            )
            .await;
            assert_eq!(checked.is_ok(), mode != HostMode::Native, "{mode}");
        }
    }

    /// Paused or cancelled, the repo goes back to polyfill; a run whose job
    /// was taken over leaves it to the run that took it.
    #[tokio::test]
    async fn a_stopped_migration_returns_the_repo_unless_its_job_was_taken_over() {
        for (reason, mode) in [
            ("cancelling", HostMode::Polyfill),
            ("pausing", HostMode::Polyfill),
            ("lost", HostMode::Migrating),
        ] {
            let (state, _, input) = migrating().await;
            let out = stopped(&state, &input, reason, 50, 200).await;
            assert!(
                matches!(&out, NativeOutcome::Completed(v) if v["stopped"] == reason),
                "{reason}"
            );
            assert_eq!(repo(&state, &input).await.host_mode, mode, "{reason}");
        }
    }

    /// A failed run returns the repo to polyfill, unless its job was taken
    /// over: the run that took it may have finished the move, and a stale
    /// run failing late must not undo it.
    #[tokio::test]
    async fn a_failed_run_returns_the_repo_unless_its_job_was_taken_over() {
        use super::super::super::held::{Held, Lease, run_under};

        for (case, taken_over, mode) in [
            ("its own", false, HostMode::Polyfill),
            ("taken over", true, HostMode::Native),
        ] {
            let (state, job, input) = migrating().await;
            let claimed = jobs_db::hold_job(&state, &job.id, "here")
                .await
                .unwrap()
                .unwrap();
            // The repo as the run that took the job over left it.
            if taken_over {
                set_mode(&state, &input, HostMode::Native).await.unwrap();
            }
            let attempt = claimed.attempt + i64::from(taken_over);
            let run = Held::new(
                &job.id,
                Lease {
                    owner: "here".into(),
                    attempt,
                },
            );
            let out = run_under(
                run,
                failed(
                    &state,
                    &job,
                    &input,
                    AppError::Internal("the PDS went away".into()),
                ),
            )
            .await;

            assert!(matches!(out, NativeOutcome::Failed(_)), "{case}");
            assert_eq!(repo(&state, &input).await.host_mode, mode, "{case}");
        }
    }
}
