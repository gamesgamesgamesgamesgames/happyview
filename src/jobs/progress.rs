//! Every job's progress in one shape, for the job list to chart: how far it
//! has got, in what unit, at what stage, how fast and how long is left.
//!
//! A job's own progress is free-form JSON, written by whatever runs it, and
//! stays as it is under `progress`. Each native job's form is read here into
//! a [`ProgressSummary`]; a script job's is read by the shared field names
//! (`processed`, `total`, `total_is_estimate`, `unit`, `stage`,
//! `records_seen`, `records_written`) when it uses them.

use serde::Serialize;
use serde_json::Value;

use happyview_provider::JobHookStats;

/// A job's progress in the shape every job shares. A field is `None` when
/// the job doesn't report it.
#[derive(Clone, Debug, Default, PartialEq, Serialize)]
pub struct ProgressSummary {
    /// How many `unit`s are done.
    pub processed: Option<i64>,
    /// How many `unit`s there are, when the job knows.
    pub total: Option<i64>,
    /// Whether `total` is an estimate, so `processed` can end above or
    /// below it. False unless the job says so.
    pub total_is_estimate: bool,
    /// What `processed` and `total` count, such as `repos` or `records`.
    pub unit: Option<String>,
    /// What the job is doing now.
    pub stage: Option<String>,
    /// Records the job has handled, whether or not they changed anything.
    pub records_seen: Option<u64>,
    /// Records whose write changed what was stored: new, or different. A
    /// backfill of a collection already held sees many and writes few.
    pub records_written: Option<u64>,
    /// `unit`s per second, over about the last 30 seconds.
    pub rate_per_s: Option<f64>,
    /// Seconds left at that rate, when there is a total.
    pub eta_s: Option<f64>,
}

impl ProgressSummary {
    fn is_empty(&self) -> bool {
        self == &Self::default()
    }

    /// Fill the rate, the ETA and the record counts from the job's live
    /// stats, where the progress itself didn't say.
    pub fn with_stats(mut self, stats: Option<&JobHookStats>) -> Self {
        if let Some(stats) = stats {
            self.rate_per_s = self.rate_per_s.or(stats.progress_rate_per_s);
            self.eta_s = self.eta_s.or(stats.eta_s);
            if stats.done > 0 {
                self.records_seen = self.records_seen.or(Some(stats.done));
                self.records_written = self.records_written.or(stats.written);
            }
        }
        self
    }
}

/// A whole number at `key`. A script's numbers may arrive as floats (Lua
/// has one number type), so `3.0` reads as 3.
fn int(raw: &Value, key: &str) -> Option<i64> {
    let value = raw.get(key)?;
    value.as_i64().or_else(|| {
        value
            .as_f64()
            .filter(|f| f.is_finite())
            .map(|f| f.trunc() as i64)
    })
}

fn flag(raw: &Value, key: &str) -> bool {
    raw.get(key).and_then(Value::as_bool).unwrap_or(false)
}

fn text(raw: &Value, key: &str) -> Option<String> {
    raw.get(key).and_then(Value::as_str).map(str::to_string)
}

/// The `(processed, total)` a job of `job_type` reports in `raw`, as its
/// summary reads them: what feeds the job's rate and ETA.
pub fn counts(job_type: &str, raw: &Value) -> Option<(i64, Option<i64>)> {
    let summary = summarize(job_type, raw)?;
    Some((summary.processed?, summary.total))
}

