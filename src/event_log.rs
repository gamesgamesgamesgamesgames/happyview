use crate::db::{DatabaseBackend, adapt_sql, now_rfc3339};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sqlx::AnyPool;
use uuid::Uuid;

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "lowercase")]
pub enum Severity {
    Info,
    Warn,
    Error,
}

impl std::fmt::Display for Severity {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Severity::Info => write!(f, "info"),
            Severity::Warn => write!(f, "warn"),
            Severity::Error => write!(f, "error"),
        }
    }
}

pub struct EventLog {
    pub event_type: String,
    pub severity: Severity,
    pub actor_did: Option<String>,
    pub subject: Option<String>,
    pub detail: Value,
}

/// Events that record access to private data and changes to the audit trail
/// itself. Manual purges never delete them; retention removes them on their
/// own schedule (`space_access_log_retention_days`).
pub const PROTECTED_EVENT_TYPES: &[&str] = &[
    "space.access_granted",
    "space.access_revoked",
    "space.moderator_read",
    "space_inspector.enabled",
    "space_inspector.disabled",
    "event_logs.purged",
    "event_logs.retention_changed",
    "auth.reauthenticated",
    crate::spaces::identity::EVENT_OPERATION,
    crate::spaces::identity::EVENT_EXPORT,
    crate::spaces::identity::EVENT_SETTLED,
    crate::admin::space_identity::EVENT_SETTING,
    crate::spaces::handoff::control::EVENT_STARTED,
    crate::spaces::handoff::control::EVENT_STEP,
    crate::spaces::handoff::control::EVENT_CANCELLED,
    crate::spaces::handoff::control::EVENT_UNDELEGATED,
    crate::spaces::handoff::control::EVENT_COMPLETED,
    crate::spaces::handoff::EVENT_SWITCHED,
    crate::spaces::handoff::legacy::EVENT_REQUESTED,
    crate::spaces::handoff::legacy::EVENT_HELD,
    crate::spaces::handoff::legacy::EVENT_FINISHED,
    crate::spaces::handoff::legacy::EVENT_ABANDONED,
    crate::spaces::handoff::legacy::EVENT_RELEASED,
    crate::spaces::handoff::legacy::EVENT_CANCELLED,
    crate::spaces::owner_key::EVENT_ADDED,
];

/// Setting key for how long protected events are kept before retention
/// sweeps them, in days.
pub const SPACE_ACCESS_RETENTION_SETTING: &str = "space_access_log_retention_days";

/// Default retention for unprotected events, in days, when the setting is
/// unset or unparseable.
pub const DEFAULT_RETENTION_DAYS: u32 = 30;

/// Default retention for protected events, in days, when the setting is unset
/// or unparseable.
pub const DEFAULT_PROTECTED_RETENTION_DAYS: u32 = 365;

/// How an `EventFilter` treats `PROTECTED_EVENT_TYPES`.
#[derive(Debug, Default, Clone, Copy, PartialEq)]
pub enum ProtectedEvents {
    /// Match protected and unprotected rows alike.
    #[default]
    Include,
    /// Match only unprotected rows.
    Exclude,
    /// Match only protected rows.
    Only,
}

/// True when a filter names a protected type or a category containing one.
pub fn names_protected(filter: &EventFilter) -> bool {
    let type_hit = filter
        .event_type
        .as_deref()
        .is_some_and(|t| PROTECTED_EVENT_TYPES.contains(&t));
    let category_hit = filter.category.as_deref().is_some_and(|c| {
        c.split(',').map(str::trim).any(|part| {
            PROTECTED_EVENT_TYPES
                .iter()
                .any(|t| t.starts_with(&format!("{part}.")))
        })
    });
    type_hit || category_hit
}

/// A filter over `happyview_event_logs`, shared by the admin list and count
/// endpoints, the purge job, and the retention sweep.
///
/// Sharing one builder is what keeps the purge's preview count truthful: a
/// count that re-implemented these clauses could disagree with what the purge
/// actually deletes, and the whole confirm step rests on that number.
#[derive(Debug, Default, Clone)]
pub struct EventFilter {
    pub event_type: Option<String>,
    /// Comma-separated list of `event_type` prefixes, e.g. `record,script`.
    pub category: Option<String>,
    /// Comma-separated list of severities, e.g. `warn,error`.
    pub severity: Option<String>,
    /// Substring match against `subject`.
    pub subject: Option<String>,
    /// Inclusive lower bound on `created_at`.
    pub after: Option<String>,
    /// Exclusive upper bound on `created_at`.
    pub before: Option<String>,
    /// Whether protected event types (`PROTECTED_EVENT_TYPES`) are included,
    /// excluded, or the only rows matched.
    pub protected: ProtectedEvents,
}

impl EventFilter {
    /// True when no field is set, meaning the filter selects every row.
    pub fn is_empty(&self) -> bool {
        self.event_type.is_none()
            && self.category.is_none()
            && self.severity.is_none()
            && self.subject.is_none()
            && self.after.is_none()
            && self.before.is_none()
    }

