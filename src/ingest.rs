//! The one ingest pipeline. Every record source (live Jetstream, the crawl,
//! archive replay, a dead-letter retry) hands its events here: the
//! tracked-collection check, the CID check, the record hook, the write, label
//! fetches, `com.atproto.lexicon.schema` handling, deletes, and account and
//! sync purges with their tombstones.
//!
//! Ingest counters (`IngestCounters`) are not touched here: a source counts
//! what it received, matched and skipped itself (ruling F1).

use std::collections::{HashMap, HashSet};
use std::sync::atomic::Ordering;
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

use futures_util::StreamExt;
use serde_json::Value;

pub use happyview_provider::{
    Action, BatchOutcome, IngestOutcome, Origin, RecordEvent, RecordKey, SourceEvent,
};
use happyview_provider::{Delta, RecordStorage};

use crate::AppState;
use crate::db::now_rfc3339;
use crate::event_log::{EventLog, Severity, log_event};
use crate::lexicon::LexiconType;
use crate::lua::{RecordEventPayload, RecordHookOutcome, ResolvedScript};
use crate::metrics::ingest::{RecordDecision, RecordTimer};
use crate::metrics::stages;
use crate::record_handler::LEXICON_SCHEMA_COLLECTION;
use crate::record_store::PreparedRecord;

/// How long asking an account's PDS for its status may take before a purge
/// goes ahead on the relay's word.
const ACCOUNT_STATUS_TIMEOUT: Duration = Duration::from_secs(5);
/// The largest `getRepoStatus` answer read; a real one is under 200 bytes.
pub(crate) const REPO_STATUS_MAX_BYTES: usize = 64 << 10;

/// What the record hook decided to store for one create or update.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum HookedBody {
    Store(Value),
    /// The hook returned nothing; logged (when verbose) as `record.skipped`.
    Skip,
    /// The body does not hash to its claimed CID; logged as
    /// `record.cid_mismatch`.
    CidMismatch,
}

/// An outcome, plus the database error behind a failed account or sync event
/// or a failed batch write, for a caller that reports it (the Jetstream
/// worker, the crawl, the replay fold).
pub(crate) struct Applied {
    pub outcome: IngestOutcome,
    pub error: Option<String>,
    /// Whether the event changed what is stored, where it can say: a claimed
    /// collection's create or update whose delta applied.
    pub changed: bool,
}

impl Applied {
    fn ok(outcome: IngestOutcome) -> Self {
        Self {
            outcome,
            error: None,
            changed: false,
        }
    }

    /// `Unavailable` when `e` means the database could not be reached,
    /// otherwise `Errored`.
    fn failed(e: &sqlx::Error) -> Self {
        Self {
            outcome: if crate::db::is_unavailable(e) {
                IngestOutcome::Unavailable
            } else {
                IngestOutcome::Errored
            },
            error: Some(e.to_string()),
            changed: false,
        }
    }
}

/// What the record hook decided for one create or update, before it
/// becomes a body to store (local) or a delta (claimed collection).
enum Decision {
    Proceed,
    Replace(Value),
    Skip,
    CidMismatch,
}

/// Where a record's hook outcome comes from.
enum Hook {
    /// Run the record hook (fail-open, dead-lettered on failure).
    Run,
    /// Already run once by a dead-letter retry.
    Given(RecordHookOutcome),
}

/// Apply one event.
pub async fn apply(state: &AppState, event: SourceEvent) -> IngestOutcome {
    apply_in(state, event).await.outcome
}

/// Apply events in order. Runs of consecutive creates and updates of one
/// origin are hooked one by one and written in one transaction; any other
/// event, or a change of origin, ends the run (another event goes through
/// [`apply`]). One outcome per event, in order.
pub async fn apply_batch(state: &AppState, events: Vec<SourceEvent>) -> BatchOutcome {
    apply_batch_in(state, events).await.0
}

/// [`apply`], with the error text behind a failed account or sync event.
pub(crate) async fn apply_in(state: &AppState, event: SourceEvent) -> Applied {
    match event {
        SourceEvent::Record(ev) => {
            let (outcome, changed) = apply_record_changed(state, &ev, Hook::Run).await;
            Applied {
                changed,
                ..Applied::ok(outcome)
            }
        }
        SourceEvent::Account {
            did,
            active,
            status,
            as_of_us,
            seq,
            time_us,
            collections,
        } => {
            // Boxed: an account event's purge and scripts make a large
            // future, and `apply_in` runs on every event.
            Box::pin(account_event(
                state,
                &did,
                active,
                status.as_deref(),
                as_of_us,
                seq,
                time_us,
                collections.as_deref(),
            ))
            .await
        }
        SourceEvent::Sync {
            did,
            rev,
            as_of_us,
            seq,
            time_us,
            collections,
        } => {
            let tracked = match collections {
                Some(collections) => collections,
                None => state.collections_tx.borrow().clone(),
            };
            // A replayed sync acts as of its own rev, or its own time when
            // it carries none (P2).
            let before = as_of_us.map(|t| rev.clone().unwrap_or_else(|| tid(t)));
            // Whether a `repo:sync` script runs is decided before the purge
            // removes the records that make the account count as indexed.
            let scripts = Box::pin(crate::repo_events::sync_triggers(state, &did, as_of_us)).await;
            let applied = Box::pin(crate::db::with_change_reason(
                Some("purge:sync".to_string()),
                repo_resynced(state, &did, rev.as_deref(), &tracked, before.as_deref()),
            ))
            .await;
            // After the resync purge, so a `repo:sync` script sees the repo
            // as HappyView now holds it; not when the purge failed, since
            // the event is applied again.
            state.repo_event_held.forget(&did);
            if applied.error.is_none() {
                Box::pin(crate::repo_events::sync(
                    state,
                    &scripts,
                    &did,
                    rev.as_deref(),
                    seq,
                    time_us,
                ))
                .await;
            }
            applied
        }
        SourceEvent::Identity {
            did,
            handle,
            as_of_us,
            seq,
            time_us,
        } => {
            // HappyView caches no DID documents or handles, so there is
            // nothing to refresh; an `identity:update` script hears of it.
            tracing::debug!(did, ?handle, "jetstream identity event");
            // Boxed, here and below, so the scripts' futures don't grow
            // ingest's own, which the stack holds.
            Box::pin(crate::repo_events::identity(
                state,
                &did,
                handle.as_deref(),
                as_of_us,
                seq,
                time_us,
            ))
            .await;
            Applied::ok(IngestOutcome::Skipped)
        }
    }
}

/// [`apply_batch`], with the error text of a failed write. A failed write
/// stops the batch: that event's run and every event after it take the
/// failure's outcome, so nothing after a failure applies out of order.
pub(crate) async fn apply_batch_in(
    state: &AppState,
    events: Vec<SourceEvent>,
) -> (BatchOutcome, Option<String>) {
    crate::catalog::ScriptCatalog::for_one_batch(apply_events(state, events)).await
}

/// Hooks of one backfill batch run at once unless `BACKFILL_HOOK_CONCURRENCY`
/// says otherwise.
const DEFAULT_BACKFILL_HOOK_CONCURRENCY: usize = 4;
/// The most `BACKFILL_HOOK_CONCURRENCY` may ask for.
const MAX_BACKFILL_HOOK_CONCURRENCY: usize = 32;

/// How many of a backfill batch's records are hooked at once, as configured.
fn backfill_hook_concurrency() -> usize {
    static CONFIGURED: OnceLock<usize> = OnceLock::new();
    *CONFIGURED.get_or_init(|| {
        parse_hook_concurrency(crate::config::vars::var("BACKFILL_HOOK_CONCURRENCY").as_deref())
    })
}

fn parse_hook_concurrency(value: Option<&str>) -> usize {
    let Some(value) = value.map(str::trim).filter(|v| !v.is_empty()) else {
        return DEFAULT_BACKFILL_HOOK_CONCURRENCY;
    };
    match value.parse::<usize>() {
        Ok(n) if (1..=MAX_BACKFILL_HOOK_CONCURRENCY).contains(&n) => n,
        Ok(n) => {
            let clamped = n.clamp(1, MAX_BACKFILL_HOOK_CONCURRENCY);
            tracing::warn!(
                value = n,
                used = clamped,
                "BACKFILL_HOOK_CONCURRENCY is outside 1 to {MAX_BACKFILL_HOOK_CONCURRENCY}"
            );
            clamped
        }
        Err(_) => {
            tracing::warn!(
                value,
                used = DEFAULT_BACKFILL_HOOK_CONCURRENCY,
                "BACKFILL_HOOK_CONCURRENCY is not a number"
            );
            DEFAULT_BACKFILL_HOOK_CONCURRENCY
        }
    }
}

