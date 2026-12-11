//! Replacing cached answers: the refresh job, and the refresh and invalidate
//! calls scripts and the admin API make.

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::AppState;
use crate::error::AppError;
use crate::event_log::{EventLog, Severity, log_event};
use crate::jobs::Job;
use crate::jobs::db::{CreatedOnce, JobOptions, create_job_once_with};
use crate::jobs::native::NativeOutcome;
use crate::lexicon::ParsedLexicon;

use super::policy::Params;
use super::store::{CacheStore, SqlStore};
use super::{CacheKey, CacheParams, CachePolicy, Nsid, now_millis};

pub const JOB_TYPE: &str = "happyview.xrpc-cache-refresh";

/// Who refresh jobs are enqueued as.
const CREATOR: &str = "happyview";

/// How many times one refresh reruns for requests made while it ran.
const MAX_RERUNS: usize = 3;

const MAX_ERROR_BYTES: usize = 1024;

/// Why a refresh runs, which decides whether it needs an entry's lease.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Reason {
    /// A stale answer was served, and the lease was taken when it was.
    Stale,
    /// A warm cache's schedule. Entries whose lease is held are skipped.
    Warm,
    /// A script or the admin API asked for it.
    Requested,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RefreshInput {
    pub nsid: Nsid,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub params: Option<Value>,
    pub reason: Reason,
}

impl RefreshInput {
    pub fn warm(nsid: &Nsid) -> Self {
        Self {
            nsid: nsid.clone(),
            params: None,
            reason: Reason::Warm,
        }
    }
}

fn dedupe_key(nsid: &Nsid, key: Option<&CacheKey>) -> String {
    match key {
        Some(key) => format!("{nsid}:{}", key.as_str()),
        None => nsid.to_string(),
    }
}

async fn enqueue(
    state: &AppState,
    nsid: &Nsid,
    params: Option<&CacheParams>,
    reason: Reason,
) -> Result<String, AppError> {
    let input = RefreshInput {
        nsid: nsid.clone(),
        params: params.map(CacheParams::to_value),
        reason,
    };
    let input = serde_json::to_value(&input)
        .map_err(|e| AppError::Internal(format!("failed to serialize refresh input: {e}")))?;
    let created = create_job_once_with(
        state,
        JOB_TYPE,
        &dedupe_key(nsid, params.map(CacheParams::key).as_ref()),
        &input,
        CREATOR,
        JobOptions::default(),
    )
    .await?;
    Ok(match created {
        CreatedOnce::Created(id) | CreatedOnce::AlreadyActive(id) => id,
    })
}

/// Start one refresh of a stale answer, unless one started within the
/// policy's ttl on any instance. Failures are logged: the stale answer is
/// served either way.
pub(super) async fn refresh_stale(
    state: &AppState,
    policy: &CachePolicy,
    params: &CacheParams,
    now: i64,
) {
    let store = SqlStore::new(&state.db, state.db_backend);
    let leased = store
        .take_lease(
            &policy.nsid,
            &params.key(),
            now,
            now + policy.settings.ttl_ms(),
        )
        .await;
    let result = match leased {
        Ok(true) => enqueue(state, &policy.nsid, Some(params), Reason::Stale)
            .await
            .map(drop),
        Ok(false) => Ok(()),
        Err(e) => Err(e),
    };
    if let Err(e) = result {
        tracing::warn!(nsid = %policy.nsid, error = %e, "XRPC cache: failed to start a refresh");
    }
}

async fn cached(state: &AppState, nsid: &Nsid) -> Result<CachePolicy, AppError> {
    super::policy::get(&state.db, state.db_backend, nsid)
        .await?
        .ok_or_else(|| AppError::NotFound(format!("cache '{nsid}' is not configured")))
}

async fn lexicon_of(state: &AppState, nsid: &Nsid) -> Result<ParsedLexicon, AppError> {
    state
        .lexicons
        .get(nsid.as_str())
        .await
        .ok_or_else(|| AppError::NotFound(format!("no lexicon for {nsid}")))
}

/// Refresh the answer for `params`, or every answer `nsid` holds. Deduped:
/// while a refresh of the same answers is queued or running, no second one
/// is queued, and a running one runs again when it finishes. Returns the
/// refresh job's id.
pub async fn request(state: &AppState, nsid: &Nsid, params: &Value) -> Result<String, AppError> {
    cached(state, nsid).await?;
    let params = match params {
        Value::Null => None,
        params => Some(CacheParams::validated(
            &lexicon_of(state, nsid).await?,
            params,
        )?),
    };
    let key = params.as_ref().map(CacheParams::key);
    SqlStore::new(&state.db, state.db_backend)
        .request_refresh(nsid, key.as_ref(), now_millis())
        .await?;
    enqueue(state, nsid, params.as_ref(), Reason::Requested).await
}

/// Drop the answer for `params`, or every answer `nsid` holds, so the next
/// request runs the query. Returns how many were dropped.
pub async fn invalidate(state: &AppState, nsid: &Nsid, params: &Value) -> Result<u64, AppError> {
    cached(state, nsid).await?;
    let key = match params {
        Value::Null => None,
        params => Some(CacheParams::validated(&lexicon_of(state, nsid).await?, params)?.key()),
    };
    let removed = SqlStore::new(&state.db, state.db_backend)
        .remove(nsid, key.as_ref())
        .await?;
    state.xrpc_caches.forget_entries(nsid, key.as_ref());
    Ok(removed)
}