/// `raw`, the progress a job of `job_type` wrote, as a summary; `None` when
/// it reports nothing the summary has a place for.
pub fn summarize(job_type: &str, raw: &Value) -> Option<ProgressSummary> {
    let stopped = text(raw, "stopped");
    let summary = match job_type {
        "happyview.delete-collection" | "happyview.purge-event-logs" => ProgressSummary {
            processed: int(raw, "deleted"),
            total: int(raw, "total"),
            unit: Some(
                if job_type == "happyview.purge-event-logs" {
                    "events"
                } else {
                    "records"
                }
                .to_string(),
            ),
            stage: Some(stopped.unwrap_or_else(|| "deleting".to_string())),
            ..Default::default()
        },
        "happyview.migrate-space-repo" => ProgressSummary {
            processed: int(raw, "records_written"),
            total: int(raw, "records_total"),
            unit: Some("records".to_string()),
            stage: Some(
                if raw.get("rate_limited_for_secs").is_some() {
                    "waiting_for_rate_limit"
                } else {
                    "copying_records"
                }
                .to_string(),
            ),
            records_written: int(raw, "records_written").map(|n| n.max(0) as u64),
            ..Default::default()
        },
        "happyview.reconcile-collection" => ProgressSummary {
            processed: int(raw, "dids_done"),
            total: int(raw, "dids_total"),
            unit: Some("accounts".to_string()),
            stage: Some(
                raw["report"]["stopped"]
                    .as_str()
                    .map(str::to_string)
                    .or(stopped)
                    .unwrap_or_else(|| "checking_accounts".to_string()),
            ),
            ..Default::default()
        },
        // Its `records` is the job's stored total, written only as a run
        // ends, so the live counts come from its stats instead
        // ([`backfill_summary`]).
        "happyview.backfill" => ProgressSummary {
            processed: int(raw, "processed"),
            total: int(raw, "total"),
            total_is_estimate: flag(raw, "total_is_estimate"),
            unit: text(raw, "unit"),
            stage: text(raw, "stage"),
            ..Default::default()
        },
        _ => ProgressSummary {
            processed: int(raw, "processed"),
            total: int(raw, "total"),
            total_is_estimate: flag(raw, "total_is_estimate"),
            unit: text(raw, "unit"),
            stage: text(raw, "stage"),
            records_seen: int(raw, "records_seen").map(|n| n.max(0) as u64),
            records_written: int(raw, "records_written")
                .or_else(|| int(raw, "records"))
                .map(|n| n.max(0) as u64),
            ..Default::default()
        },
    };
    (!summary.is_empty()).then_some(summary)
}