/// How many of `events`' hooks may run at once. More than one only for a
/// batch of backfill records with no key twice: their hooks are independent,
/// while a live batch can carry several versions of one key, whose order
/// matters. A storage that claims one of the collections can lower it to
/// what it can apply at once.
fn batch_concurrency(state: &AppState, events: &[SourceEvent]) -> usize {
    let configured = backfill_hook_concurrency();
    if configured == 1 {
        return 1;
    }
    let mut uris = HashSet::with_capacity(events.len());
    let mut limit = configured;
    for event in events {
        let SourceEvent::Record(ev) = event else {
            return 1;
        };
        if !matches!(ev.origin, Origin::Backfill { .. }) || !uris.insert(ev.key.uri()) {
            return 1;
        }
        if let Some(max) = state
            .records
            .external_route(&ev.key.collection)
            .and_then(|ext| ext.max_concurrent_deltas())
            && max < limit
        {
            limit = max.max(1);
        }
    }
    if limit < configured {
        static NOTED: std::sync::Once = std::sync::Once::new();
        NOTED.call_once(|| {
            tracing::warn!(
                configured,
                used = limit,
                "BACKFILL_HOOK_CONCURRENCY is more than the record storage can apply at once; \
                 raise its connection limit to use it"
            );
        });
    }
    limit
}

/// [`apply_batch_in`], within its batch's lookups.
async fn apply_events(
    state: &AppState,
    events: Vec<SourceEvent>,
) -> (BatchOutcome, Option<String>) {
    let total = events.len();
    let mut out = BatchOutcome {
        outcomes: Vec::with_capacity(total),
        changed: Vec::with_capacity(total),
    };
    let concurrency = batch_concurrency(state, &events);
    // A batch a storage claims whole is applied a record at a time, so it
    // runs as many records at once as it may. Each has its own key, and the
    // outcomes keep the batch's order.
    if concurrency > 1
        && events.iter().all(|event| match event {
            SourceEvent::Record(ev) => state.records.external_route(&ev.key.collection).is_some(),
            _ => false,
        })
    {
        let applied: Vec<Applied> = futures_util::stream::iter(events)
            .map(|event| apply_in(state, event))
            .buffered(concurrency)
            .collect()
            .await;
        for applied in applied {
            out.outcomes.push(applied.outcome);
            out.changed.push(applied.changed);
        }
        return (out, None);
    }
    let mut run: Vec<RunEntry> = Vec::new();
    let mut tracked: HashMap<String, bool> = HashMap::new();
    let mut hooked_ahead = hook_ahead(state, &events, concurrency, &mut tracked).await;

    for (index, event) in events.into_iter().enumerate() {
        // A claimed collection's events are written as deltas, one by one,
        // through `apply_in`.
        if let SourceEvent::Record(ev) = &event
            && matches!(ev.action, Action::Create | Action::Update)
            && ev.key.collection != LEXICON_SCHEMA_COLLECTION
            && state.records.external_route(&ev.key.collection).is_none()
            && let Some(body) = &ev.body
        {
            let is_tracked = match tracked.get(&ev.key.collection) {
                Some(known) => *known,
                None => {
                    let known = is_tracked(state, &ev.key.collection).await;
                    tracked.insert(ev.key.collection.clone(), known);
                    known
                }
            };
            if is_tracked {
                let (hooked, timer) = match hooked_ahead.remove(&index) {
                    Some(hooked) => hooked,
                    None => hook_body(state, ev, body).await,
                };
                let SourceEvent::Record(ev) = event else {
                    unreachable!()
                };
                match hooked {
                    HookedBody::Store(body) => {
                        // A run is written under one origin's pool and
                        // change reason: a change of origin ends it.
                        if run
                            .last()
                            .is_some_and(|(_, last, _, _)| last.origin != ev.origin)
                            && let Err((outcome, error)) =
                                write_run(state, &mut run, &mut out).await
                        {
                            fill_failed(&mut out, total, outcome);
                            return (out, Some(error));
                        }
                        let prepared = prepare(&ev, &body);
                        run.push((out.outcomes.len(), ev, prepared, timer));
                        // `changed` is settled when the run is written.
                        out.outcomes.push(IngestOutcome::Matched);
                        out.changed.push(false);
                    }
                    HookedBody::Skip | HookedBody::CidMismatch => {
                        timer.finish(&state.metrics, None);
                        out.outcomes.push(IngestOutcome::Skipped);
                        out.changed.push(false);
                    }
                }
                continue;
            }
        }
        if let Err((outcome, error)) = write_run(state, &mut run, &mut out).await {
            fill_failed(&mut out, total, outcome);
            return (out, Some(error));
        }
        let applied = apply_in(state, event).await;
        out.outcomes.push(applied.outcome);
        out.changed.push(applied.changed);
    }
    if let Err((outcome, error)) = write_run(state, &mut run, &mut out).await {
        fill_failed(&mut out, total, outcome);
        return (out, Some(error));
    }
    (out, None)
}

/// Runs the hooks of `events` this instance stores itself, `concurrency` at
/// once, ahead of the batch's writes, which then go in order as before. Only
/// for more than one at once; keyed by the event's place in the batch.
async fn hook_ahead(
    state: &AppState,
    events: &[SourceEvent],
    concurrency: usize,
    tracked: &mut HashMap<String, bool>,
) -> HashMap<usize, (HookedBody, RecordTimer)> {
    if concurrency <= 1 {
        return HashMap::new();
    }
    let mut hookable = Vec::new();
    for (index, event) in events.iter().enumerate() {
        if let SourceEvent::Record(ev) = event
            && matches!(ev.action, Action::Create | Action::Update)
            && ev.key.collection != LEXICON_SCHEMA_COLLECTION
            && state.records.external_route(&ev.key.collection).is_none()
            && let Some(body) = &ev.body
        {
            let is_tracked = match tracked.get(&ev.key.collection) {
                Some(known) => *known,
                None => {
                    let known = is_tracked(state, &ev.key.collection).await;
                    tracked.insert(ev.key.collection.clone(), known);
                    known
                }
            };
            if is_tracked {
                hookable.push((index, ev, body));
            }
        }
    }
    let mut hooked = HashMap::with_capacity(hookable.len());
    let mut waiting = hookable.into_iter();
    let mut running = futures_util::stream::FuturesUnordered::new();
    for (index, ev, body) in waiting.by_ref().take(concurrency) {
        running.push(hook_one(state, index, ev, body));
    }
    while let Some((index, outcome)) = running.next().await {
        hooked.insert(index, outcome);
        if let Some((index, ev, body)) = waiting.next() {
            running.push(hook_one(state, index, ev, body));
        }
    }
    hooked
}

/// One record's hook, with its place in the batch.
async fn hook_one<'a>(
    state: &'a AppState,
    index: usize,
    ev: &'a RecordEvent,
    body: &'a Value,
) -> (usize, (HookedBody, RecordTimer)) {
    (index, hook_body(state, ev, body).await)
}

/// How many record hooks a test's task has running at once, and the most it
/// has had.
#[cfg(test)]
pub(crate) mod hooks_in_flight {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    #[derive(Default)]
    pub(crate) struct Count {
        now: AtomicUsize,
        pub(crate) most: AtomicUsize,
    }

    tokio::task_local! {
        pub(crate) static COUNT: Arc<Count>;
    }

    /// One hook running, counted until dropped.
    pub(crate) struct Running(Option<Arc<Count>>);

    impl Running {
        pub(crate) fn start() -> Self {
            let count = COUNT.try_with(Arc::clone).ok();
            if let Some(count) = &count {
                let now = count.now.fetch_add(1, Ordering::SeqCst) + 1;
                count.most.fetch_max(now, Ordering::SeqCst);
            }
            Self(count)
        }
    }

    impl Drop for Running {
        fn drop(&mut self) {
            if let Some(count) = &self.0 {
                count.now.fetch_sub(1, Ordering::SeqCst);
            }
        }
    }
}