/// The refresh job.
pub async fn run(state: &AppState, job: &Job) -> NativeOutcome {
    match refresh(state, job).await {
        Ok(outcome) => outcome,
        Err(e) => NativeOutcome::Failed(e.to_string()),
    }
}

async fn refresh(state: &AppState, job: &Job) -> Result<NativeOutcome, AppError> {
    let input: RefreshInput = serde_json::from_value(job.input.clone())
        .map_err(|e| AppError::BadRequest(format!("bad refresh input: {e}")))?;
    let Some(policy) = super::policy::get(&state.db, state.db_backend, &input.nsid).await? else {
        return Ok(NativeOutcome::Completed(
            json!({ "skipped": format!("{} is no longer cached", input.nsid) }),
        ));
    };
    let lexicon = lexicon_of(state, &input.nsid).await?;
    let store = SqlStore::new(&state.db, state.db_backend);
    let evicted = if input.reason == Reason::Warm {
        let evicted = store
            .remove_idle(&policy.nsid, now_millis() - policy.settings.idle_ms())
            .await?;
        if evicted > 0 {
            state.xrpc_caches.forget_entries(&policy.nsid, None);
        }
        evicted
    } else {
        0
    };
    let targets = match &input.params {
        Some(params) => vec![CacheParams::validated(&lexicon, params)?],
        None => {
            let held = store.params(&policy.nsid).await?;
            if held.is_empty() && Params::of(&lexicon) != Params::Required {
                vec![CacheParams::validated(&lexicon, &Value::Null)?]
            } else {
                held
            }
        }
    };

    let mut refreshed = 0;
    let mut skipped = 0;
    let mut errors = Vec::new();
    for params in targets {
        let now = now_millis();
        if input.reason == Reason::Warm
            && store.get(&policy.nsid, &params.key()).await?.is_some()
            && !store
                .take_lease(
                    &policy.nsid,
                    &params.key(),
                    now,
                    now + policy.settings.ttl_ms(),
                )
                .await?
        {
            skipped += 1;
            continue;
        }
        match refresh_one(state, &policy, &lexicon, &params).await {
            Ok(()) => refreshed += 1,
            Err(e) => errors.push(e),
        }
    }
    Ok(NativeOutcome::Completed(json!({
        "ok": errors.is_empty(),
        "refreshed": refreshed,
        "skipped": skipped,
        "evicted": evicted,
        "failed": errors.len(),
    })))
}

/// Run the query for one answer and store it, again while refreshes were
/// requested during the run. A failure keeps the stored answer.
async fn refresh_one(
    state: &AppState,
    policy: &CachePolicy,
    lexicon: &ParsedLexicon,
    params: &CacheParams,
) -> Result<(), String> {
    let store = SqlStore::new(&state.db, state.db_backend);
    let key = params.key();
    for _ in 0..=MAX_RERUNS {
        let started = now_millis();
        let ran = super::serve::run(state, lexicon, params).await;
        let stored = match ran {
            Ok((status, headers, body)) if status.is_success() => match super::serve::store_answer(
                state, policy, lexicon, params, status, &headers, &body,
            )
            .await
            {
                Ok(Ok(_)) => Ok(()),
                Ok(Err(not_kept)) => Err(not_kept.to_string()),
                Err(e) => Err(e.to_string()),
            },
            Ok((status, _, body)) => Err(format!(
                "the query answered {status}: {}",
                String::from_utf8_lossy(&body)
            )),
            Err(e) => Err(e.to_string()),
        };
        if let Err(error) = stored {
            let error = truncated(error);
            failed(state, policy, params, &error).await;
            return Err(error);
        }
        let again = store
            .get(&policy.nsid, &key)
            .await
            .map_err(|e| e.to_string())?
            .and_then(|entry| entry.refresh_requested_at)
            .is_some_and(|requested| requested >= started);
        if !again {
            break;
        }
    }
    Ok(())
}

/// An error as kept on an entry: at most `MAX_ERROR_BYTES`.
fn truncated(mut error: String) -> String {
    if error.len() > MAX_ERROR_BYTES {
        let mut end = MAX_ERROR_BYTES;
        while !error.is_char_boundary(end) {
            end -= 1;
        }
        error.truncate(end);
    }
    error
}

async fn failed(state: &AppState, policy: &CachePolicy, params: &CacheParams, error: &str) {
    let store = SqlStore::new(&state.db, state.db_backend);
    if let Err(e) = store
        .fail(&policy.nsid, &params.key(), error, now_millis())
        .await
    {
        tracing::warn!(nsid = %policy.nsid, error = %e, "XRPC cache: failed to record a refresh failure");
    }
    tracing::warn!(nsid = %policy.nsid, %error, "XRPC cache: refresh failed; keeping the last answer");
    log_event(
        &state.db,
        EventLog {
            event_type: "xrpc_cache.refresh_failed".to_string(),
            severity: Severity::Warn,
            actor_did: None,
            subject: Some(policy.nsid.to_string()),
            detail: json!({
                "nsid": policy.nsid,
                "params": params.to_value(),
                "error": error,
            }),
        },
        state.db_backend,
    )
    .await;
}
