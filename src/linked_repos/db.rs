use std::collections::HashMap;

use sqlx::Row;
use uuid::Uuid;

use crate::AppState;
use crate::db::{adapt_sql, now_rfc3339};
use crate::error::AppError;

use super::types::{LinkedRepo, STATUS_ACTIVE, STATUS_NEEDS_REAUTH, STATUS_PENDING};

const COLUMNS: &str = "id, did, handle, reason, scopes, status, last_error, \
                       last_refreshed_at, authorized_at, created_by, created_at";

fn row_to_grant(row: &sqlx::any::AnyRow) -> LinkedRepo {
    LinkedRepo {
        id: row.get("id"),
        did: row.get("did"),
        handle: row.get("handle"),
        reason: row.get("reason"),
        scopes: row.get("scopes"),
        status: row.get("status"),
        last_error: row.get("last_error"),
        last_refreshed_at: row.get("last_refreshed_at"),
        authorized_at: row.get("authorized_at"),
        created_by: row.get("created_by"),
        created_at: row.get("created_at"),
    }
}

pub async fn create(
    state: &AppState,
    did: Option<&str>,
    handle: Option<&str>,
    reason: Option<&str>,
    scopes: &str,
    created_by: &str,
) -> Result<LinkedRepo, AppError> {
    let id = Uuid::new_v4().to_string();
    let now = now_rfc3339();

    let sql = adapt_sql(
        "INSERT INTO happyview_linked_repos \
         (id, did, handle, reason, scopes, status, created_by, created_at) \
         VALUES (?, ?, ?, ?, ?, ?, ?, ?)",
        state.db_backend,
    );

    crate::db::query(&sql)
        .bind(&id)
        .bind(did)
        .bind(handle)
        .bind(reason)
        .bind(scopes)
        .bind(STATUS_PENDING)
        .bind(created_by)
        .bind(&now)
        .execute(&state.db)
        .await
        .map_err(|e| AppError::Internal(format!("failed to create linked repo: {e}")))?;

    get(state, &id)
        .await?
        .ok_or_else(|| AppError::Internal("linked repo vanished after insert".into()))
}

pub async fn list(state: &AppState) -> Result<Vec<LinkedRepo>, AppError> {
    let sql = adapt_sql(
        &format!("SELECT {COLUMNS} FROM happyview_linked_repos ORDER BY created_at DESC, id DESC"),
        state.db_backend,
    );
    let rows = crate::db::query(&sql)
        .fetch_all(&state.db)
        .await
        .map_err(|e| AppError::Internal(format!("failed to list linked repos: {e}")))?;
    Ok(rows.iter().map(row_to_grant).collect())
}

/// The scope each linked repo's PDS granted, keyed by DID. Read straight from
/// the stored session so judging a grant needs no session restore and no
/// network; a row whose session does not parse, or carries no scope, is
/// absent, which callers read as "not known".
pub async fn granted_scopes(state: &AppState) -> Result<HashMap<String, String>, AppError> {
    let sql = adapt_sql(
        "SELECT did, session_data, CAST(encrypted AS BIGINT) FROM happyview_linked_repo_sessions",
        state.db_backend,
    );
    let keys = state.config.keyring();
    let rows: Vec<(String, String, i64)> = crate::db::query_as(&sql)
        .fetch_all(&state.db)
        .await
        .map_err(|e| AppError::Internal(format!("failed to read linked sessions: {e}")))?;
    Ok(rows
        .into_iter()
        .filter_map(|(did, data, encrypted)| {
            let data = crate::plugin::encryption::open(keys.as_ref(), &data, encrypted != 0)?;
            Some((did, session_scope(&data)?))
        })
        .collect())
}

/// The scope the authorization server granted, from a stored atrium session.
pub(crate) fn session_scope(session_data: &str) -> Option<String> {
    let session: serde_json::Value = serde_json::from_str(session_data).ok()?;
    session
        .get("token_set")?
        .get("scope")?
        .as_str()
        .map(str::to_string)
}