/// Give the not-yet-applied tail of a batch the failure's outcome.
fn fill_failed(out: &mut BatchOutcome, total: usize, outcome: IngestOutcome) {
    out.outcomes.resize(total, outcome);
    out.changed.resize(total, false);
}

/// A hooked create or update waiting for its run's write: its slot in the
/// batch's outcomes, and its timer, which the write finishes.
type RunEntry = (usize, RecordEvent, PreparedRecord, RecordTimer);

/// Write a run of hooked creates and updates in one transaction, settling
/// their placeholder outcomes in `out` (each run entry carries its slot). On
/// failure `out` is cut back to the run's first slot and the failure's
/// outcome and error are returned for the caller to fill the tail with.
async fn write_run(
    state: &AppState,
    run: &mut Vec<RunEntry>,
    out: &mut BatchOutcome,
) -> Result<(), (IngestOutcome, String)> {
    if run.is_empty() {
        return Ok(());
    }
    let mut run = std::mem::take(run);
    let timers: Vec<RecordTimer> = run
        .iter_mut()
        .map(|(_, _, _, timer)| std::mem::replace(timer, RecordTimer::off()))
        .collect();
    // Every event of a run has one origin (`apply_batch_in` splits runs
    // where it changes).
    let backfill = matches!(run[0].1.origin, Origin::Backfill { .. });
    let pool = if backfill {
        &state.backfill_db
    } else {
        &state.db
    };
    let prepared: Vec<PreparedRecord> = run.iter().map(|(_, _, p, _)| p.clone()).collect();
    let started = Instant::now();
    let written = crate::db::with_change_reason(
        backfill.then(|| "backfill".to_string()),
        crate::db::retry_on_busy(|| state.records.write_network(pool, &prepared)),
    )
    .await;
    // One transaction for the run, so each record's share is an even one.
    let share = started.elapsed() / u32::try_from(timers.len()).unwrap_or(u32::MAX);
    // Which of the run's records changed what was stored: a URI written
    // twice counts once, on its last copy, as below.
    let mut changed_slots = vec![false; timers.len()];
    if let Ok(changed) = &written {
        let mut left: HashSet<&str> = changed.iter().map(|c| c.uri.as_str()).collect();
        for (i, (_, ev, _, _)) in run.iter().enumerate().rev() {
            if left.remove(ev.key.uri().as_str()) {
                changed_slots[i] = true;
            }
        }
    }
    for (mut timer, changed) in timers.into_iter().zip(changed_slots) {
        timer.changed(changed);
        let timer = if written.is_ok() {
            timer
        } else {
            timer.undelivered()
        };
        timer.finish(&state.metrics, Some((stages::WRITE, share)));
    }
    let changed = match written {
        Ok(changed) => changed,
        Err(e) => {
            tracing::warn!(
                records = prepared.len(),
                "failed to write a batch of records: {e}"
            );
            out.outcomes.truncate(run[0].0);
            out.changed.truncate(run[0].0);
            return Err((failed_write_outcome(&e), e.to_string()));
        }
    };
    let mut changed: HashSet<String> = changed.into_iter().map(|c| c.uri).collect();
    for (_, ev, _, _) in run.iter() {
        state.repo_event_held.stored(&ev.key.did);
    }

    // A URI written twice in the run counts as changed once, on its last
    // copy (the one stored).
    let mut fresh = Vec::new();
    for (slot, ev, _, _) in run.iter().rev() {
        let uri = ev.key.uri();
        if changed.remove(&uri) {
            out.changed[*slot] = true;
            fresh.push((ev, uri));
        }
    }
    fresh.reverse();
    let verbose = state.verbose_event_logging.load(Ordering::Relaxed);
    let mut uris = Vec::with_capacity(fresh.len());
    for (ev, uri) in fresh {
        if verbose {
            log_record(state, "record.created", Severity::Info, ev, &uri, None).await;
        }
        uris.push(uri);
    }
    fetch_labels(state, &uris).await;
    Ok(())
}

/// A dead-letter retry: run the dead letter's script once, then apply the
/// event with what it returned. `Err` with the script's error when it still
/// fails; nothing is applied or dead-lettered again then.
pub(crate) async fn apply_retry(
    state: &AppState,
    script: &ResolvedScript,
    ev: &RecordEvent,
) -> Result<IngestOutcome, String> {
    let uri = ev.key.uri();
    let hook = crate::lua::run_record_event_once(
        state,
        script,
        RecordEventPayload {
            nsid: &ev.key.collection,
            action: ev.action.as_str(),
            uri: &uri,
            did: &ev.key.did,
            rkey: &ev.key.rkey,
            record: ev.body.as_ref(),
        },
    )
    .await?;
    Ok(apply_record(state, ev, Hook::Given(hook)).await)
}

/// A plugin dead letter's retry: run the record scripts again from the
/// plugin that failed, then apply the event with what they returned.
pub(crate) async fn apply_plugin_retry(
    state: &AppState,
    plugin_id: &str,
    ev: &RecordEvent,
) -> Result<IngestOutcome, String> {
    let uri = ev.key.uri();
    let hook = crate::lua::scripts::retry_record_chain_from(
        state,
        plugin_id,
        RecordEventPayload {
            nsid: &ev.key.collection,
            action: ev.action.as_str(),
            uri: &uri,
            did: &ev.key.did,
            rkey: &ev.key.rkey,
            record: ev.body.as_ref(),
        },
    )
    .await?;
    Ok(apply_record(state, ev, Hook::Given(hook)).await)
}

/// Whether `collection` is an indexed record lexicon. A record lexicon
/// installed unindexed is known but not ingested, so its events are skipped
/// like an unknown collection's.
pub(crate) async fn is_tracked(state: &AppState, collection: &str) -> bool {
    state.lexicons.is_indexed(collection)
}

/// Run the record hook for one create/update and say what to store. The CID
/// check comes first: a body that does not hash to its claimed CID is never
/// hooked or stored. An event without a CID skips the check.
///
/// The timer it answers has measured the record up to its decision; the
/// caller finishes it once the record is written, or at once when it is not.
pub(crate) async fn hook_body(
    state: &AppState,
    ev: &RecordEvent,
    body: &Value,
) -> (HookedBody, RecordTimer) {
    hook_body_with(state, ev, body, Hook::Run).await
}

async fn hook_body_with(
    state: &AppState,
    ev: &RecordEvent,
    body: &Value,
    hook: Hook,
) -> (HookedBody, RecordTimer) {
    let (decision, timer) = hook_decision(state, ev, body, hook).await;
    let hooked = match decision {
        Decision::Proceed => HookedBody::Store(body.clone()),
        Decision::Replace(v) => HookedBody::Store(v),
        Decision::Skip => HookedBody::Skip,
        Decision::CidMismatch => HookedBody::CidMismatch,
    };
    (hooked, timer)
}

/// [`decide`], timed.
async fn hook_decision(
    state: &AppState,
    ev: &RecordEvent,
    body: &Value,
    hook: Hook,
) -> (Decision, RecordTimer) {
    let mut timer = RecordTimer::start(&state.metrics, ev);
    let decision = decide(state, ev, body, hook, &mut timer).await;
    timer.decided(match &decision {
        Decision::Proceed => RecordDecision::Proceed,
        Decision::Replace(_) => RecordDecision::Replace,
        Decision::Skip => RecordDecision::Skip,
        Decision::CidMismatch => RecordDecision::CidMismatch,
    });
    (decision, timer)
}