    /// A SQL fragment to append after `WHERE 1=1`, plus its binds in order.
    pub fn build(&self) -> (String, Vec<String>) {
        let mut sql = String::new();
        let mut binds: Vec<String> = Vec::new();

        if let Some(event_type) = &self.event_type {
            sql.push_str(" AND event_type = ?");
            binds.push(event_type.clone());
        }
        if let Some(category) = &self.category {
            let parts: Vec<&str> = category.split(',').collect();
            let clauses: Vec<&str> = parts.iter().map(|_| "event_type LIKE ?").collect();
            sql.push_str(&format!(" AND ({})", clauses.join(" OR ")));
            for part in parts {
                binds.push(format!("{part}.%"));
            }
        }
        if let Some(severity) = &self.severity {
            let parts: Vec<&str> = severity.split(',').collect();
            let placeholders: Vec<&str> = parts.iter().map(|_| "?").collect();
            sql.push_str(&format!(" AND severity IN ({})", placeholders.join(",")));
            for part in parts {
                binds.push(part.to_string());
            }
        }
        if let Some(subject) = &self.subject {
            sql.push_str(" AND subject LIKE ?");
            binds.push(format!("%{subject}%"));
        }
        if let Some(after) = &self.after {
            sql.push_str(" AND created_at >= ?");
            binds.push(after.clone());
        }
        if let Some(before) = &self.before {
            sql.push_str(" AND created_at < ?");
            binds.push(before.clone());
        }

        let placeholders = vec!["?"; PROTECTED_EVENT_TYPES.len()].join(",");
        match self.protected {
            ProtectedEvents::Include => {}
            ProtectedEvents::Exclude => {
                sql.push_str(&format!(" AND event_type NOT IN ({placeholders})"));
                binds.extend(PROTECTED_EVENT_TYPES.iter().map(|t| t.to_string()));
            }
            ProtectedEvents::Only => {
                sql.push_str(&format!(" AND event_type IN ({placeholders})"));
                binds.extend(PROTECTED_EVENT_TYPES.iter().map(|t| t.to_string()));
            }
        }

        (sql, binds)
    }
}

/// Normalise an RFC3339 timestamp to the `+00:00` form this codebase stores.
///
/// `created_at` is TEXT on SQLite and compared lexicographically, so a
/// `Z`-suffixed input would sort against `+00:00`-suffixed rows incorrectly.
pub fn normalize_rfc3339(s: &str) -> Result<String, String> {
    chrono::DateTime::parse_from_rfc3339(s)
        .map(|dt| dt.with_timezone(&chrono::Utc).to_rfc3339())
        .map_err(|e| format!("invalid timestamp '{s}': {e}"))
}

/// What one retention sweep did.
pub struct SweepOutcome {
    pub deleted: u64,
    pub vacuumed: bool,
}

/// Rows deleted per transaction, matching the purge job's batch size and for
/// the same reason (see `jobs::native::purge_event_logs`): one unbounded
/// `DELETE` accumulates every dirtied page in the WAL until it commits, which
/// inflates disk instead of reducing it, and holds the SQLite write lock
/// against Jetstream ingest for the whole transaction. Retention is now a
/// runtime setting rather than a boot-time constant, so an operator can point
/// this at an arbitrarily large backlog (e.g. set retention to `1` on a
/// multi-million-row instance) — batching is what keeps that safe.
pub(crate) const SWEEP_BATCH_SIZE: i64 = 5000;

/// Delete every event log row strictly older than `cutoff`, then reclaim.
#[cfg(test)]
async fn sweep_with_cutoff(
    db: &AnyPool,
    cutoff: &str,
    protected: ProtectedEvents,
    backend: DatabaseBackend,
) -> SweepOutcome {
    let deleted = delete_before(db, cutoff, protected, "", backend).await;
    let vacuumed = reclaim(db, deleted, backend).await;
    SweepOutcome { deleted, vacuumed }
}

/// Delete event log rows older than `cutoff` in batches, without reclaiming.
///
/// `cutoff` must be RFC3339 with a `+00:00` offset — the form `now_rfc3339()`
/// writes. On SQLite `created_at` is TEXT and this is a string comparison, so a
/// differently-formatted cutoff silently mis-selects rows.
async fn delete_before(
    db: &AnyPool,
    cutoff: &str,
    protected: ProtectedEvents,
    hold: &str,
    backend: DatabaseBackend,
) -> u64 {
    let filter = EventFilter {
        before: Some(cutoff.to_string()),
        protected,
        ..Default::default()
    };
    let (frag, binds) = filter.build();
    let sql = adapt_sql(
        &format!(
            "DELETE FROM happyview_event_logs WHERE id IN \
             (SELECT id FROM happyview_event_logs WHERE 1=1{frag}{hold} LIMIT ?)"
        ),
        backend,
    );

    let mut deleted: u64 = 0;
    loop {
        let mut q = crate::db::query(&sql);
        for bind in &binds {
            q = q.bind(bind);
        }
        q = q.bind(SWEEP_BATCH_SIZE);

        let affected = match q.execute(db).await {
            Ok(result) => result.rows_affected(),
            Err(e) => {
                tracing::warn!("failed to clean up event logs: {e}");
                break;
            }
        };
        deleted += affected;

        // A short batch means the selection is drained. Waiting for exactly
        // zero would spin forever on a live instance without a lower bound.
        if (affected as i64) < SWEEP_BATCH_SIZE {
            break;
        }
    }
    deleted
}

/// Incremental auto-vacuum makes reclamation possible but never automatic;
/// this is what returns the freed pages to the filesystem. Guarded on having
/// deleted something, so an idle instance does not issue a pointless pragma
/// every hour forever, and called once after a whole pass rather than once
/// per batch or sweep.
async fn reclaim(db: &AnyPool, deleted: u64, backend: DatabaseBackend) -> bool {
    if deleted == 0 || backend != DatabaseBackend::Sqlite {
        return false;
    }
    match crate::db::query("PRAGMA incremental_vacuum")
        .execute(db)
        .await
    {
        Ok(_) => true,
        Err(e) => {
            tracing::warn!(error = %e, "incremental_vacuum after retention cleanup failed");
            false
        }
    }
}

