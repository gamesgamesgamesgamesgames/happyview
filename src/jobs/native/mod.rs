//! Built-in job types implemented in Rust rather than Lua.
//!
//! The `happyview.` prefix is **reserved**, and that reservation is an
//! authorization boundary rather than a naming convention: a native job runs
//! privileged Rust with no script mediating its input, so if a Lua script could
//! enqueue `happyview.delete-collection` it would bypass the
//! `records:delete-collection` permission check that the admin endpoint
//! performs. Only internal Rust callers may enqueue these.

pub mod delete_collection;
pub mod migrate_space_repo;
pub mod purge_event_logs;
pub mod reconcile_collection;
pub mod reseal;

use crate::AppState;

use super::Job;

/// Job types beginning with this prefix may only be enqueued by internal Rust
/// callers, and may not be used as script trigger ids.
pub const RESERVED_PREFIX: &str = "happyview.";

/// Every implemented native job type.
const NATIVE_TYPES: &[&str] = &[
    "happyview.delete-collection",
    "happyview.purge-event-logs",
    migrate_space_repo::JOB_TYPE,
    reconcile_collection::JOB_TYPE,
    reseal::JOB_TYPE,
    crate::spaces::handoff::job::JOB_TYPE,
    crate::xrpc_cache::refresh::JOB_TYPE,
];

/// Whether a job type is reserved. Reserved-but-unimplemented types are still
/// refused, so adding a handler later can never be shadowed by a user script
/// created in the meantime.
pub fn is_reserved(job_type: &str) -> bool {
    job_type.starts_with(RESERVED_PREFIX)
}

/// Whether a job type has a native handler.
pub fn is_native(job_type: &str) -> bool {
    NATIVE_TYPES.contains(&job_type)
}

/// What a native handler produced.
#[derive(Debug)]
pub enum NativeOutcome {
    Completed(serde_json::Value),
    Failed(String),
    /// Not finished, and to run again no earlier than `not_before_ms`
    /// (epoch milliseconds): the job goes back to pending, `result` kept as
    /// its progress. For a host that asked to be left alone for a while.
    RetryAt {
        not_before_ms: i64,
        result: serde_json::Value,
    },
}

/// Dispatch to the handler for this job type.
pub async fn execute(state: &AppState, job: &Job) -> NativeOutcome {
    match job.job_type.as_str() {
        "happyview.delete-collection" => delete_collection::run(state, job).await,
        "happyview.purge-event-logs" => purge_event_logs::run(state, job).await,
        migrate_space_repo::JOB_TYPE => migrate_space_repo::run(state, job).await,
        reconcile_collection::JOB_TYPE => reconcile_collection::run(state, job).await,
        reseal::JOB_TYPE => reseal::run(state, job).await,
        crate::spaces::handoff::job::JOB_TYPE => crate::spaces::handoff::job::run(state, job).await,
        crate::xrpc_cache::refresh::JOB_TYPE => crate::xrpc_cache::refresh::run(state, job).await,
        other => NativeOutcome::Failed(format!("no native handler for job type '{other}'")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reconciling_a_collection_is_native_and_reserved() {
        assert!(is_native(reconcile_collection::JOB_TYPE));
        assert!(is_reserved(reconcile_collection::JOB_TYPE));
    }

    #[test]
    fn happyview_prefix_is_reserved() {
        assert!(is_reserved("happyview.delete-collection"));
        assert!(is_reserved("happyview.anything"));
    }

    #[test]
    fn user_job_types_are_not_reserved() {
        assert!(!is_reserved("pet.trezy.reset-account"));
        assert!(!is_reserved("happyviewish.thing"));
        assert!(!is_reserved("my.happyview.thing"));
    }

    #[test]
    fn only_known_reserved_types_are_native() {
        assert!(is_native("happyview.delete-collection"));
        // Reserved but unimplemented: still refused to callers, but not dispatched.
        assert!(!is_native("happyview.not-a-real-job"));
        assert!(!is_native("pet.trezy.reset-account"));
    }

    #[test]
    fn the_migration_job_is_native_and_reserved() {
        // Both lists must agree: missing from NATIVE_TYPES and the job is
        // refused at enqueue; missing from `execute` and it is accepted then
        // never dispatched.
        assert!(is_native(migrate_space_repo::JOB_TYPE));
        assert!(is_reserved(migrate_space_repo::JOB_TYPE));
    }

    #[test]
    fn purge_event_logs_is_native_and_reserved() {
        assert!(is_native("happyview.purge-event-logs"));
        assert!(is_reserved("happyview.purge-event-logs"));
    }
}