async fn decide(
    state: &AppState,
    ev: &RecordEvent,
    body: &Value,
    hook: Hook,
    timer: &mut RecordTimer,
) -> Decision {
    let uri = ev.key.uri();
    let cid = ev.cid.as_deref().unwrap_or_default();

    // Reject records whose claimed CID doesn't match their content
    // (security review L9). A hostile source (a PDS reached by crawl is
    // attacker-controllable through the DID document) could otherwise store
    // a record under a mismatched CID. `Skipped` (no/unencodable CID)
    // proceeds unchanged.
    let checking = Instant::now();
    let checked = crate::cid_verify::verify_record_cid(cid, body);
    timer.stage(stages::CID_CHECK, checking.elapsed());
    if checked == crate::cid_verify::CidCheck::Mismatch {
        if matches!(ev.origin, Origin::Backfill { .. }) {
            tracing::warn!(
                collection = ev.key.collection,
                did = ev.key.did,
                rkey = ev.key.rkey,
                claimed_cid = %cid,
                "record content does not match claimed CID, skipping"
            );
        }
        log_event(
            &state.db,
            EventLog {
                event_type: "record.cid_mismatch".to_string(),
                severity: Severity::Warn,
                actor_did: None,
                subject: Some(uri.clone()),
                detail: serde_json::json!({
                    "collection": ev.key.collection,
                    "did": ev.key.did,
                    "rkey": ev.key.rkey,
                    "claimed_cid": cid,
                    "reason": "record content does not match claimed CID",
                }),
            },
            state.db_backend,
        )
        .await;
        return Decision::CidMismatch;
    }

    if crate::lexicon::record_key::check(state, &ev.key.did, &ev.key.collection, Some(&ev.key.rkey))
        .await
        .is_err()
    {
        return Decision::Skip;
    }

    // Run record-event script (if any) before storing. The script's
    // return value determines what gets written:
    //   Skip → skip indexing entirely
    //   Replace(record) → upsert with that record body
    //   Proceed → upsert with the record as it arrived
    // The dispatcher cascades `record.<action>:<nsid>` →
    // `record.index:<nsid>`; failures are dead-lettered fail-open.
    let outcome = match hook {
        Hook::Run => {
            #[cfg(test)]
            let _running = hooks_in_flight::Running::start();
            timer
                .hooking(crate::lua::run_record_event_script(
                    state,
                    RecordEventPayload {
                        nsid: &ev.key.collection,
                        action: ev.action.as_str(),
                        uri: &uri,
                        did: &ev.key.did,
                        rkey: &ev.key.rkey,
                        record: Some(body),
                    },
                ))
                .await
        }
        Hook::Given(outcome) => outcome,
    };
    match outcome {
        RecordHookOutcome::Skip => {
            log_skipped(state, ev, &uri).await;
            Decision::Skip
        }
        RecordHookOutcome::Replace(v) => Decision::Replace(v),
        RecordHookOutcome::Proceed => Decision::Proceed,
    }
}

/// `record.skipped`, gated like `record.created`/`record.deleted`: a
/// filtering script skips far more records than it keeps, so logging every
/// skip writes a row per discarded firehose record.
async fn log_skipped(state: &AppState, ev: &RecordEvent, uri: &str) {
    if state.verbose_event_logging.load(Ordering::Relaxed) {
        log_event(
            &state.db,
            EventLog {
                event_type: "record.skipped".to_string(),
                severity: Severity::Info,
                actor_did: None,
                subject: Some(uri.to_string()),
                detail: serde_json::json!({
                    "collection": ev.key.collection,
                    "did": ev.key.did,
                    "rkey": ev.key.rkey,
                    "reason": "script returned nil",
                }),
            },
            state.db_backend,
        )
        .await;
    }
}

/// `record.created` / `record.deleted` for `ev`, with the error when there
/// is one.
async fn log_record(
    state: &AppState,
    event_type: &str,
    severity: Severity,
    ev: &RecordEvent,
    uri: &str,
    error: Option<&sqlx::Error>,
) {
    let mut detail = serde_json::json!({
        "collection": ev.key.collection,
        "did": ev.key.did,
        "rkey": ev.key.rkey,
    });
    if let Some(e) = error {
        detail["error"] = e.to_string().into();
    }
    log_event(
        &state.db,
        EventLog {
            event_type: event_type.to_string(),
            severity,
            actor_did: None,
            subject: Some(uri.to_string()),
            detail,
        },
        state.db_backend,
    )
    .await;
}

fn prepare(ev: &RecordEvent, body: &Value) -> PreparedRecord {
    PreparedRecord {
        did: ev.key.did.clone(),
        collection: ev.key.collection.clone(),
        rkey: ev.key.rkey.clone(),
        record_json: serde_json::to_string(body).unwrap_or_default(),
        cid: ev.cid.clone().unwrap_or_default(),
        rev: ev.rev.clone(),
    }
}

/// Fetch labels for freshly written records, when any labeler is subscribed.
async fn fetch_labels(state: &AppState, uris: &[String]) {
    if uris.is_empty() || !crate::labeler::has_active_subscriptions(state).await {
        return;
    }
    let shared = Arc::new(state.clone());
    for uri in uris {
        crate::labeler::backfill_labels_for_uri(Arc::clone(&shared), uri.clone());
    }
}

/// One record event: upsert or delete the record, run its hook, or handle a
/// lexicon schema event.
async fn apply_record(state: &AppState, ev: &RecordEvent, hook: Hook) -> IngestOutcome {
    apply_record_changed(state, ev, hook).await.0
}

/// [`apply_record`], and whether the event changed what is stored, where it
/// can say (see [`Applied::changed`]).
async fn apply_record_changed(
    state: &AppState,
    ev: &RecordEvent,
    hook: Hook,
) -> (IngestOutcome, bool) {
    // Handle lexicon schema events for tracked network lexicons.
    if ev.key.collection == LEXICON_SCHEMA_COLLECTION {
        let outcome =
            lexicon_schema_event(state, &ev.key.did, &ev.key.rkey, ev.action.as_str()).await;
        return (outcome, false);
    }

    // Skip records whose collection is not tracked by a registered record-type lexicon.
    if !is_tracked(state, &ev.key.collection).await {
        tracing::debug!(
            collection = %ev.key.collection,
            "skipping record for untracked collection"
        );
        return (IngestOutcome::Skipped, false);
    }

    if let Some(ext) = state.records.external_route(&ev.key.collection) {
        return apply_claimed(state, ext.as_ref(), ev, hook).await;
    }

    (apply_local(state, ev, hook).await, false)
}

/// A tracked record event of a collection kept in the instance database.
async fn apply_local(state: &AppState, ev: &RecordEvent, hook: Hook) -> IngestOutcome {
    let db = &state.db;
    let uri = ev.key.uri();
    let reason = matches!(ev.origin, Origin::Backfill { .. }).then(|| "backfill".to_string());
    match ev.action {
        Action::Create | Action::Update => {
            let Some(rec) = &ev.body else {
                return IngestOutcome::Invalid;
            };
            let (hooked, timer) = hook_body_with(state, ev, rec, hook).await;
            let rec_to_store = match hooked {
                HookedBody::Store(v) => v,
                // The delivery this retries failed open and stored the body
                // as it arrived; the hook now says it should not be there.
                HookedBody::Skip if ev.origin == Origin::Retry => {
                    let outcome = remove_failed_open(state, ev, rec, &uri).await;
                    let removed =
                        !matches!(outcome, IngestOutcome::Errored | IngestOutcome::Unavailable);
                    let timer = if removed { timer } else { timer.undelivered() };
                    timer.finish(&state.metrics, None);
                    return outcome;
                }
                HookedBody::Skip | HookedBody::CidMismatch => {
                    timer.finish(&state.metrics, None);
                    return IngestOutcome::Skipped;
                }
            };

            let prepared = prepare(ev, &rec_to_store);
            let started = Instant::now();
            let written = crate::db::with_change_reason(
                reason,
                crate::db::retry_on_busy(|| {
                    state
                        .records
                        .write_network(db, std::slice::from_ref(&prepared))
                }),
            )
            .await
            .map(|changed| !changed.is_empty());
            let mut timer = timer;
            timer.changed(written.as_ref().is_ok_and(|changed| *changed));
            let timer = if written.is_ok() {
                timer
            } else {
                timer.undelivered()
            };
            timer.finish(&state.metrics, Some((stages::WRITE, started.elapsed())));
            match written {
                Ok(changed) => {
                    state.repo_event_held.stored(&ev.key.did);
                    // An identical redelivery changed nothing, so there is
                    // nothing new to log or to fetch labels for.
                    if changed {
                        if state.verbose_event_logging.load(Ordering::Relaxed) {
                            log_record(state, "record.created", Severity::Info, ev, &uri, None)
                                .await;
                        }
                        if crate::labeler::has_active_subscriptions(state).await {
                            crate::labeler::backfill_labels_for_uri(
                                Arc::new(state.clone()),
                                uri.clone(),
                            );
                        }
                    }
                    IngestOutcome::Matched
                }
                Err(e) => {
                    tracing::warn!(uri = %uri, "failed to upsert record: {e}");
                    log_record(state, "record.created", Severity::Error, ev, &uri, Some(&e)).await;
                    failed_write_outcome(&e)
                }
            }
        }
        Action::Delete => {
            // Run record-event script (if any) before deleting. Only a
            // script that actually ran and returned `nil` aborts the
            // delete — no script, or a dead-lettered one, proceeds.
            let (hook_result, timer) = delete_hook(state, ev, &uri, hook).await;
            if hook_result == RecordHookOutcome::Skip {
                timer.finish(&state.metrics, None);
                // Gated for the same reason as the create path.
                log_skipped(state, ev, &uri).await;
                return IngestOutcome::Skipped;
            }

            let now = now_rfc3339();
            let backfill_running = state.source.backfill_running(&ev.key.collection).await;
            let started = Instant::now();
            let deleted = crate::db::with_change_reason(
                reason,
                crate::db::retry_on_busy(|| {
                    state.records.delete_network(
                        db,
                        &uri,
                        &ev.key.did,
                        &ev.key.collection,
                        ev.rev.as_deref(),
                        &now,
                        backfill_running,
                    )
                }),
            )
            .await;
            let timer = if deleted.is_ok() {
                timer
            } else {
                timer.undelivered()
            };
            timer.finish(&state.metrics, Some((stages::WRITE, started.elapsed())));
            match deleted {
                Ok(_) => {
                    if state.verbose_event_logging.load(Ordering::Relaxed) {
                        log_record(state, "record.deleted", Severity::Info, ev, &uri, None).await;
                    }
                    IngestOutcome::Matched
                }
                Err(e) => {
                    tracing::warn!(uri = %uri, "failed to delete record: {e}");
                    log_record(state, "record.deleted", Severity::Error, ev, &uri, Some(&e)).await;
                    failed_write_outcome(&e)
                }
            }
        }
    }
}