/// Excludes the protected events tied to an access grant that still exists: its
/// grant and revocation events and the reads made under it. They last as long
/// as the grant row does, which `sweep_ended_access_grants` removes once the
/// grant has been over for the retention period. Unrelated events keep their
/// own schedule.
const HOLD_STORED_GRANT_RECORDS: &str = " AND id NOT IN (\
    SELECT event_id FROM happyview_space_access_grant_events \
        WHERE grant_id IN (SELECT id FROM happyview_space_access_grants) \
    UNION SELECT event_id FROM happyview_space_access_reads \
        WHERE grant_id IN (SELECT id FROM happyview_space_access_grants))";

/// The protected retention in days. An unset or unparseable
/// `space_access_log_retention_days` follows a general retention of `0`, which
/// keeps everything, and is 365 days otherwise.
pub fn effective_protected_retention(general_days: u32, protected: Option<&str>) -> u32 {
    match protected.and_then(|v| v.trim().parse::<u32>().ok()) {
        Some(days) => days,
        None if general_days == 0 => 0,
        None => DEFAULT_PROTECTED_RETENTION_DAYS,
    }
}

/// Sweep unprotected rows older than `retention_days` and protected rows
/// older than `protected_retention_days`, then reclaim once. A value of `0`
/// skips that sweep. Protected rows tied to a grant that still exists are kept
/// regardless; if that hold can't be checked, the delete fails and nothing
/// protected is removed.
pub async fn run_retention_sweep(
    db: &AnyPool,
    retention_days: u32,
    protected_retention_days: u32,
    backend: DatabaseBackend,
) -> SweepOutcome {
    let deleted =
        delete_expired_events(db, retention_days, protected_retention_days, backend).await;
    let vacuumed = reclaim(db, deleted, backend).await;
    SweepOutcome { deleted, vacuumed }
}

/// The deletes of [`run_retention_sweep`], leaving reclamation to the caller
/// so a retention pass vacuums once across everything it swept.
async fn delete_expired_events(
    db: &AnyPool,
    retention_days: u32,
    protected_retention_days: u32,
    backend: DatabaseBackend,
) -> u64 {
    let days_ago =
        |days: u32| (chrono::Utc::now() - chrono::Duration::days(days as i64)).to_rfc3339();
    let mut deleted = 0;
    if retention_days > 0 {
        deleted += delete_before(
            db,
            &days_ago(retention_days),
            ProtectedEvents::Exclude,
            "",
            backend,
        )
        .await;
    }
    if protected_retention_days > 0 {
        deleted += delete_before(
            db,
            &days_ago(protected_retention_days),
            ProtectedEvents::Only,
            HOLD_STORED_GRANT_RECORDS,
            backend,
        )
        .await;
    }
    deleted
}

/// Delete space access grants that ended (expired or were revoked) more than
/// `retention_days` ago. Grants hold a moderator's DID and reason, so they
/// follow the same schedule as the protected events that record them. `0`
/// keeps them forever. Returns how many were deleted.
pub async fn sweep_ended_access_grants(
    db: &AnyPool,
    retention_days: u32,
    backend: DatabaseBackend,
) -> Result<u64, sqlx::Error> {
    if retention_days == 0 {
        return Ok(0);
    }
    // Grant timestamps are written with `to_rfc3339()`, so they compare as text.
    let cutoff = (chrono::Utc::now() - chrono::Duration::days(retention_days as i64)).to_rfc3339();
    // Batched like the event sweep, so a long-disabled retention catching up
    // doesn't become one huge transaction holding the write lock.
    let sql = adapt_sql(
        "DELETE FROM happyview_space_access_grants WHERE id IN \
         (SELECT id FROM happyview_space_access_grants WHERE (revoked_at IS NOT NULL AND revoked_at < ?) OR expires_at < ? LIMIT ?)",
        backend,
    );
    let mut deleted = 0;
    loop {
        let affected = crate::db::query(&sql)
            .bind(&cutoff)
            .bind(&cutoff)
            .bind(SWEEP_BATCH_SIZE)
            .execute(db)
            .await?
            .rows_affected();
        deleted += affected;
        if (affected as i64) < SWEEP_BATCH_SIZE {
            break;
        }
    }
    Ok(deleted)
}

/// Days resolved script dead letters are kept unless
/// `DEAD_LETTER_RETENTION_DAYS` says otherwise.
pub const DEFAULT_DEAD_LETTER_RETENTION_DAYS: u32 = 30;

/// Parse `DEAD_LETTER_RETENTION_DAYS`. `0` keeps resolved dead letters
/// indefinitely; anything unparseable falls back to the default.
pub fn parse_dead_letter_retention_days(raw: Option<&str>) -> u32 {
    raw.and_then(|s| s.trim().parse::<u32>().ok())
        .unwrap_or(DEFAULT_DEAD_LETTER_RETENTION_DAYS)
}