pub async fn get(state: &AppState, id: &str) -> Result<Option<LinkedRepo>, AppError> {
    let sql = adapt_sql(
        &format!("SELECT {COLUMNS} FROM happyview_linked_repos WHERE id = ?"),
        state.db_backend,
    );
    let row = crate::db::query(&sql)
        .bind(id)
        .fetch_optional(&state.db)
        .await
        .map_err(|e| AppError::Internal(format!("failed to load linked repo: {e}")))?;
    Ok(row.as_ref().map(row_to_grant))
}

pub async fn get_by_did(state: &AppState, did: &str) -> Result<Option<LinkedRepo>, AppError> {
    let sql = adapt_sql(
        &format!("SELECT {COLUMNS} FROM happyview_linked_repos WHERE did = ?"),
        state.db_backend,
    );
    let row = crate::db::query(&sql)
        .bind(did)
        .fetch_optional(&state.db)
        .await
        .map_err(|e| AppError::Internal(format!("failed to load linked repo by did: {e}")))?;
    Ok(row.as_ref().map(row_to_grant))
}

pub async fn delete(state: &AppState, id: &str) -> Result<bool, AppError> {
    let Some(grant) = get(state, id).await? else {
        return Ok(false);
    };

    let mut tx = state
        .db
        .begin()
        .await
        .map_err(|e| AppError::Internal(format!("failed to begin transaction: {e}")))?;

    if let Some(ref did) = grant.did {
        let sql = adapt_sql(
            "DELETE FROM happyview_linked_repo_sessions WHERE did = ?",
            state.db_backend,
        );
        crate::db::query(&sql)
            .bind(did)
            .execute(&mut *tx)
            .await
            .map_err(|e| AppError::Internal(format!("failed to delete linked session: {e}")))?;
    }

    let state_sql = adapt_sql(
        "DELETE FROM happyview_linked_repo_auth_state \
         WHERE grant_id = ? AND token_hash IS NOT NULL",
        state.db_backend,
    );
    crate::db::query(&state_sql)
        .bind(id)
        .execute(&mut *tx)
        .await
        .map_err(|e| AppError::Internal(format!("failed to delete linked auth state: {e}")))?;

    let sql = adapt_sql(
        "DELETE FROM happyview_linked_repos WHERE id = ?",
        state.db_backend,
    );
    let result = crate::db::query(&sql)
        .bind(id)
        .execute(&mut *tx)
        .await
        .map_err(|e| AppError::Internal(format!("failed to delete linked repo: {e}")))?;

    tx.commit()
        .await
        .map_err(|e| AppError::Internal(format!("failed to commit transaction: {e}")))?;

    Ok(result.rows_affected() > 0)
}

pub async fn bind_did(
    state: &AppState,
    id: &str,
    did: &str,
    handle: Option<&str>,
) -> Result<(), AppError> {
    let now = now_rfc3339();
    let sql = adapt_sql(
        "UPDATE happyview_linked_repos \
         SET did = ?, handle = COALESCE(?, handle), status = ?, \
             authorized_at = ?, last_refreshed_at = ?, last_error = NULL \
         WHERE id = ?",
        state.db_backend,
    );
    crate::db::query(&sql)
        .bind(did)
        .bind(handle)
        .bind(STATUS_ACTIVE)
        .bind(&now)
        .bind(&now)
        .bind(id)
        .execute(&state.db)
        .await
        .map_err(|e| AppError::Internal(format!("failed to bind linked repo did: {e}")))?;
    Ok(())
}

/// Flag a grant as needing reauthorization. The first time a grant is
/// flagged, an error event goes to the event log, so an operator sees it
/// before the writes that depend on the grant start failing.
pub async fn mark_needs_reauth(state: &AppState, id: &str, error: &str) -> Result<(), AppError> {
    // Read before flagging, so a failed read can't leave a grant flagged with
    // no event.
    let did = get(state, id).await?.and_then(|grant| grant.did);
    let sql = adapt_sql(
        "UPDATE happyview_linked_repos SET status = ?, last_error = ? WHERE id = ? AND status <> ?",
        state.db_backend,
    );
    let flagged = crate::db::query(&sql)
        .bind(STATUS_NEEDS_REAUTH)
        .bind(error)
        .bind(id)
        .bind(STATUS_NEEDS_REAUTH)
        .execute(&state.db)
        .await
        .map_err(|e| AppError::Internal(format!("failed to mark needs_reauth: {e}")))?
        .rows_affected()
        > 0;

    if !flagged {
        // Already flagged: keep the newest error, and don't log it again.
        return record_error(state, id, error).await;
    }

    crate::event_log::log_event(
        &state.db,
        crate::event_log::EventLog {
            event_type: "linked_repo.needs_reauth".to_string(),
            severity: crate::event_log::Severity::Error,
            actor_did: None,
            subject: did,
            detail: serde_json::json!({
                "linked_repo_id": id,
                "error": error,
            }),
        },
        state.db_backend,
    )
    .await;
    Ok(())
}