/// The delete hook's outcome for `ev`, and the timer that measured it, for
/// the caller to finish once the delete is applied.
async fn delete_hook(
    state: &AppState,
    ev: &RecordEvent,
    uri: &str,
    hook: Hook,
) -> (RecordHookOutcome, RecordTimer) {
    let mut timer = RecordTimer::start(&state.metrics, ev);
    let outcome = match hook {
        Hook::Run => {
            timer
                .hooking(crate::lua::run_record_event_script(
                    state,
                    RecordEventPayload {
                        nsid: &ev.key.collection,
                        action: "delete",
                        uri,
                        did: &ev.key.did,
                        rkey: &ev.key.rkey,
                        record: ev.body.as_ref(),
                    },
                ))
                .await
        }
        Hook::Given(outcome) => outcome,
    };
    timer.decided(if outcome == RecordHookOutcome::Skip {
        RecordDecision::Skip
    } else {
        RecordDecision::Proceed
    });
    (outcome, timer)
}

/// How often an ignored keep-on-delete is reported per collection, unless
/// verbose event logging reports each one.
const IGNORED_KEEP_EVERY: Duration = Duration::from_secs(3600);

/// When each collection last reported an ignored keep-on-delete, and how many
/// it has ignored since.
#[derive(Default)]
pub struct IgnoredKeeps(std::sync::Mutex<HashMap<String, (Instant, u64)>>);

impl IgnoredKeeps {
    /// Counts one ignored keep of `collection` at `now`. Answers how many to
    /// report, this one included, when a report is due.
    pub fn note(&self, collection: &str, now: Instant) -> Option<u64> {
        let mut seen = self.0.lock().unwrap_or_else(|e| e.into_inner());
        if let Some((last, since)) = seen.get_mut(collection)
            && now.duration_since(*last) < IGNORED_KEEP_EVERY
        {
            *since += 1;
            return None;
        }
        let ignored = seen.get(collection).map_or(0, |(_, since)| *since) + 1;
        seen.insert(collection.to_string(), (now, 0));
        Some(ignored)
    }
}

/// A delete hook returned nil, asking to keep a record the storage that
/// claims it has deleted. It can't be kept, and a script written to keep
/// deleted records would otherwise lose them silently, so this warns: each
/// time under verbose event logging, else once an hour per collection with
/// how many were ignored.
async fn report_ignored_keep(state: &AppState, ev: &RecordEvent, uri: &str) {
    let ignored = if state.verbose_event_logging.load(Ordering::Relaxed) {
        1
    } else {
        match state.ignored_keeps.note(&ev.key.collection, Instant::now()) {
            Some(ignored) => ignored,
            None => return,
        }
    };
    tracing::warn!(
        collection = %ev.key.collection,
        ignored,
        "a delete hook asked to keep a record its storage deleted; it is gone"
    );
    log_event(
        &state.db,
        EventLog {
            event_type: "record.skip_ignored".to_string(),
            severity: Severity::Warn,
            actor_did: None,
            subject: Some(uri.to_string()),
            detail: serde_json::json!({
                "collection": ev.key.collection,
                "did": ev.key.did,
                "rkey": ev.key.rkey,
                "ignored": ignored,
                "reason": "script returned nil for a record deleted from the store that holds it",
            }),
        },
        state.db_backend,
    )
    .await;
}

/// A record event for a collection an external storage claims. Its body is
/// already in that storage (`stored`); the hook runs as for a local record
/// and only its result is written, as a delta on this instance's view:
/// Proceed, Replace or Hide (a skip). A delete clears the delta
/// unconditionally (`for_rev: None`); its hook runs, but cannot keep a
/// record the storage no longer has. An event that is
/// not `stored` came from somewhere other than the claiming store's feed and
/// is refused, so nothing for a claimed collection is written locally.
///
/// Also says whether the event changed what is stored: a create or update
/// whose Proceed or Replace delta applied.
async fn apply_claimed(
    state: &AppState,
    ext: &dyn RecordStorage,
    ev: &RecordEvent,
    hook: Hook,
) -> (IngestOutcome, bool) {
    let uri = ev.key.uri();
    if !ev.stored {
        tracing::warn!(
            uri = %uri,
            "a record of a collection stored outside this instance arrived from another source"
        );
        log_record(
            state,
            "record.unstored_claimed",
            Severity::Warn,
            ev,
            &uri,
            None,
        )
        .await;
        return (IngestOutcome::Invalid, false);
    }
    let (delta, outcome, timer) = match ev.action {
        Action::Create | Action::Update => {
            let Some(body) = &ev.body else {
                return (IngestOutcome::Invalid, false);
            };
            let (decision, timer) = hook_decision(state, ev, body, hook).await;
            let (delta, outcome) = match decision {
                Decision::Proceed => (Delta::Proceed, IngestOutcome::Matched),
                Decision::Replace(replaced) => (
                    Delta::Replace {
                        // A retried event carries no CID: name the
                        // replaced body by its own.
                        cid: ev.cid.clone().unwrap_or_else(|| {
                            crate::cid_verify::compute_record_cid(&replaced)
                                .map(|cid| cid.to_string())
                                .unwrap_or_default()
                        }),
                        rev: ev.rev.clone(),
                        body: serde_json::to_string(&replaced).unwrap_or_default(),
                    },
                    IngestOutcome::Matched,
                ),
                Decision::Skip | Decision::CidMismatch => (Delta::Hide, IngestOutcome::Skipped),
            };
            (delta, outcome, timer)
        }
        Action::Delete => {
            let (hooked, timer) = delete_hook(state, ev, &uri, hook).await;
            if hooked == RecordHookOutcome::Skip {
                report_ignored_keep(state, ev, &uri).await;
            }
            (Delta::Proceed, IngestOutcome::Matched, timer)
        }
    };
    // The storage's own reads and writes for the delta, whatever they come
    // to: a Hide is a write there as much as a Proceed is.
    let writing = Instant::now();
    let event_type = match ev.action {
        Action::Delete => "record.deleted",
        Action::Create | Action::Update => "record.created",
    };
    // A delete's clear is unconditional: the store no longer holds the
    // record, so no rev of it is left to guard by, and a Replace or Hide
    // left behind would cover a later re-create of the same key.
    //
    // A dead-letter retry carries no rev. Its delta applies only to the
    // version the dead letter was made from: while the claiming store still
    // holds that body, and at that version's rev, so the store's own rev
    // check guards it too. A version that changed or went since is left
    // alone, as the local path's `delete_network_if_body` leaves it.
    let mut for_rev = match ev.action {
        Action::Delete => None,
        Action::Create | Action::Update => ev.rev.clone(),
    };
    if ev.origin == Origin::Retry && ev.action != Action::Delete {
        let route = ext.read_route(&ev.key.collection);
        match crate::record_store::RecordStore::stored_version_on(&route, &uri).await {
            Ok(Some((stored, rev)))
                if serde_json::from_str::<Value>(&stored).ok().as_ref() == ev.body.as_ref() =>
            {
                for_rev = rev;
            }
            Ok(_) => {
                timer.finish(&state.metrics, Some((stages::DELTA, writing.elapsed())));
                tracing::debug!(uri = %uri, "a retried delta's record changed since; dropped");
                return (outcome, false);
            }
            Err(e) => {
                timer
                    .undelivered()
                    .finish(&state.metrics, Some((stages::DELTA, writing.elapsed())));
                tracing::warn!(uri = %uri, "failed to read a retried record: {e}");
                log_record(state, event_type, Severity::Error, ev, &uri, Some(&e)).await;
                return (
                    if ext.unavailable(&e) {
                        IngestOutcome::Unavailable
                    } else {
                        failed_write_outcome(&e)
                    },
                    false,
                );
            }
        }
    }
    let applied = ext.apply_delta(&ev.key, delta, for_rev.as_deref()).await;
    // The claiming store writes the record itself; whether that changed
    // anything isn't known here.
    let mut timer = timer;
    timer.change_unknown();
    let timer = if applied.is_ok() {
        timer
    } else {
        timer.undelivered()
    };
    timer.finish(&state.metrics, Some((stages::DELTA, writing.elapsed())));
    match applied {
        Ok(()) => {
            let stored = outcome == IngestOutcome::Matched && ev.action != Action::Delete;
            if stored {
                fetch_labels(state, std::slice::from_ref(&uri)).await;
            }
            (outcome, stored)
        }
        Err(e) => {
            tracing::warn!(uri = %uri, "failed to apply a record's delta: {e}");
            log_record(state, event_type, Severity::Error, ev, &uri, Some(&e)).await;
            let outcome = if ext.unavailable(&e) {
                IngestOutcome::Unavailable
            } else {
                failed_write_outcome(&e)
            };
            (outcome, false)
        }
    }
}