/// Delete script dead letters resolved more than `retention_days` ago, in
/// batches for the same reasons as the event log sweep. Unresolved rows are
/// never touched: they are failures nobody has dealt with yet. Each row holds
/// a script's full input payload, and one failing hook during a backfill
/// writes one per record, so resolved rows add up. Returns the rows deleted.
pub async fn sweep_resolved_dead_letters(
    db: &AnyPool,
    retention_days: u32,
    backend: DatabaseBackend,
) -> u64 {
    if retention_days == 0 {
        return 0;
    }
    // `resolved_at` is text on both backends, so `resolved_at < ?` compares
    // strings against this RFC 3339 cutoff. That orders RFC 3339 values
    // correctly. Postgres rows resolved before `resolved_at` became text
    // (20260527000001) hold `YYYY-MM-DD HH:MM:SS+00` instead, whose space
    // sorts before the cutoff's `T`, so such a row resolved on the cutoff's
    // date goes in that day's sweep: up to a day early, never late.
    let cutoff = (chrono::Utc::now() - chrono::Duration::days(retention_days as i64)).to_rfc3339();
    let sql = adapt_sql(
        "DELETE FROM happyview_dead_letter_scripts WHERE id IN \
         (SELECT id FROM happyview_dead_letter_scripts WHERE resolved_at IS NOT NULL AND resolved_at < ? LIMIT ?)",
        backend,
    );

    let mut deleted: u64 = 0;
    loop {
        let affected = match crate::db::query(&sql)
            .bind(&cutoff)
            .bind(SWEEP_BATCH_SIZE)
            .execute(db)
            .await
        {
            Ok(result) => result.rows_affected(),
            Err(e) => {
                tracing::warn!(error = %e, "failed to clean up resolved dead letters");
                break;
            }
        };
        deleted += affected;
        if (affected as i64) < SWEEP_BATCH_SIZE {
            break;
        }
    }
    deleted
}

/// Hourly retention sweep for event logs, job logs, resolved dead letters and
/// expired record and account tombstones.
pub async fn spawn_retention_cleanup(
    db: AnyPool,
    backend: DatabaseBackend,
    dead_letter_retention_days: u32,
    tombstone_retention_hours: u32,
    limits: std::sync::Arc<dyn happyview_provider::LimitsProvider>,
) {
    let interval = tokio::time::Duration::from_secs(3600);

    loop {
        tokio::time::sleep(interval).await;
        retention_pass(
            &db,
            backend,
            dead_letter_retention_days,
            tombstone_retention_hours,
            &limits.limits(),
        )
        .await;
    }
}

/// One pass of the retention sweep.
///
/// The event log retention value is re-read every pass rather than captured at
/// spawn, so an operator can change it without a restart. A value of `0`
/// therefore skips the sweep and leaves the task running — it must not
/// return, or disabling retention once would be permanent until the process
/// restarts. Job logs follow the same setting: they are the same kind of
/// operational record, and the dashboard reads both as history. Protected
/// events and ended access grants follow `space_access_log_retention_days`.
pub(crate) async fn retention_pass(
    db: &AnyPool,
    backend: DatabaseBackend,
    dead_letter_retention_days: u32,
    tombstone_retention_hours: u32,
    limits: &happyview_provider::Limits,
) {
    let dead_letters = sweep_resolved_dead_letters(db, dead_letter_retention_days, backend).await;
    if dead_letters > 0 {
        tracing::info!(count = dead_letters, "cleaned up resolved dead letters");
    }

    let tombstones = crate::tombstones::sweep(db, backend, tombstone_retention_hours).await;
    if tombstones > 0 {
        tracing::info!(count = tombstones, "cleaned up expired tombstones");
    }

    let retention_days =
        match crate::admin::settings::get_setting(db, "event_log_retention_days", backend).await {
            Some(v) => v.parse::<u32>().unwrap_or_else(|e| {
                tracing::warn!(
                    value = %v,
                    error = %e,
                    "event_log_retention_days is not a valid non-negative integer, defaulting to 30"
                );
                DEFAULT_RETENTION_DAYS
            }),
            None => DEFAULT_RETENTION_DAYS,
        };
    let protected_days = effective_protected_retention(
        retention_days,
        crate::admin::settings::get_setting(db, SPACE_ACCESS_RETENTION_SETTING, backend)
            .await
            .as_deref(),
    );
    // The host's ceiling holds event and job logs to at most its days, a
    // setting of 0 (forever) included. Protected events keep their own
    // retention, worked out above from the setting as configured.
    let retention_days = limits.cap(happyview_provider::Limit::LogRetentionDays, retention_days);

    // Ended grants go before the event sweep, so the protected pass sees the
    // hold their deletion lifts in the same tick.
    let grants = match sweep_ended_access_grants(db, protected_days, backend).await {
        Ok(count) => count,
        Err(e) => {
            tracing::warn!("failed to clean up ended space access grants: {e}");
            0
        }
    };
    if grants > 0 {
        tracing::info!(count = grants, "cleaned up ended space access grants");
    }

    let job_logs = crate::jobs::logs::sweep_older_than(db, retention_days, backend).await;
    if job_logs > 0 {
        tracing::info!(count = job_logs, "cleaned up old job logs");
    }

    let events = delete_expired_events(db, retention_days, protected_days, backend).await;
    let vacuumed = reclaim(
        db,
        dead_letters + tombstones + grants + job_logs + events,
        backend,
    )
    .await;
    if events > 0 {
        tracing::info!(count = events, vacuumed, "cleaned up old event logs");
    }
}

pub async fn log_event(db: &AnyPool, event: EventLog, backend: DatabaseBackend) {
    if let Err(e) = write_event(db, &event, backend).await {
        tracing::warn!(event_type = %event.event_type, "failed to log event: {e}");
    }
}