/// Record a failure that leaves the grant active, such as an outage at its
/// authorization server.
pub async fn record_error(state: &AppState, id: &str, error: &str) -> Result<(), AppError> {
    let sql = adapt_sql(
        "UPDATE happyview_linked_repos SET last_error = ? WHERE id = ?",
        state.db_backend,
    );
    crate::db::query(&sql)
        .bind(error)
        .bind(id)
        .execute(&state.db)
        .await
        .map_err(|e| AppError::Internal(format!("failed to record linked repo error: {e}")))?;
    Ok(())
}

pub async fn touch_refreshed(state: &AppState, id: &str) -> Result<(), AppError> {
    let sql = adapt_sql(
        "UPDATE happyview_linked_repos SET last_refreshed_at = ?, last_error = NULL WHERE id = ?",
        state.db_backend,
    );
    crate::db::query(&sql)
        .bind(now_rfc3339())
        .bind(id)
        .execute(&state.db)
        .await
        .map_err(|e| AppError::Internal(format!("failed to touch linked repo: {e}")))?;
    Ok(())
}

pub async fn all_scopes(state: &AppState) -> Result<Vec<String>, AppError> {
    let sql = adapt_sql(
        "SELECT scopes FROM happyview_linked_repos",
        state.db_backend,
    );
    let rows: Vec<(String,)> = crate::db::query_as(&sql)
        .fetch_all(&state.db)
        .await
        .map_err(|e| AppError::Internal(format!("failed to load linked repo scopes: {e}")))?;
    Ok(rows.into_iter().map(|(s,)| s).collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    async fn needs_reauth_events(state: &AppState, id: &str) -> Vec<(String, String)> {
        crate::db::query_as(&adapt_sql(
            "SELECT severity, detail FROM happyview_event_logs \
             WHERE event_type = 'linked_repo.needs_reauth' AND detail LIKE ?",
            state.db_backend,
        ))
        .bind(format!("%{id}%"))
        .fetch_all(&state.db)
        .await
        .unwrap()
    }

    /// A grant that starts needing reauthorization logs one error event, and
    /// flagging it again only updates its error.
    #[tokio::test]
    async fn flagging_a_grant_logs_one_error_event() {
        for (pool, backend) in crate::test_support::test_pools().await {
            let state = crate::test_support::test_state_with_pool_on(pool, backend);
            let grant = create(&state, None, None, None, "atproto", "did:plc:admin")
                .await
                .unwrap();
            bind_did(&state, &grant.id, "did:plc:linkedreauth", None)
                .await
                .unwrap();

            mark_needs_reauth(&state, &grant.id, "invalid_grant")
                .await
                .unwrap();
            mark_needs_reauth(&state, &grant.id, "invalid_grant again")
                .await
                .unwrap();

            let events = needs_reauth_events(&state, &grant.id).await;
            assert_eq!(events.len(), 1, "{backend:?}: {events:?}");
            assert_eq!(events[0].0, "error", "{backend:?}");
            assert!(events[0].1.contains("invalid_grant"), "{backend:?}");

            let grant = get(&state, &grant.id).await.unwrap().unwrap();
            assert_eq!(grant.status, STATUS_NEEDS_REAUTH, "{backend:?}");
            assert_eq!(
                grant.last_error.as_deref(),
                Some("invalid_grant again"),
                "{backend:?}"
            );

            // Authorized again, then refused again: a new event.
            bind_did(&state, &grant.id, "did:plc:linkedreauth", None)
                .await
                .unwrap();
            mark_needs_reauth(&state, &grant.id, "revoked")
                .await
                .unwrap();
            assert_eq!(
                needs_reauth_events(&state, &grant.id).await.len(),
                2,
                "{backend:?}"
            );
        }
    }
}