/// A dead-letter retry whose hook now skips its create or update: remove the
/// row its failed-open delivery stored, while that row still holds the
/// dead letter's body (a newer write since is left alone). `Skipped`, or a
/// failed delete's outcome.
async fn remove_failed_open(
    state: &AppState,
    ev: &RecordEvent,
    body: &Value,
    uri: &str,
) -> IngestOutcome {
    let now = now_rfc3339();
    let removed = crate::db::retry_on_busy(|| {
        state.records.delete_network_if_body(
            &state.db,
            uri,
            &ev.key.did,
            &ev.key.collection,
            body,
            &now,
        )
    })
    .await;
    match removed {
        Ok(removed) => {
            if removed && state.verbose_event_logging.load(Ordering::Relaxed) {
                log_record(state, "record.deleted", Severity::Info, ev, uri, None).await;
            }
            IngestOutcome::Skipped
        }
        Err(e) => {
            tracing::warn!(uri = %uri, "failed to delete record: {e}");
            log_record(state, "record.deleted", Severity::Error, ev, uri, Some(&e)).await;
            failed_write_outcome(&e)
        }
    }
}

/// `Unavailable` when `e` means the database could not be reached, `Invalid`
/// when it refused the data itself, otherwise `Errored`.
pub(crate) fn failed_write_outcome(e: &sqlx::Error) -> IngestOutcome {
    if crate::db::is_unavailable(e) {
        IngestOutcome::Unavailable
    } else if crate::db::is_invalid_data(e) {
        IngestOutcome::Invalid
    } else {
        IngestOutcome::Errored
    }
}

/// Handle a `com.atproto.lexicon.schema` record event for tracked network
/// lexicons: `nsid` is the record's rkey, `action` its operation as the
/// source spelled it. The event only says something changed: what applies is
/// the record as the authority's repo proves it now, fetched again. `Errored`
/// when that can't be fetched, so the event is retried; `SchemaEvent` when it
/// was applied or is not one HappyView tracks; a database error is
/// classified like a record write's.
pub(crate) async fn lexicon_schema_event(
    state: &AppState,
    did: &str,
    nsid: &str,
    action: &str,
) -> IngestOutcome {
    let lexicons = &state.lexicons;

    // Only a tracked network lexicon, and only from the authority it resolved to.
    let Some(tracked) = lexicons.get_network(nsid).await else {
        return IngestOutcome::SchemaEvent;
    };
    if tracked.authority_did.as_deref() != Some(did) {
        return IngestOutcome::SchemaEvent;
    }

    let failed = |e: crate::catalog::NetworkWriteError| match e {
        crate::catalog::NetworkWriteError::Invalid(message) => {
            tracing::warn!(nsid, "failed to parse lexicon schema event: {message}");
            IngestOutcome::Invalid
        }
        // Memory is left alone too, so it and the table still agree. The
        // outcome says whether the caller should retry this event (the
        // Jetstream worker does); nothing else will.
        crate::catalog::NetworkWriteError::Db(e) => {
            tracing::warn!(nsid, error = %e, "failed to apply lexicon schema event");
            failed_write_outcome(&e)
        }
    };

    if !matches!(action, "create" | "update" | "delete") {
        return IngestOutcome::Invalid;
    }
    let proven = match proven_lexicon(state, did, nsid).await {
        Ok(proven) => proven,
        Err(outcome) => return outcome,
    };

    match action {
        "create" | "update" => {
            let Some(rec) = proven else {
                tracing::debug!(
                    nsid,
                    "network lexicon event not applied: its authority's repo no longer holds it"
                );
                return IngestOutcome::SchemaEvent;
            };
            let claims = match crate::plugin::claims::claims(state, nsid).await {
                Ok(claims) => claims,
                Err(e) => {
                    tracing::warn!(nsid, "failed to read plugin claims: {e}");
                    return IngestOutcome::Errored;
                }
            };
            match crate::plugin::claims::update_network(
                &state.db,
                state.db_backend,
                lexicons,
                nsid,
                rec,
                &claims,
            )
            .await
            {
                Ok(crate::plugin::claims::NetworkUpdate::Held(pending)) => {
                    tracing::warn!(
                        nsid,
                        ?pending,
                        "network lexicon update held: installed plugins rely on the copy here"
                    );
                }
                Ok(crate::plugin::claims::NetworkUpdate::Deferred) => {
                    tracing::warn!(
                        nsid,
                        "network lexicon update not applied: an authority change waits for the operator"
                    );
                }
                Ok(crate::plugin::claims::NetworkUpdate::Applied(Some(_))) => {
                    tracing::info!(nsid, "updated network lexicon from network event");
                    if lexicons
                        .get_network(nsid)
                        .await
                        .is_some_and(|l| l.parsed.lexicon_type == LexiconType::Record)
                    {
                        let _ = state
                            .collections_tx
                            .send_replace(lexicons.get_record_collections().await);
                    }
                }
                Ok(crate::plugin::claims::NetworkUpdate::Applied(None)) => {}
                Err(e) => return failed(e),
            }
        }
        "delete" => {
            if proven.is_some() {
                tracing::info!(
                    nsid,
                    "network lexicon delete not applied: its authority's repo still holds it"
                );
                return IngestOutcome::SchemaEvent;
            }
            let claims = match crate::plugin::claims::claims(state, nsid).await {
                Ok(claims) => claims,
                Err(e) => {
                    tracing::warn!(nsid, "failed to read plugin claims: {e}");
                    return IngestOutcome::Errored;
                }
            };
            let mut plugins = crate::plugin::claims::relying_on(lexicons, nsid, &claims);
            match crate::plugin::claims::declarers(state, nsid).await {
                Ok(declarers) => plugins.extend(declarers.into_iter().map(|d| d.plugin_id)),
                Err(e) => {
                    tracing::warn!(nsid, "failed to read plugin claims: {e}");
                    return IngestOutcome::Errored;
                }
            }
            plugins.sort();
            plugins.dedup();
            if !plugins.is_empty() {
                match crate::plugin::claims::authority_waiting(&state.db, state.db_backend, nsid)
                    .await
                {
                    Ok(Some(_)) => {
                        tracing::warn!(
                            nsid,
                            "network lexicon delete not applied: an authority change waits for the operator"
                        );
                        return IngestOutcome::SchemaEvent;
                    }
                    Ok(None) => {}
                    Err(e) => return failed(e.into()),
                }
                let pending = crate::plugin::claims::PendingUpdate::Delete { plugins };
                return match lexicons
                    .hold_network(&state.db, state.db_backend, nsid, &pending)
                    .await
                {
                    Ok(_) => {
                        tracing::warn!(
                            nsid,
                            ?pending,
                            "network lexicon delete held: installed plugins rely on it"
                        );
                        IngestOutcome::SchemaEvent
                    }
                    Err(e) => failed(e),
                };
            }
            match lexicons
                .remove_network(&state.db, state.db_backend, nsid)
                .await
            {
                Ok(true) => {
                    tracing::info!(nsid, "removed network lexicon from network delete event");
                    let _ = state
                        .collections_tx
                        .send_replace(lexicons.get_record_collections().await);
                }
                Ok(false) => {}
                Err(e) => return failed(e),
            }
        }
        _ => return IngestOutcome::Invalid,
    }
    IngestOutcome::SchemaEvent
}