/// Write an event and report failure. For audit events whose absence must stop
/// the action they record; `log_event` is the best-effort form. Accepts a
/// transaction so the event can commit or roll back with the change it records.
/// Returns the new event's id.
pub async fn write_event<'e, E>(
    executor: E,
    event: &EventLog,
    backend: DatabaseBackend,
) -> Result<String, sqlx::Error>
where
    E: sqlx::Executor<'e, Database = sqlx::Any>,
{
    let severity = event.severity.to_string();
    // An event written while handling a management-ticket request records
    // the ticket too.
    let stamped = crate::auth::ticket::event_detail(&event.detail);
    let detail = stamped.as_ref().unwrap_or(&event.detail);
    let detail_str = serde_json::to_string(detail).unwrap_or_else(|_| "{}".to_string());
    let id = Uuid::new_v4().to_string();
    let created_at = now_rfc3339();

    let sql = adapt_sql(
        "INSERT INTO happyview_event_logs (id, event_type, severity, actor_did, subject, detail, created_at) VALUES (?, ?, ?, ?, ?, ?, ?)",
        backend,
    );

    crate::db::query(&sql)
        .bind(&id)
        .bind(&event.event_type)
        .bind(&severity)
        .bind(&event.actor_did)
        .bind(&event.subject)
        .bind(&detail_str)
        .bind(&created_at)
        .execute(executor)
        .await?;
    Ok(id)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn severity_display() {
        assert_eq!(Severity::Info.to_string(), "info");
        assert_eq!(Severity::Warn.to_string(), "warn");
        assert_eq!(Severity::Error.to_string(), "error");
    }

    #[test]
    fn severity_serializes_lowercase() {
        assert_eq!(serde_json::to_string(&Severity::Info).unwrap(), "\"info\"");
        assert_eq!(
            serde_json::to_string(&Severity::Error).unwrap(),
            "\"error\""
        );
    }

    #[test]
    fn event_log_construction() {
        let event = EventLog {
            event_type: "lexicon.created".to_string(),
            severity: Severity::Info,
            actor_did: Some("did:plc:test".to_string()),
            subject: Some("com.example.test".to_string()),
            detail: serde_json::json!({"revision": 1}),
        };
        assert_eq!(event.event_type, "lexicon.created");
        assert_eq!(event.severity, Severity::Info);
        assert_eq!(event.actor_did.unwrap(), "did:plc:test");
    }

    #[test]
    fn empty_filter_produces_no_clauses() {
        let (frag, binds) = EventFilter::default().build();
        assert_eq!(frag, "");
        assert!(binds.is_empty());
        assert!(EventFilter::default().is_empty());
    }

    #[test]
    fn event_type_is_an_exact_match() {
        let f = EventFilter {
            event_type: Some("record.skipped".into()),
            ..Default::default()
        };
        let (frag, binds) = f.build();
        assert_eq!(frag, " AND event_type = ?");
        assert_eq!(binds, vec!["record.skipped".to_string()]);
        assert!(!f.is_empty());
    }

    #[test]
    fn category_expands_to_prefix_matches() {
        let f = EventFilter {
            category: Some("record,script".into()),
            ..Default::default()
        };
        let (frag, binds) = f.build();
        assert_eq!(frag, " AND (event_type LIKE ? OR event_type LIKE ?)");
        assert_eq!(binds, vec!["record.%".to_string(), "script.%".to_string()]);
    }

    #[test]
    fn severity_expands_to_an_in_list() {
        let f = EventFilter {
            severity: Some("warn,error".into()),
            ..Default::default()
        };
        let (frag, binds) = f.build();
        assert_eq!(frag, " AND severity IN (?,?)");
        assert_eq!(binds, vec!["warn".to_string(), "error".to_string()]);
    }

    #[test]
    fn subject_is_a_substring_match() {
        let f = EventFilter {
            subject: Some("did:plc:abc".into()),
            ..Default::default()
        };
        let (frag, binds) = f.build();
        assert_eq!(frag, " AND subject LIKE ?");
        assert_eq!(binds, vec!["%did:plc:abc%".to_string()]);
    }

    #[test]
    fn after_is_inclusive_and_before_is_exclusive() {
        let f = EventFilter {
            after: Some("2026-07-01T00:00:00+00:00".into()),
            before: Some("2026-08-01T00:00:00+00:00".into()),
            ..Default::default()
        };
        let (frag, binds) = f.build();
        assert_eq!(frag, " AND created_at >= ? AND created_at < ?");
        assert_eq!(
            binds,
            vec![
                "2026-07-01T00:00:00+00:00".to_string(),
                "2026-08-01T00:00:00+00:00".to_string()
            ]
        );
    }

    #[test]
    fn bind_order_follows_fragment_order() {
        let f = EventFilter {
            event_type: Some("record.skipped".into()),
            severity: Some("info".into()),
            before: Some("2026-08-01T00:00:00+00:00".into()),
            ..Default::default()
        };
        let (frag, binds) = f.build();
        assert_eq!(
            frag,
            " AND event_type = ? AND severity IN (?) AND created_at < ?"
        );
        assert_eq!(
            binds,
            vec![
                "record.skipped".to_string(),
                "info".to_string(),
                "2026-08-01T00:00:00+00:00".to_string()
            ]
        );
    }

    #[test]
    fn normalize_rfc3339_rewrites_a_z_suffix_to_an_offset() {
        assert_eq!(
            normalize_rfc3339("2026-08-01T00:00:00Z").unwrap(),
            "2026-08-01T00:00:00+00:00"
        );
    }

    #[test]
    fn normalize_rfc3339_passes_through_an_offset_form() {
        assert_eq!(
            normalize_rfc3339("2026-08-01T00:00:00+00:00").unwrap(),
            "2026-08-01T00:00:00+00:00"
        );
    }

    #[test]
    fn normalize_rfc3339_rejects_garbage() {
        assert!(normalize_rfc3339("not-a-timestamp").is_err());
    }

    async fn pool_with_events() -> AnyPool {
        let pool = crate::test_support::memory_pool().await;
        crate::db::query(
            "CREATE TABLE happyview_event_logs (
                id TEXT PRIMARY KEY,
                event_type TEXT NOT NULL,
                severity TEXT NOT NULL DEFAULT 'info',
                actor_did TEXT,
                subject TEXT,
                detail TEXT NOT NULL DEFAULT '{}',
                created_at TEXT NOT NULL
            )",
        )
        .execute(&pool)
        .await
        .expect("create event_logs");
        crate::db::query(
            "CREATE TABLE happyview_space_access_grants (
                id TEXT PRIMARY KEY,
                created_at TEXT NOT NULL
            )",
        )
        .execute(&pool)
        .await
        .expect("create space_access_grants");
        for table in [
            "happyview_space_access_grant_events",
            "happyview_space_access_reads",
        ] {
            crate::db::query(&format!(
                "CREATE TABLE {table} (event_id TEXT PRIMARY KEY, grant_id TEXT NOT NULL)"
            ))
            .execute(&pool)
            .await
            .expect("create link table");
        }
        pool
    }

    async fn insert_typed(pool: &AnyPool, id: &str, event_type: &str, created_at: &str) {
        crate::db::query(
            "INSERT INTO happyview_event_logs (id, event_type, severity, detail, created_at)
             VALUES (?, ?, 'info', '{}', ?)",
        )
        .bind(id)
        .bind(event_type)
        .bind(created_at)
        .execute(pool)
        .await
        .expect("insert event");
    }

    async fn insert_at(pool: &AnyPool, id: &str, created_at: &str) {
        insert_typed(pool, id, "record.skipped", created_at).await;
    }

    async fn remaining_ids(pool: &AnyPool) -> Vec<String> {
        let rows: Vec<(String,)> =
            crate::db::query_as("SELECT id FROM happyview_event_logs ORDER BY id")
                .fetch_all(pool)
                .await
                .expect("select ids");
        rows.into_iter().map(|r| r.0).collect()
    }

    /// The regression guard for the format mismatch. The old sweep compared
    /// RFC3339 `created_at` values against SQLite's `datetime('now', …)`, whose
    /// space separator sorts before `T`, so a row written earlier on the
    /// cutoff's own calendar day was never swept.
    #[tokio::test]
    async fn sweep_deletes_rows_earlier_in_the_day_than_the_cutoff() {
        let pool = pool_with_events().await;
        insert_at(&pool, "older", "2026-07-08T08:00:00+00:00").await;
        insert_at(&pool, "boundary", "2026-07-08T16:00:00+00:00").await;
        insert_at(&pool, "newer", "2026-07-08T20:00:00+00:00").await;

        let outcome = sweep_with_cutoff(
            &pool,
            "2026-07-08T16:00:00+00:00",
            ProtectedEvents::Exclude,
            DatabaseBackend::Sqlite,
        )
        .await;

        assert_eq!(outcome.deleted, 1, "only the row before the cutoff goes");
        assert_eq!(
            remaining_ids(&pool).await,
            vec!["boundary".to_string(), "newer".to_string()],
            "the cutoff itself is exclusive, so `boundary` survives"
        );
    }

    #[tokio::test]
    async fn sweep_reports_vacuumed_only_when_it_deleted_something() {
        let pool = pool_with_events().await;
        insert_at(&pool, "old", "2026-01-01T00:00:00+00:00").await;

        let hit = sweep_with_cutoff(
            &pool,
            "2026-07-08T16:00:00+00:00",
            ProtectedEvents::Exclude,
            DatabaseBackend::Sqlite,
        )
        .await;
        assert_eq!(hit.deleted, 1);
        assert!(hit.vacuumed, "a sweep that freed pages reclaims them");

        let miss = sweep_with_cutoff(
            &pool,
            "2026-07-08T16:00:00+00:00",
            ProtectedEvents::Exclude,
            DatabaseBackend::Sqlite,
        )
        .await;
        assert_eq!(miss.deleted, 0);
        assert!(
            !miss.vacuumed,
            "an idle sweep must not issue an hourly no-op pragma"
        );
    }

    #[tokio::test]
    async fn retention_of_zero_deletes_nothing() {
        let pool = pool_with_events().await;
        insert_at(&pool, "ancient", "2020-01-01T00:00:00+00:00").await;

        let outcome = run_retention_sweep(&pool, 0, 0, DatabaseBackend::Sqlite).await;

        assert_eq!(outcome.deleted, 0);
        assert!(!outcome.vacuumed);
        assert_eq!(remaining_ids(&pool).await, vec!["ancient".to_string()]);
    }

    #[tokio::test]
    async fn retention_deletes_past_the_cutoff_and_keeps_recent_rows() {
        let pool = pool_with_events().await;
        let now = chrono::Utc::now();
        let ancient = (now - chrono::Duration::days(90)).to_rfc3339();
        let recent = (now - chrono::Duration::days(1)).to_rfc3339();
        insert_at(&pool, "ancient", &ancient).await;
        insert_at(&pool, "recent", &recent).await;

        let outcome = run_retention_sweep(&pool, 30, 0, DatabaseBackend::Sqlite).await;

        assert_eq!(outcome.deleted, 1);
        assert_eq!(remaining_ids(&pool).await, vec!["recent".to_string()]);
    }

    #[test]
    fn unset_protected_retention_follows_a_keep_everything_general_setting() {
        assert_eq!(effective_protected_retention(30, None), 365);
        assert_eq!(effective_protected_retention(0, None), 0);
        assert_eq!(effective_protected_retention(0, Some("abc")), 0);
        assert_eq!(effective_protected_retention(0, Some(" 90 ")), 90);
        assert_eq!(effective_protected_retention(30, Some("0")), 0);
    }

    #[tokio::test]
    async fn a_two_pass_sweep_reports_one_vacuum() {
        let pool = pool_with_events().await;
        let old = (chrono::Utc::now() - chrono::Duration::days(800)).to_rfc3339();
        insert_typed(&pool, "plain", "record.skipped", &old).await;
        insert_typed(&pool, "read", "space.moderator_read", &old).await;
        let outcome = run_retention_sweep(&pool, 30, 365, DatabaseBackend::Sqlite).await;
        assert_eq!(outcome.deleted, 2);
        assert!(outcome.vacuumed);
    }

    #[test]
    fn filter_modes_build_type_clauses() {
        let excl = EventFilter {
            protected: ProtectedEvents::Exclude,
            ..Default::default()
        };
        let (sql, binds) = excl.build();
        assert!(sql.contains("event_type NOT IN"));
        assert_eq!(binds.len(), PROTECTED_EVENT_TYPES.len());
        let only = EventFilter {
            protected: ProtectedEvents::Only,
            ..Default::default()
        };
        assert!(only.build().0.contains(" AND event_type IN ("));
        assert!(!EventFilter::default().build().0.contains("event_type"));
    }

    #[test]
    fn protected_names_are_detected() {
        let by_type = EventFilter {
            event_type: Some("space.moderator_read".into()),
            ..Default::default()
        };
        assert!(names_protected(&by_type));
        let by_category = EventFilter {
            category: Some("record,space".into()),
            ..Default::default()
        };
        assert!(names_protected(&by_category));
        let purge_log = EventFilter {
            category: Some("event_logs".into()),
            ..Default::default()
        };
        assert!(names_protected(&purge_log));
        let plain = EventFilter {
            category: Some("record".into()),
            severity: Some("info".into()),
            ..Default::default()
        };
        assert!(!names_protected(&plain));
    }

    #[tokio::test]
    async fn retention_keeps_protected_events_on_their_own_schedule() {
        let pool = pool_with_events().await;
        let now = chrono::Utc::now();
        let days_ago = |d: i64| (now - chrono::Duration::days(d)).to_rfc3339();
        insert_typed(&pool, "old-plain", "record.skipped", &days_ago(90)).await;
        insert_typed(&pool, "old-read", "space.moderator_read", &days_ago(90)).await;
        insert_typed(
            &pool,
            "ancient-read",
            "space.moderator_read",
            &days_ago(400),
        )
        .await;
        insert_typed(&pool, "ancient-purge", "event_logs.purged", &days_ago(400)).await;

        run_retention_sweep(&pool, 30, 365, DatabaseBackend::Sqlite).await;
        assert_eq!(remaining_ids(&pool).await, vec!["old-read".to_string()]);
    }

    #[tokio::test]
    async fn protected_retention_of_zero_keeps_them_forever() {
        let pool = pool_with_events().await;
        let ancient = (chrono::Utc::now() - chrono::Duration::days(4000)).to_rfc3339();
        insert_typed(&pool, "ancient-read", "space.moderator_read", &ancient).await;
        run_retention_sweep(&pool, 1, 0, DatabaseBackend::Sqlite).await;
        assert_eq!(remaining_ids(&pool).await, vec!["ancient-read".to_string()]);
    }

    /// A pass prunes job logs by `event_log_retention_days`, read from the
    /// settings. The setting here is shorter than the default, so a pass that
    /// skipped job logs or ignored the setting would keep the 15-day line.
    #[tokio::test]
    async fn a_pass_prunes_job_logs_by_the_event_log_retention_setting() {
        let pool = crate::test_support::migrated_memory_pool().await;
        let backend = DatabaseBackend::Sqlite;
        let insert = "INSERT INTO happyview_job_logs (id, job_id, level, message, created_at) \
                      VALUES (?, 'job-1', 'info', ?, ?)";
        for (message, age_days) in [("fifteen-days", 15), ("five-days", 5)] {
            crate::db::query(insert)
                .bind(Uuid::new_v4().to_string())
                .bind(message)
                .bind((chrono::Utc::now() - chrono::Duration::days(age_days)).to_rfc3339())
                .execute(&pool)
                .await
                .expect("seed job log");
        }
        let messages = || async {
            let (logs, _) = crate::jobs::logs::list_logs(&pool, backend, "job-1", 10, None)
                .await
                .unwrap();
            logs.into_iter().map(|l| l.message).collect::<Vec<_>>()
        };

        crate::admin::settings::put_setting(&pool, "event_log_retention_days", "0", backend)
            .await
            .unwrap();
        retention_pass(&pool, backend, 30, 24, &Default::default()).await;
        assert_eq!(
            messages().await,
            vec!["fifteen-days", "five-days"],
            "0 keeps them"
        );

        crate::admin::settings::put_setting(&pool, "event_log_retention_days", "10", backend)
            .await
            .unwrap();
        retention_pass(&pool, backend, 30, 24, &Default::default()).await;
        assert_eq!(messages().await, vec!["five-days"]);
    }

    /// HAP-227: the host's log retention ceiling holds job logs and events to
    /// its days, a setting of forever included, and leaves protected events
    /// to their own retention.
    #[tokio::test]
    async fn the_hosts_ceiling_holds_logs_to_its_days() {
        let pool = crate::test_support::migrated_memory_pool().await;
        let backend = DatabaseBackend::Sqlite;
        let days_ago = |d: i64| (chrono::Utc::now() - chrono::Duration::days(d)).to_rfc3339();
        insert_typed(&pool, "old-event", "record.created", &days_ago(5)).await;
        insert_typed(&pool, "new-event", "record.created", &days_ago(1)).await;
        insert_typed(&pool, "old-protected", "space.access_granted", &days_ago(5)).await;
        crate::db::query(
            "INSERT INTO happyview_job_logs (id, job_id, level, message, created_at) \
             VALUES ('log', 'job-1', 'info', 'five-days', ?)",
        )
        .bind(days_ago(5))
        .execute(&pool)
        .await
        .unwrap();
        let ceiling = happyview_provider::Limits {
            log_retention_days: Some(happyview_provider::Cap {
                max: 3,
                wording: Default::default(),
            }),
            ..Default::default()
        };
        crate::admin::settings::put_setting(&pool, "event_log_retention_days", "0", backend)
            .await
            .unwrap();

        retention_pass(&pool, backend, 30, 24, &ceiling).await;

        let ids: Vec<(String,)> =
            crate::db::query_as("SELECT id FROM happyview_event_logs ORDER BY id")
                .fetch_all(&pool)
                .await
                .unwrap();
        let ids: Vec<&str> = ids.iter().map(|(id,)| id.as_str()).collect();
        assert_eq!(ids, ["new-event", "old-protected"]);
        let (logs,): (i64,) = crate::db::query_as("SELECT COUNT(*) FROM happyview_job_logs")
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(logs, 0);
    }

    /// A grant that ended past the protected retention goes in the same pass
    /// as the events it held back, rather than one pass later.
    #[tokio::test]
    async fn a_pass_sweeps_ended_grants_before_the_events_they_hold() {
        let pool = crate::test_support::migrated_memory_pool().await;
        let backend = DatabaseBackend::Sqlite;
        let days_ago = |d: i64| (chrono::Utc::now() - chrono::Duration::days(d)).to_rfc3339();
        crate::db::query(
            "INSERT INTO happyview_space_access_grants \
             (id, user_id, user_did, scope, target, reason, created_at, expires_at) \
             VALUES ('ended', 'u', 'did:plc:u', 'account', 'did:plc:t', 'r', ?, ?)",
        )
        .bind(days_ago(800))
        .bind(days_ago(400))
        .execute(&pool)
        .await
        .unwrap();
        insert_typed(&pool, "granted", "space.access_granted", &days_ago(800)).await;
        crate::db::query(
            "INSERT INTO happyview_space_access_grant_events (event_id, grant_id) \
             VALUES ('granted', 'ended')",
        )
        .execute(&pool)
        .await
        .unwrap();

        retention_pass(&pool, backend, 30, 24, &Default::default()).await;

        let grants: (i64,) =
            crate::db::query_as("SELECT COUNT(*) FROM happyview_space_access_grants")
                .fetch_one(&pool)
                .await
                .unwrap();
        assert_eq!(grants.0, 0, "the grant ended past the protected retention");
        assert!(remaining_ids(&pool).await.is_empty());
    }

    #[test]
    fn dead_letter_retention_defaults_to_thirty_days() {
        assert_eq!(parse_dead_letter_retention_days(None), 30);
        assert_eq!(parse_dead_letter_retention_days(Some("banana")), 30);
        assert_eq!(parse_dead_letter_retention_days(Some("7")), 7);
        assert_eq!(
            parse_dead_letter_retention_days(Some("0")),
            0,
            "0 keeps them"
        );
    }

    /// Only rows resolved before the cutoff go. Recently resolved rows stay,
    /// and unresolved rows stay however old, because they are work nobody has
    /// looked at yet.
    #[tokio::test]
    async fn the_sweep_deletes_only_dead_letters_resolved_past_retention() {
        for (pool, backend) in crate::test_support::test_pools().await {
            let marker = format!("dl-sweep-{}", Uuid::new_v4());
            let old = (chrono::Utc::now() - chrono::Duration::days(40)).to_rfc3339();
            let recent = (chrono::Utc::now() - chrono::Duration::days(5)).to_rfc3339();
            let insert = adapt_sql(
                "INSERT INTO happyview_dead_letter_scripts (script_ref, host_kind, host_id, payload, error, created_at, resolved_at) \
                 VALUES (?, 'record', ?, '{}', 'boom', ?, ?)",
                backend,
            );
            for (host_id, resolved_at) in [
                ("resolved-old", Some(old.as_str())),
                ("resolved-recent", Some(recent.as_str())),
                ("unresolved-old", None),
            ] {
                crate::db::query(&insert)
                    .bind(&marker)
                    .bind(host_id)
                    .bind(&old)
                    .bind(resolved_at)
                    .execute(&pool)
                    .await
                    .expect("seed dead letter");
            }

            assert_eq!(
                sweep_resolved_dead_letters(&pool, 0, backend).await,
                0,
                "0 disables the sweep"
            );
            assert!(sweep_resolved_dead_letters(&pool, 30, backend).await >= 1);

            let left: Vec<(String,)> = crate::db::query_as(&adapt_sql(
                "SELECT host_id FROM happyview_dead_letter_scripts WHERE script_ref = ? ORDER BY host_id",
                backend,
            ))
            .bind(&marker)
            .fetch_all(&pool)
            .await
            .expect("remaining rows");
            assert_eq!(
                left,
                vec![
                    ("resolved-recent".to_string(),),
                    ("unresolved-old".to_string(),)
                ],
                "{backend:?}"
            );

            crate::db::query(&adapt_sql(
                "DELETE FROM happyview_dead_letter_scripts WHERE script_ref = ?",
                backend,
            ))
            .bind(&marker)
            .execute(&pool)
            .await
            .expect("clean up");
        }
    }
}