/// A backfill's summary: its progress, its live stats, and its stored
/// record total only when there are no stats. A backfill created before
/// stages were set from the start reads `pending` while it works; once it has
/// processed repos it is scanning them. An executor that counts something
/// else names its own stages.
pub fn backfill_summary(
    status: &str,
    raw: &Value,
    stats: Option<&JobHookStats>,
) -> Option<ProgressSummary> {
    let mut summary = summarize("happyview.backfill", raw)?.with_stats(stats);
    if summary.records_written.is_none() {
        summary.records_written = int(raw, "records").map(|n| n.max(0) as u64);
    }
    if status == "running"
        && summary.stage.as_deref() == Some("pending")
        && summary.unit.as_deref() == Some("repos")
        && summary.processed.is_some_and(|n| n > 0)
    {
        summary.stage = Some("scanning_repos".to_string());
    }
    Some(summary)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn each_native_job_reads_into_the_shared_shape() {
        let deleting = summarize(
            "happyview.delete-collection",
            &json!({ "deleted": 400, "total": 1000 }),
        )
        .unwrap();
        assert_eq!(
            (
                deleting.processed,
                deleting.total,
                deleting.unit.as_deref(),
                deleting.stage.as_deref()
            ),
            (Some(400), Some(1000), Some("records"), Some("deleting"))
        );

        let stopped = summarize(
            "happyview.purge-event-logs",
            &json!({ "deleted": 10, "total": 20, "stopped": "paused" }),
        )
        .unwrap();
        assert_eq!(
            (stopped.unit.as_deref(), stopped.stage.as_deref()),
            (Some("events"), Some("paused"))
        );

        let waiting = summarize(
            "happyview.migrate-space-repo",
            &json!({ "records_written": 5, "records_total": 9, "rate_limited_for_secs": 30 }),
        )
        .unwrap();
        assert_eq!(
            (
                waiting.processed,
                waiting.records_written,
                waiting.stage.as_deref()
            ),
            (Some(5), Some(5), Some("waiting_for_rate_limit"))
        );

        let stopped_reconcile = summarize(
            "happyview.reconcile-collection",
            &json!({ "dids_done": 3, "dids_total": 8, "report": { "stopped": "paused" } }),
        )
        .unwrap();
        assert_eq!(stopped_reconcile.stage.as_deref(), Some("paused"));

        let checking = summarize(
            "happyview.reconcile-collection",
            &json!({ "dids_done": 3, "dids_total": 8, "missing": 1, "deleted": 0 }),
        )
        .unwrap();
        assert_eq!(
            (checking.processed, checking.total, checking.unit.as_deref()),
            (Some(3), Some(8), Some("accounts"))
        );
    }

    #[test]
    fn a_script_job_reports_by_the_shared_names_or_not_at_all() {
        let named = summarize(
            "com.example.sync",
            &json!({ "processed": 2, "total": 4, "unit": "pages", "stage": "fetching" }),
        )
        .unwrap();
        assert_eq!(named.unit.as_deref(), Some("pages"));
        assert_eq!(
            summarize("com.example.sync", &json!({ "anything": true })),
            None
        );
        assert_eq!(
            summarize("happyview.reseal", &json!({ "stores": [] })),
            None
        );
    }

    #[test]
    fn live_stats_fill_the_rate_eta_and_record_counts() {
        let stats = JobHookStats {
            done: 120,
            written: Some(0),
            eta_s: Some(30.0),
            progress_rate_per_s: Some(4.5),
            ..Default::default()
        };
        let summary = summarize(
            "com.example.sync",
            &json!({ "processed": 10, "total": 145 }),
        )
        .unwrap()
        .with_stats(Some(&stats));
        assert_eq!(summary.rate_per_s, Some(4.5));
        assert_eq!(summary.eta_s, Some(30.0));
        assert_eq!(
            (summary.records_seen, summary.records_written),
            (Some(120), Some(0))
        );
    }

    #[test]
    fn a_backfill_of_a_collection_already_held_reads_as_scanning_not_failing() {
        let raw = json!({ "processed": 4_100_000, "total": 6_400_000, "unit": "repos", "stage": "pending", "records": 0 });
        let stats = JobHookStats {
            done: 900_000,
            written: Some(0),
            ..Default::default()
        };
        let summary = backfill_summary("running", &raw, Some(&stats)).unwrap();
        assert_eq!(summary.stage.as_deref(), Some("scanning_repos"));
        assert_eq!(
            (summary.records_seen, summary.records_written),
            (Some(900_000), Some(0))
        );

        // Stats from before the written count can't say; the stored total
        // stands in, as it does with no stats at all.
        let old = JobHookStats {
            done: 50,
            written: None,
            ..Default::default()
        };
        let from_old = backfill_summary(
            "completed",
            &json!({ "stage": "completed", "records": 7 }),
            Some(&old),
        )
        .unwrap();
        assert_eq!(
            (from_old.records_seen, from_old.records_written),
            (Some(50), Some(7))
        );

        // Without live stats, the stored total stands in.
        let finished = backfill_summary(
            "completed",
            &json!({ "stage": "completed", "records": 12 }),
            None,
        )
        .unwrap();
        assert_eq!(finished.records_written, Some(12));
        assert_eq!(finished.stage.as_deref(), Some("completed"));
    }

    #[test]
    fn a_total_is_exact_unless_the_job_says_it_is_an_estimate() {
        let exact = summarize(
            "happyview.backfill",
            &json!({ "processed": 3, "total": 5, "unit": "repos" }),
        )
        .unwrap();
        assert!(!exact.total_is_estimate);
        let estimated = backfill_summary(
            "completed",
            &json!({ "processed": 10_250, "total": 10_000, "unit": "records", "total_is_estimate": true, "stage": "completed" }),
            None,
        )
        .unwrap();
        assert!(estimated.total_is_estimate);
        assert_eq!(estimated.unit.as_deref(), Some("records"));
        let script = summarize(
            "com.example.sync",
            &json!({ "processed": 2, "total": 4, "total_is_estimate": true }),
        )
        .unwrap();
        assert!(script.total_is_estimate);
        // A summary carries the flag even when false, so readers needn't
        // guess at a missing key.
        assert_eq!(
            serde_json::to_value(&exact).unwrap()["total_is_estimate"],
            json!(false)
        );
    }

    #[test]
    fn a_pending_executor_counting_records_keeps_its_own_stage() {
        let raw = json!({ "processed": 50, "total": 90, "unit": "records", "stage": "pending" });
        let summary = backfill_summary("running", &raw, None).unwrap();
        assert_eq!(summary.stage.as_deref(), Some("pending"));
    }

    #[test]
    fn counts_are_read_the_way_the_summary_reads_them() {
        assert_eq!(
            counts(
                "happyview.delete-collection",
                &json!({ "deleted": 3, "total": 9 })
            ),
            Some((3, Some(9)))
        );
        // A reconcile counts accounts, not the records it deleted, as it
        // writes them.
        assert_eq!(
            counts(
                "happyview.reconcile-collection",
                &json!({ "dids_done": 3, "dids_total": 8, "missing": 1, "deleted": 40 })
            ),
            Some((3, Some(8)))
        );
        assert_eq!(counts("happyview.reseal", &json!({ "stores": [] })), None);
        // A Lua script's whole numbers arrive as floats.
        assert_eq!(
            counts(
                "com.example.sync",
                &json!({ "processed": 3.0, "total": 10.0 })
            ),
            Some((3, Some(10)))
        );
    }
}