/// The authority `did`'s record for `nsid` as its repo proves it now, or
/// `None` when the repo doesn't hold it. `Invalid` when the record it serves
/// can't be verified or is filed under another id; `Errored`, to be retried,
/// when it can't be fetched in time.
async fn proven_lexicon(
    state: &AppState,
    did: &str,
    nsid: &str,
) -> Result<Option<Value>, IngestOutcome> {
    let authorities = &state.lexicon_authorities;
    let fetched = async {
        let authority = authorities
            .of_did(&state.http, &state.config.plc_url, did)
            .await
            .map_err(|e| (e, IngestOutcome::Errored))?;
        crate::resolve::fetch_lexicon_state(&state.http, &authority, nsid)
            .await
            .map_err(|e| {
                let outcome = match e {
                    crate::error::AppError::BadRequest(_) => IngestOutcome::Invalid,
                    _ => IngestOutcome::Errored,
                };
                (e, outcome)
            })
    };
    match tokio::time::timeout(authorities.fetch_limit(), fetched).await {
        Ok(Ok(proven)) => Ok(proven),
        Ok(Err((e, IngestOutcome::Invalid))) => {
            tracing::warn!(
                nsid,
                did,
                "network lexicon event skipped, and the copy here kept: {e}"
            );
            Err(IngestOutcome::Invalid)
        }
        Ok(Err((e, outcome))) => {
            tracing::debug!(nsid, "network lexicon event not applied yet: {e}");
            Err(outcome)
        }
        Err(_) => {
            tracing::debug!(
                nsid,
                "network lexicon event not applied yet: its record took too long to fetch"
            );
            Err(IngestOutcome::Errored)
        }
    }
}

// ---------------------------------------------------------------------------
// Account, sync and identity events
// ---------------------------------------------------------------------------
//
// With no `kinds` filter, account, identity and sync events arrive for every
// repo on the network, not only those this instance holds, so nothing here
// logs unless it found or changed records for the DID.

fn tid(time_us: i64) -> String {
    crate::tid::tid_from_unix_microseconds(time_us)
}

async fn log(state: &AppState, event_type: &str, severity: Severity, did: &str, detail: Value) {
    log_event(
        &state.db,
        EventLog {
            event_type: event_type.to_string(),
            severity,
            actor_did: None,
            subject: Some(did.to_string()),
            detail,
        },
        state.db_backend,
    )
    .await;
}

/// An account event. `as_of_us` set: a marker replayed from the archive,
/// acting as of its own time (plan ruling P2): it purges only rows older than
/// itself and never lifts or lowers a newer tombstone, so applying it after
/// the commits of the same range leaves what seq order would, and live
/// writes made since survive. `None`: the live path.
#[allow(clippy::too_many_arguments)]
async fn account_event(
    state: &AppState,
    did: &str,
    active: bool,
    status: Option<&str>,
    as_of_us: Option<i64>,
    seq: Option<i64>,
    time_us: Option<i64>,
    collections: Option<&[String]>,
) -> Applied {
    // Before HappyView acts on it, so an `account:delete` script runs while
    // the account's records are still held.
    Box::pin(crate::repo_events::account(
        state, did, active, status, as_of_us, seq, time_us,
    ))
    .await;
    let before = as_of_us.map(tid);
    // The DID tombstone's rev: when the source saw the event.
    let witnessed = time_us
        .or(as_of_us)
        .unwrap_or_else(|| chrono::Utc::now().timestamp_micros());
    let applied = match (active, status) {
        (false, Some("deleted")) => {
            crate::db::with_change_reason(
                Some("purge:deleted".to_string()),
                account_purged(
                    state,
                    did,
                    seq,
                    witnessed,
                    "jetstream.account_deleted",
                    None,
                    before.as_deref(),
                    collections,
                ),
            )
            .await
        }
        (false, Some(status @ ("takendown" | "suspended"))) => {
            crate::db::with_change_reason(
                Some(format!("purge:{status}")),
                account_purged(
                    state,
                    did,
                    seq,
                    witnessed,
                    "jetstream.account_takendown",
                    Some(status),
                    before.as_deref(),
                    collections,
                ),
            )
            .await
        }
        // Historical deactivations aren't news.
        (false, _) if as_of_us.is_some() => Applied::ok(IngestOutcome::Matched),
        (false, status) => account_inactive(state, did, status).await,
        (true, _) => account_active(state, did, before.as_deref()).await,
    };
    // A purge changes what is held, so the next event looks again.
    state.repo_event_held.forget(did);
    // A deleted account's recorded state goes once it is purged; a purge
    // that failed is applied again, and must not run account:delete twice.
    if as_of_us.is_none() && !active && status == Some("deleted") && applied.error.is_none() {
        Box::pin(crate::repo_events::forget(state, did)).await;
    }
    applied
}

/// `active=false` with `status=deleted`, `takendown` or `suspended` (Decision
/// A1: a takedown is treated like a deletion; a reinstated account's records
/// come back only through a new backfill). Write a DID tombstone first, so a
/// backfill write racing the purge is refused, then purge the DID's network
/// records; local writes awaiting their echo stay. Account events carry no
/// repo rev, so the tombstone's rev is a TID of when the source witnessed the
/// event.
///
/// A deletion is what the emitting host says, and a relay can still be
/// relaying a host the account has migrated away from. So for a deletion
/// (`status` `None`) of an account this instance holds records for, its
/// current PDS is asked first (rulings FR2 and E1): if that says the account
/// is active, nothing is purged or tombstoned, and
/// `jetstream.account_status_mismatch` is logged. If the PDS cannot be asked,
/// the relay is trusted. A takedown or suspension is purged on the relay's
/// word: the relay may have imposed it, and the account's PDS cannot see it.
///
/// The tombstone's transaction holds the DID's lock, and `purge_did_records`
/// takes it again per batch, so that transaction commits before the purge
/// starts.
#[allow(clippy::too_many_arguments)]
async fn account_purged(
    state: &AppState,
    did: &str,
    seq: Option<i64>,
    witnessed_us: i64,
    event_type: &str,
    status: Option<&str>,
    before: Option<&str>,
    collections: Option<&[String]>,
) -> Applied {
    let backend = state.db_backend;
    let deleted = status.is_none();
    let held = deleted
        && match holds_records(state, did).await {
            Ok(held) => held,
            Err(e) => {
                tracing::warn!(did, error = %e, "failed to check an account's records");
                return Applied::failed(&e);
            }
        };
    if held && let Some(pds) = active_at_pds(state, did).await {
        let status = "deleted";
        tracing::warn!(
            did,
            status,
            pds,
            "the account's PDS says it is active; not purging"
        );
        log(
            state,
            "jetstream.account_status_mismatch",
            Severity::Warn,
            did,
            serde_json::json!({ "status": status, "pds": pds, "seq": seq }),
        )
        .await;
        return Applied::ok(IngestOutcome::Matched);
    }
    let rev = tid(witnessed_us);
    let now = now_rfc3339();
    let (rev, now) = (rev.as_str(), now.as_str());
    let tombstoned = crate::db::retry_on_busy(|| async move {
        let mut tx = crate::db::begin_write(&state.db, backend).await?;
        crate::tombstones::write_did_tombstone(&mut tx, backend, did, rev, seq, now).await?;
        tx.commit().await
    })
    .await;
    let purged = match tombstoned {
        Ok(()) => match before {
            None => crate::tombstones::purge_did_records(&state.records, did, collections).await,
            Some(before) => {
                crate::tombstones::purge_did_records_before(
                    &state.records,
                    did,
                    collections,
                    before,
                )
                .await
            }
        },
        Err(e) => Err(e),
    };
    match purged {
        Ok(0) => Applied::ok(IngestOutcome::Matched),
        Ok(purged) => {
            let mut detail = serde_json::json!({ "purged": purged, "seq": seq });
            if let Some(status) = status {
                detail["status"] = status.into();
            }
            if before.is_some() {
                detail["replayed"] = true.into();
            }
            log(state, event_type, Severity::Info, did, detail).await;
            Applied::ok(IngestOutcome::Matched)
        }
        // The worker retries the event; `give_up_fn` logs it if it never
        // applies.
        Err(e) => {
            tracing::warn!(did, error = %e, "failed to purge an account's records");
            Applied::failed(&e)
        }
    }
}

/// Whether this instance holds any network records for `did`.
async fn holds_records(state: &AppState, did: &str) -> Result<bool, sqlx::Error> {
    state.records.holds_network_records(did, None).await
}

#[derive(serde::Deserialize)]
struct RepoStatus {
    active: bool,
}

/// The endpoint of `did`'s current PDS when `com.atproto.sync.getRepoStatus`
/// there says the account is active. `None` when it says otherwise, or when
/// it cannot be asked within `ACCOUNT_STATUS_TIMEOUT`.
async fn active_at_pds(state: &AppState, did: &str) -> Option<String> {
    let check = async {
        let pds =
            crate::profile::resolve_pds_endpoint_once(&state.http, &state.config.plc_url, did)
                .await
                .map_err(|e| e.message)?;
        let url = format!(
            "{}/xrpc/com.atproto.sync.getRepoStatus",
            pds.trim_end_matches('/')
        );
        let response = state
            .http
            .get(&url)
            .query(&[("did", did)])
            .send()
            .await
            .map_err(|e| e.to_string())?;
        if !response.status().is_success() {
            return Err(format!("getRepoStatus answered {}", response.status()));
        }
        let body = happyview_provider::http::read_capped(response, REPO_STATUS_MAX_BYTES).await?;
        let status: RepoStatus = serde_json::from_slice(&body).map_err(|e| e.to_string())?;
        Ok((pds, status.active))
    };
    match tokio::time::timeout(ACCOUNT_STATUS_TIMEOUT, check).await {
        Ok(Ok((pds, active))) => active.then_some(pds),
        Ok(Err(error)) => {
            tracing::debug!(
                did,
                error,
                "could not ask the account's PDS; trusting the relay"
            );
            None
        }
        Err(_) => {
            tracing::debug!(
                did,
                "the account's PDS did not answer in time; trusting the relay"
            );
            None
        }
    }
}

/// Decision A1: a deactivated, desynchronized or throttled account keeps its
/// records (takedowns and suspensions are purged above). Logged when this
/// instance holds any.
async fn account_inactive(state: &AppState, did: &str, status: Option<&str>) -> Applied {
    let held = match holds_records(state, did).await {
        Ok(held) => held,
        Err(e) => {
            tracing::warn!(did, error = %e, "failed to check an inactive account's records");
            return Applied::failed(&e);
        }
    };
    if held {
        log(
            state,
            "jetstream.account_inactive",
            Severity::Info,
            did,
            serde_json::json!({ "status": status }),
        )
        .await;
    }
    Applied::ok(IngestOutcome::Matched)
}

/// `active=true`. Ruling F6: lift the DID's tombstone, whatever event left
/// it, so a reinstated account can be backfilled again. Nearly every account
/// on the network has none, so look before taking the lock.
async fn account_active(state: &AppState, did: &str, before: Option<&str>) -> Applied {
    let backend = state.db_backend;
    let found = crate::tombstones::did_tombstone_rev(&state.db, backend, did).await;
    let lifted = match found {
        Ok(None) => return Applied::ok(IngestOutcome::Matched),
        // A replayed reactivation older than the tombstone lifts nothing.
        // TIDs are fixed-width and base32-sortable, so this is the order
        // `rev_compare` gives.
        Ok(Some(stored)) if before.is_some_and(|before| stored.as_str() >= before) => {
            return Applied::ok(IngestOutcome::Matched);
        }
        Ok(Some(_)) => {
            // The rev check repeats in the DELETE, so a newer tombstone
            // written since the look above survives too.
            crate::db::retry_on_busy(|| async move {
                let mut tx = crate::db::begin_write(&state.db, backend).await?;
                crate::tombstones::lift_did_tombstone(&mut tx, backend, did, before).await?;
                tx.commit().await
            })
            .await
        }
        Err(e) => Err(e),
    };
    match lifted {
        Ok(()) => {
            tracing::info!(did, "lifted the DID tombstone of a reactivated account");
            Applied::ok(IngestOutcome::Matched)
        }
        Err(e) => {
            tracing::warn!(did, error = %e, "failed to lift a reactivated account's tombstone");
            Applied::failed(&e)
        }
    }
}

/// `#sync`: the repo diverged, and its authoritative records follow as
/// creates on this same worker. Drop what is held for the DID in tracked
/// collections so records missing from the replacement set do not linger.
async fn repo_resynced(
    state: &AppState,
    did: &str,
    rev: Option<&str>,
    tracked: &[String],
    before: Option<&str>,
) -> Applied {
    let collections: Vec<String> = tracked
        .iter()
        .filter(|c| c.as_str() != LEXICON_SCHEMA_COLLECTION)
        .cloned()
        .collect();
    let collections = Some(collections.as_slice());
    let purged = match before {
        None => crate::tombstones::purge_did_records(&state.records, did, collections).await,
        Some(before) => {
            crate::tombstones::purge_did_records_before(&state.records, did, collections, before)
                .await
        }
    };
    match purged {
        Ok(0) => Applied::ok(IngestOutcome::Matched),
        Ok(purged) => {
            let mut detail = serde_json::json!({ "purged": purged, "rev": rev });
            if before.is_some() {
                detail["replayed"] = true.into();
            }
            log(state, "jetstream.sync_purged", Severity::Info, did, detail).await;
            Applied::ok(IngestOutcome::Matched)
        }
        // As for an account purge, `give_up_fn` logs it if it never applies.
        Err(e) => {
            tracing::warn!(did, error = %e, "failed to purge a resynced repo");
            Applied::failed(&e)
        }
    }
}

#[cfg(test)]
mod ignored_keep_tests {
    use std::time::{Duration, Instant};

    use super::IgnoredKeeps;

    #[test]
    fn an_ignored_keep_is_reported_once_an_hour_per_collection_with_a_count() {
        let keeps = IgnoredKeeps::default();
        let start = Instant::now();
        assert_eq!(keeps.note("app.a", start), Some(1));
        assert_eq!(keeps.note("app.a", start + Duration::from_secs(60)), None);
        assert_eq!(keeps.note("app.a", start + Duration::from_secs(3599)), None);
        assert_eq!(keeps.note("app.b", start), Some(1), "each collection apart");
        assert_eq!(
            keeps.note("app.a", start + Duration::from_secs(3600)),
            Some(3),
            "the two held back, and this one"
        );
        assert_eq!(keeps.note("app.a", start + Duration::from_secs(3601)), None);
    }
}

#[cfg(test)]
mod hook_concurrency_tests {
    use super::parse_hook_concurrency;

    #[test]
    fn backfill_hook_concurrency_is_read_and_bounded() {
        assert_eq!(parse_hook_concurrency(None), 4);
        assert_eq!(parse_hook_concurrency(Some("")), 4);
        assert_eq!(parse_hook_concurrency(Some(" 8 ")), 8);
        assert_eq!(parse_hook_concurrency(Some("1")), 1);
        assert_eq!(parse_hook_concurrency(Some("0")), 1);
        assert_eq!(parse_hook_concurrency(Some("500")), 32);
        assert_eq!(parse_hook_concurrency(Some("many")), 4);
    }
}
