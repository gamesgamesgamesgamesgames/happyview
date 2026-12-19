//! Admin surface for dead-lettered events.
//!
//! Two tables back this:
//!
//! - **`dead_letter_hooks`** (legacy) — written by the pre-trigger-keyed
//!   indexer when a hook script exhausted retries. Columns are
//!   per-event-field (lexicon_id, uri, did, collection, rkey, action,
//!   record). UUID / TEXT primary keys.
//! - **`dead_letter_scripts`** (current) — written by the trigger-keyed
//!   dispatcher in `crate::lua::scripts`. The event-specific fields are
//!   inside `payload` (JSON). INTEGER primary keys. Carries both record
//!   and label dead letters via the `host_kind` discriminator.
//!
//! Both tables are kept readable + manageable through this admin
//! surface. Per-id operations route by id format: an id that parses as
//! an integer routes to `dead_letter_scripts`, anything else (UUIDs,
//! sqlite NULL-stringified primary keys) routes to `dead_letter_hooks`.
//! The two id namespaces are disjoint so this dispatch is unambiguous.

use axum::{
    Json,
    extract::{Path, Query, State},
};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::auth::UserAuth;
use super::permissions::Permission;
use crate::AppState;
use crate::db::{adapt_sql, now_rfc3339, parse_dt};
use crate::error::AppError;
use crate::record_handler::RecordEvent;

// ---------------------------------------------------------------------------
// Source enum — which table backs a given dead-letter id
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum DeadLetterSource {
    /// Pre-trigger-keyed legacy hooks table.
    LegacyHooks,
    /// New trigger-keyed scripts table.
    Scripts,
}

impl DeadLetterSource {
    /// Pick the table by id format. Integer-parseable → Scripts;
    /// anything else → LegacyHooks.
    fn from_id(id: &str) -> Self {
        if id.parse::<i64>().is_ok() {
            Self::Scripts
        } else {
            Self::LegacyHooks
        }
    }

    fn table(self) -> &'static str {
        match self {
            Self::LegacyHooks => "happyview_dead_letter_hooks",
            Self::Scripts => "happyview_dead_letter_scripts",
        }
    }
}

// ---------------------------------------------------------------------------
// Query / request / response types
// ---------------------------------------------------------------------------

#[derive(Deserialize)]
pub struct ListQuery {
    pub collection: Option<String>,
    pub resolved: Option<String>,
    pub cursor: Option<String>,
    pub limit: Option<i64>,
}

#[derive(Deserialize)]
pub struct CountQuery {
    pub collection: Option<String>,
    pub resolved: Option<String>,
}

#[derive(Serialize)]
pub struct DeadLetterSummary {
    pub id: String,
    pub lexicon_id: String,
    pub uri: String,
    pub did: String,
    pub collection: String,
    pub rkey: String,
    pub action: String,
    pub error: String,
    pub attempts: i64,
    pub created_at: chrono::DateTime<chrono::Utc>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub resolved_at: Option<chrono::DateTime<chrono::Utc>>,
    /// The plugin whose record script failed, for a plugin's dead letter.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub plugin_id: Option<String>,
}

#[derive(Serialize)]
pub struct DeadLetterDetail {
    #[serde(flatten)]
    pub summary: DeadLetterSummary,
    pub record: Option<Value>,
}

#[derive(Serialize)]
pub struct ListResponse {
    pub dead_letters: Vec<DeadLetterSummary>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cursor: Option<String>,
}

#[derive(Serialize)]
pub struct CountResponse {
    pub count: i64,
}

#[derive(Deserialize)]
pub struct BulkRequest {
    pub ids: Option<Vec<String>>,
    pub all: Option<bool>,
    pub collection: Option<String>,
}

/// Internal row type for fetching action data needed by retry/reindex.
/// Populated from either table by `fetch_dead_letter_for_action`.
struct DeadLetterRow {
    id: String,
    source: DeadLetterSource,
    /// Discriminator for new-table rows: `"record"` or `"label"`.
    /// Always `"record"` for legacy rows. Retries are only supported
    /// for record dead letters.
    host_kind: String,
    did: String,
    collection: String,
    rkey: String,
    action: String,
    record: Option<String>,
    /// The trigger id the row was written for, and the input the script
    /// was given. Only scripts-table rows carry them.
    script_ref: String,
    payload: Value,
    /// The plugin whose record script failed, for a plugin's dead letter.
    plugin_id: Option<String>,
}

// ---------------------------------------------------------------------------
// Handlers
// ---------------------------------------------------------------------------

/// `GET /admin/dead-letters` — list rows from both tables, merge by
/// created_at, paginate via cursor.
pub(super) async fn list(
    auth: UserAuth,
    State(state): State<AppState>,
    Query(query): Query<ListQuery>,
) -> Result<Json<ListResponse>, AppError> {
    auth.require(Permission::DeadLettersRead).await?;
    let limit = query.limit.unwrap_or(50).clamp(1, 100);
    let resolved = query.resolved.as_deref().unwrap_or("false");

    // Fetch up to `limit` rows from each table, then merge + slice.
    // Two queries instead of a SQL UNION because the schemas differ
    // (legacy has columns; scripts has payload JSON we parse in Rust).
    let mut rows = list_legacy(
        &state,
        resolved,
        query.collection.as_deref(),
        &query.cursor,
        limit,
    )
    .await?;
    rows.extend(
        list_scripts(
            &state,
            resolved,
            query.collection.as_deref(),
            &query.cursor,
            limit,
        )
        .await?,
    );

    // Newest first, then truncate.
    rows.sort_by_key(|r| std::cmp::Reverse(r.created_at));
    let truncated = rows.len() as i64 > limit;
    rows.truncate(limit as usize);

    let cursor = if truncated {
        rows.last().map(|r| r.created_at.to_rfc3339())
    } else {
        None
    };

    Ok(Json(ListResponse {
        dead_letters: rows,
        cursor,
    }))
}

/// `GET /admin/dead-letters/count` — sum of unresolved across both tables.
pub(super) async fn count(
    auth: UserAuth,
    State(state): State<AppState>,
    Query(query): Query<CountQuery>,
) -> Result<Json<CountResponse>, AppError> {
    auth.require(Permission::DeadLettersRead).await?;
    let backend = state.db_backend;
    let resolved = query.resolved.as_deref().unwrap_or("false");
    let resolved_clause = match resolved {
        "false" => " AND resolved_at IS NULL",
        "true" => " AND resolved_at IS NOT NULL",
        _ => "",
    };

    let collection_clause = if query.collection.is_some() {
        " AND collection = ?"
    } else {
        ""
    };

    let mut total: i64 = 0;
    for table in [
        DeadLetterSource::LegacyHooks.table(),
        DeadLetterSource::Scripts.table(),
    ] {
        let sql = adapt_sql(
            &format!("SELECT COUNT(*) FROM {table} WHERE 1=1{resolved_clause}{collection_clause}"),
            backend,
        );
        let mut q = crate::db::query_as::<(i64,)>(&sql);
        if let Some(ref c) = query.collection {
            q = q.bind(c);
        }
        let (n,) = q
            .fetch_one(&state.db)
            .await
            .map_err(|e| AppError::Internal(format!("failed to count dead letters: {e}")))?;
        total += n;
    }

    Ok(Json(CountResponse { count: total }))
}

/// `GET /admin/dead-letters/{id}` — detail view. Routes by id format.
pub(super) async fn detail(
    auth: UserAuth,
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> Result<Json<DeadLetterDetail>, AppError> {
    auth.require(Permission::DeadLettersRead).await?;
    match DeadLetterSource::from_id(&id) {
        DeadLetterSource::LegacyHooks => detail_legacy(&state, &id).await.map(Json),
        DeadLetterSource::Scripts => detail_scripts(&state, &id).await.map(Json),
    }
}

/// `POST /admin/dead-letters/{id}/dismiss`
pub(super) async fn dismiss(
    auth: UserAuth,
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> Result<Json<Value>, AppError> {
    auth.require(Permission::DeadLettersManage).await?;
    let source = DeadLetterSource::from_id(&id);
    mark_resolved(&state, &id, source).await?;
    Ok(Json(serde_json::json!({ "ok": true })))
}

/// `POST /admin/dead-letters/{id}/retry`
pub(super) async fn retry(
    auth: UserAuth,
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> Result<Json<Value>, AppError> {
    auth.require(Permission::DeadLettersManage).await?;
    retry_single(&state, &id).await?;
    Ok(Json(serde_json::json!({ "ok": true })))
}

/// `POST /admin/dead-letters/{id}/reindex`
pub(super) async fn reindex(
    auth: UserAuth,
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> Result<Json<Value>, AppError> {
    auth.require(Permission::DeadLettersManage).await?;
    reindex_single(&state, &id).await?;
    Ok(Json(serde_json::json!({ "ok": true })))
}

/// `POST /admin/dead-letters/bulk/dismiss`
pub(super) async fn bulk_dismiss(
    auth: UserAuth,
    State(state): State<AppState>,
    Json(body): Json<BulkRequest>,
) -> Result<Json<Value>, AppError> {
    auth.require(Permission::DeadLettersManage).await?;
    let backend = state.db_backend;
    let now = now_rfc3339();

    if body.all == Some(true) {
        for source in [DeadLetterSource::LegacyHooks, DeadLetterSource::Scripts] {
            let table = source.table();
            let mut sql = format!("UPDATE {table} SET resolved_at = ? WHERE resolved_at IS NULL");
            if body.collection.is_some() {
                sql.push_str(" AND collection = ?");
            }
            let sql = adapt_sql(&sql, backend);
            let mut q = crate::db::query(&sql).bind(&now);
            if let Some(ref c) = body.collection {
                q = q.bind(c);
            }
            q.execute(&state.db)
                .await
                .map_err(|e| AppError::Internal(format!("bulk dismiss failed: {e}")))?;
        }
    } else if let Some(ref ids) = body.ids {
        for id in ids {
            mark_resolved(&state, id, DeadLetterSource::from_id(id)).await?;
        }
    } else {
        return Err(AppError::BadRequest(
            "must provide 'ids' or 'all: true'".into(),
        ));
    }

    Ok(Json(serde_json::json!({ "ok": true })))
}

/// `POST /admin/dead-letters/bulk/retry`
pub(super) async fn bulk_retry(
    auth: UserAuth,
    State(state): State<AppState>,
    Json(body): Json<BulkRequest>,
) -> Result<Json<Value>, AppError> {
    auth.require(Permission::DeadLettersManage).await?;
    let ids = resolve_bulk_ids(&state, &body).await?;
    let mut results = Vec::with_capacity(ids.len());
    for id in &ids {
        results.push((id.clone(), retry_single(&state, id).await));
    }
    Ok(Json(bulk_results(results)))
}

/// `POST /admin/dead-letters/bulk/reindex`
pub(super) async fn bulk_reindex(
    auth: UserAuth,
    State(state): State<AppState>,
    Json(body): Json<BulkRequest>,
) -> Result<Json<Value>, AppError> {
    auth.require(Permission::DeadLettersManage).await?;
    let ids = resolve_bulk_ids(&state, &body).await?;
    let mut results = Vec::with_capacity(ids.len());
    for id in &ids {
        results.push((id.clone(), reindex_single(&state, id).await));
    }
    Ok(Json(bulk_results(results)))
}

/// A bulk action's answer: one entry per dead letter, in the order they were
/// tried, so one that fails does not stop the rest or hide which did. `ok`
/// is whether every one succeeded.
fn bulk_results(results: Vec<(String, Result<(), AppError>)>) -> Value {
    let failed = results.iter().filter(|(_, r)| r.is_err()).count();
    let items: Vec<Value> = results
        .into_iter()
        .map(|(id, result)| match result {
            Ok(()) => serde_json::json!({ "id": id, "ok": true }),
            Err(e) => serde_json::json!({ "id": id, "ok": false, "error": e.client_message() }),
        })
        .collect();
    serde_json::json!({
        "ok": failed == 0,
        "succeeded": items.len() - failed,
        "failed": failed,
        "results": items,
    })
}

// ---------------------------------------------------------------------------
// Per-table list / detail
// ---------------------------------------------------------------------------

async fn list_legacy(
    state: &AppState,
    resolved: &str,
    collection: Option<&str>,
    cursor: &Option<String>,
    limit: i64,
) -> Result<Vec<DeadLetterSummary>, AppError> {
    let backend = state.db_backend;
    let mut sql = String::from(
        "SELECT id, lexicon_id, uri, did, collection, rkey, action, error, attempts, created_at, resolved_at
         FROM happyview_dead_letter_hooks WHERE 1=1",
    );
    match resolved {
        "false" => sql.push_str(" AND resolved_at IS NULL"),
        "true" => sql.push_str(" AND resolved_at IS NOT NULL"),
        _ => {}
    }
    if collection.is_some() {
        sql.push_str(" AND collection = ?");
    }
    if cursor.is_some() {
        sql.push_str(" AND created_at < ?");
    }
    sql.push_str(" ORDER BY created_at DESC LIMIT ?");

    let sql = adapt_sql(&sql, backend);
    #[allow(clippy::type_complexity)]
    let mut q = crate::db::query_as::<(
        String,
        String,
        String,
        String,
        String,
        String,
        String,
        String,
        i64,
        String,
        Option<String>,
    )>(&sql);
    if let Some(c) = collection {
        q = q.bind(c);
    }
    if let Some(cur) = cursor {
        q = q.bind(cur);
    }
    q = q.bind(limit);

    let rows = q
        .fetch_all(&state.db)
        .await
        .map_err(|e| AppError::Internal(format!("failed to query legacy dead letters: {e}")))?;

    Ok(rows
        .into_iter()
        .map(|row| DeadLetterSummary {
            plugin_id: None,
            id: row.0,
            lexicon_id: row.1,
            uri: row.2,
            did: row.3,
            collection: row.4,
            rkey: row.5,
            action: row.6,
            error: row.7,
            attempts: row.8,
            created_at: parse_dt(&row.9),
            resolved_at: row.10.as_deref().map(parse_dt),
        })
        .collect())
}

async fn list_scripts(
    state: &AppState,
    resolved: &str,
    collection: Option<&str>,
    cursor: &Option<String>,
    limit: i64,
) -> Result<Vec<DeadLetterSummary>, AppError> {
    let backend = state.db_backend;
    let mut sql = String::from(
        "SELECT id, script_ref, host_kind, host_id, payload, error, attempts, created_at, resolved_at
         FROM happyview_dead_letter_scripts WHERE 1=1",
    );
    match resolved {
        "false" => sql.push_str(" AND resolved_at IS NULL"),
        "true" => sql.push_str(" AND resolved_at IS NOT NULL"),
        _ => {}
    }
    if collection.is_some() {
        sql.push_str(" AND collection = ?");
    }
    if cursor.is_some() {
        sql.push_str(" AND created_at < ?");
    }
    sql.push_str(" ORDER BY created_at DESC LIMIT ?");

    let sql = adapt_sql(&sql, backend);
    #[allow(clippy::type_complexity)]
    let mut q = crate::db::query_as::<(
        i64,
        String,
        String,
        String,
        String,
        String,
        i64,
        String,
        Option<String>,
    )>(&sql);
    if let Some(c) = collection {
        q = q.bind(c);
    }
    if let Some(cur) = cursor {
        q = q.bind(cur);
    }
    q = q.bind(limit);

    let rows = q
        .fetch_all(&state.db)
        .await
        .map_err(|e| AppError::Internal(format!("failed to query scripts dead letters: {e}")))?;

    Ok(rows
        .into_iter()
        .map(|row| {
            summary_from_scripts_row(&ScriptsDeadLetterRow {
                id: row.0.to_string(),
                script_ref: row.1,
                host_kind: row.2,
                host_id: row.3,
                payload: row.4,
                error: row.5,
                attempts: row.6,
                created_at: row.7,
                resolved_at: row.8,
            })
        })
        .collect())
}

struct ScriptsDeadLetterRow {
    id: String,
    script_ref: String,
    host_kind: String,
    host_id: String,
    payload: String,
    error: String,
    attempts: i64,
    created_at: String,
    resolved_at: Option<String>,
}

fn summary_from_scripts_row(row: &ScriptsDeadLetterRow) -> DeadLetterSummary {
    let ScriptsDeadLetterRow {
        id,
        script_ref,
        host_kind,
        host_id,
        payload,
        error,
        attempts,
        created_at,
        resolved_at,
    } = row;
    let payload_v: Value = serde_json::from_str(payload).unwrap_or(Value::Null);
    let s = |key: &str| {
        payload_v
            .get(key)
            .and_then(|v| v.as_str())
            .unwrap_or_default()
            .to_string()
    };

    let (lexicon_id, collection, did, rkey, action) = match host_kind.as_str() {
        // An identity, account or sync script: the trigger names the event.
        crate::lua::scripts::REPO_EVENT_HOST_KIND => (
            String::new(),
            String::new(),
            host_id.clone(),
            String::new(),
            script_ref.clone(),
        ),
        "label" => {
            let collection_from_trigger = script_ref
                .split_once(':')
                .map(|(_, suf)| suf.to_string())
                .unwrap_or_default();
            (
                script_ref.clone(),
                collection_from_trigger,
                host_id.clone(),
                s("val"),
                "label".to_string(),
            )
        }
        _ => (
            s("collection"),
            s("collection"),
            s("did"),
            s("rkey"),
            s("action"),
        ),
    };

    let plugin_id = (host_kind == "record")
        .then(|| payload_v.get("plugin").and_then(Value::as_str))
        .flatten()
        .map(str::to_string);
    DeadLetterSummary {
        plugin_id,
        id: id.clone(),
        lexicon_id,
        uri: s("uri"),
        did,
        collection,
        rkey,
        action,
        error: error.clone(),
        attempts: *attempts,
        created_at: parse_dt(created_at),
        resolved_at: resolved_at.as_deref().map(parse_dt),
    }
}

async fn detail_legacy(state: &AppState, id: &str) -> Result<DeadLetterDetail, AppError> {
    let backend = state.db_backend;
    let sql = adapt_sql(
        "SELECT id, lexicon_id, uri, did, collection, rkey, action, error, attempts, created_at, resolved_at, record
         FROM happyview_dead_letter_hooks WHERE id = ?",
        backend,
    );

    #[allow(clippy::type_complexity)]
    let row: (
        String,
        String,
        String,
        String,
        String,
        String,
        String,
        String,
        i64,
        String,
        Option<String>,
        Option<String>,
    ) = crate::db::query_as(&sql)
        .bind(id)
        .fetch_optional(&state.db)
        .await
        .map_err(|e| AppError::Internal(format!("failed to fetch dead letter: {e}")))?
        .ok_or_else(|| AppError::NotFound(format!("dead letter {id} not found")))?;

    let summary = DeadLetterSummary {
        plugin_id: None,
        id: row.0,
        lexicon_id: row.1,
        uri: row.2,
        did: row.3,
        collection: row.4,
        rkey: row.5,
        action: row.6,
        error: row.7,
        attempts: row.8,
        created_at: parse_dt(&row.9),
        resolved_at: row.10.as_deref().map(parse_dt),
    };

    let record = row.11.as_deref().and_then(|r| serde_json::from_str(r).ok());
    Ok(DeadLetterDetail { summary, record })
}

async fn detail_scripts(state: &AppState, id: &str) -> Result<DeadLetterDetail, AppError> {
    let backend = state.db_backend;
    let sql = adapt_sql(
        "SELECT id, script_ref, host_kind, host_id, payload, error, attempts, created_at, resolved_at
         FROM happyview_dead_letter_scripts WHERE id = ?",
        backend,
    );
    let id_int: i64 = id
        .parse()
        .map_err(|_| AppError::NotFound(format!("dead letter {id} not found")))?;

    #[allow(clippy::type_complexity)]
    let row: (
        i64,
        String,
        String,
        String,
        String,
        String,
        i64,
        String,
        Option<String>,
    ) = crate::db::query_as(&sql)
        .bind(id_int)
        .fetch_optional(&state.db)
        .await
        .map_err(|e| AppError::Internal(format!("failed to fetch dead letter: {e}")))?
        .ok_or_else(|| AppError::NotFound(format!("dead letter {id} not found")))?;

    let scripts_row = ScriptsDeadLetterRow {
        id: row.0.to_string(),
        script_ref: row.1,
        host_kind: row.2,
        host_id: row.3,
        payload: row.4,
        error: row.5,
        attempts: row.6,
        created_at: row.7,
        resolved_at: row.8,
    };

    let payload_v: Value = serde_json::from_str(&scripts_row.payload).unwrap_or(Value::Null);
    let record = if scripts_row.host_kind == "label" {
        Some(payload_v.clone())
    } else {
        payload_v.get("record").cloned()
    };

    let summary = summary_from_scripts_row(&scripts_row);

    Ok(DeadLetterDetail { summary, record })
}

// ---------------------------------------------------------------------------
// Per-row helpers (retry, reindex, mark resolved, update error)
// ---------------------------------------------------------------------------

/// Fetch an unresolved dead letter from whichever table holds it.
async fn fetch_dead_letter_for_action(
    state: &AppState,
    id: &str,
) -> Result<DeadLetterRow, AppError> {
    let source = DeadLetterSource::from_id(id);
    match source {
        DeadLetterSource::LegacyHooks => {
            let backend = state.db_backend;
            let sql = adapt_sql(
                "SELECT id, lexicon_id, uri, did, collection, rkey, action, record, error, attempts
                 FROM happyview_dead_letter_hooks WHERE id = ? AND resolved_at IS NULL",
                backend,
            );
            #[allow(clippy::type_complexity)]
            let row: (
                String,
                String,
                String,
                String,
                String,
                String,
                String,
                Option<String>,
                String,
                i64,
            ) = crate::db::query_as(&sql)
                .bind(id)
                .fetch_optional(&state.db)
                .await
                .map_err(|e| AppError::Internal(format!("failed to fetch dead letter: {e}")))?
                .ok_or_else(|| {
                    AppError::NotFound(format!("dead letter {id} not found or already resolved"))
                })?;
            Ok(DeadLetterRow {
                id: row.0,
                source,
                host_kind: "record".to_string(),
                did: row.3,
                collection: row.4,
                rkey: row.5,
                action: row.6,
                record: row.7,
                script_ref: String::new(),
                payload: Value::Null,
                plugin_id: None,
            })
        }
        DeadLetterSource::Scripts => {
            let backend = state.db_backend;
            let id_int: i64 = id.parse().unwrap_or_default();
            let sql = adapt_sql(
                "SELECT id, host_kind, payload, script_ref, plugin_id FROM happyview_dead_letter_scripts
                 WHERE id = ? AND resolved_at IS NULL",
                backend,
            );
            let row: (i64, String, String, String, Option<String>) = crate::db::query_as(&sql)
                .bind(id_int)
                .fetch_optional(&state.db)
                .await
                .map_err(|e| AppError::Internal(format!("failed to fetch dead letter: {e}")))?
                .ok_or_else(|| {
                    AppError::NotFound(format!("dead letter {id} not found or already resolved"))
                })?;
            let payload_v: Value = serde_json::from_str(&row.2).unwrap_or(Value::Null);
            let s = |k: &str| {
                payload_v
                    .get(k)
                    .and_then(|v| v.as_str())
                    .unwrap_or_default()
                    .to_string()
            };
            // The record body is nested under `payload.record` for
            // record events; serialize it back to a string for the
            // retry call site.
            let record = payload_v
                .get("record")
                .filter(|v| !v.is_null())
                .map(|v| v.to_string());
            Ok(DeadLetterRow {
                id: row.0.to_string(),
                source,
                host_kind: row.1.clone(),
                did: s("did"),
                collection: s("collection"),
                rkey: s("rkey"),
                action: s("action"),
                record,
                script_ref: row.3.clone(),
                payload: payload_v.clone(),
                plugin_id: row.4,
            })
        }
    }
}

async fn mark_resolved(
    state: &AppState,
    id: &str,
    source: DeadLetterSource,
) -> Result<(), AppError> {
    let backend = state.db_backend;
    let now = now_rfc3339();
    let table = source.table();
    let sql = adapt_sql(
        &format!("UPDATE {table} SET resolved_at = ? WHERE id = ?"),
        backend,
    );
    let q = crate::db::query(&sql).bind(&now);
    let q = match source {
        // Scripts table has INTEGER ids; bind as i64 to avoid sqlite's
        // implicit-conversion quirks.
        DeadLetterSource::Scripts => q.bind(id.parse::<i64>().unwrap_or(0)),
        DeadLetterSource::LegacyHooks => q.bind(id),
    };
    let result = q
        .execute(&state.db)
        .await
        .map_err(|e| AppError::Internal(format!("failed to mark dead letter resolved: {e}")))?;
    if result.rows_affected() == 0 {
        return Err(AppError::NotFound(format!("dead letter '{id}' not found")));
    }
    Ok(())
}

async fn update_error(
    state: &AppState,
    id: &str,
    source: DeadLetterSource,
    error: &str,
) -> Result<(), AppError> {
    let backend = state.db_backend;
    let table = source.table();
    let sql = adapt_sql(
        &format!("UPDATE {table} SET error = ?, attempts = attempts + 1 WHERE id = ?"),
        backend,
    );
    let q = crate::db::query(&sql).bind(error);
    let q = match source {
        DeadLetterSource::Scripts => q.bind(id.parse::<i64>().unwrap_or(0)),
        DeadLetterSource::LegacyHooks => q.bind(id),
    };
    q.execute(&state.db)
        .await
        .map_err(|e| AppError::Internal(format!("failed to update dead letter error: {e}")))?;
    Ok(())
}

async fn resolve_bulk_ids(state: &AppState, body: &BulkRequest) -> Result<Vec<String>, AppError> {
    if body.all == Some(true) {
        let backend = state.db_backend;
        let mut ids: Vec<String> = Vec::new();

        // Legacy table — supports the optional collection filter.
        let mut sql =
            String::from("SELECT id FROM happyview_dead_letter_hooks WHERE resolved_at IS NULL");
        if body.collection.is_some() {
            sql.push_str(" AND collection = ?");
        }
        let sql = adapt_sql(&sql, backend);
        let mut q = crate::db::query_as::<(String,)>(&sql);
        if let Some(ref c) = body.collection {
            q = q.bind(c);
        }
        let rows = q
            .fetch_all(&state.db)
            .await
            .map_err(|e| AppError::Internal(format!("failed to resolve bulk ids: {e}")))?;
        ids.extend(rows.into_iter().map(|r| r.0));

        {
            let mut sql = String::from(
                "SELECT id FROM happyview_dead_letter_scripts WHERE resolved_at IS NULL",
            );
            if body.collection.is_some() {
                sql.push_str(" AND collection = ?");
            }
            let sql = adapt_sql(&sql, backend);
            let mut q = crate::db::query_as::<(i64,)>(&sql);
            if let Some(ref c) = body.collection {
                q = q.bind(c);
            }
            let rows = q
                .fetch_all(&state.db)
                .await
                .map_err(|e| AppError::Internal(format!("failed to resolve bulk ids: {e}")))?;
            ids.extend(rows.into_iter().map(|r| r.0.to_string()));
        }

        Ok(ids)
    } else if let Some(ref ids) = body.ids {
        Ok(ids.clone())
    } else {
        Err(AppError::BadRequest(
            "must provide 'ids' or 'all: true'".into(),
        ))
    }
}

/// Retry a single dead letter by re-running its trigger-keyed script.
///
/// Resolves the script via the new dispatcher's cascade
/// (`record.<action>:<nsid>` → `record.index:<nsid>`). Label-arrival
/// dead letters are not retried (the upstream label is gone; there's
/// nothing to feed back into the runner). Caller gets a 400.
async fn retry_single(state: &AppState, id: &str) -> Result<(), AppError> {
    let dl = fetch_dead_letter_for_action(state, id).await?;

    if dl.host_kind == "label" {
        return Err(AppError::BadRequest(
            "label-arrival dead letters can't be retried — the upstream label \
             event is gone. Dismiss this row and let the labeler subscription \
             redeliver if needed."
                .into(),
        ));
    }

    if dl.host_kind == crate::lua::scripts::REPO_EVENT_HOST_KIND {
        return retry_repo_event(state, &dl).await;
    }

    let record: Option<Value> = dl
        .record
        .as_deref()
        .and_then(|r| serde_json::from_str(r).ok());
    let Some(action) = crate::ingest::Action::parse(&dl.action) else {
        return Err(AppError::BadRequest(format!(
            "dead letter {id} has an unknown record action {:?}",
            dl.action
        )));
    };
    // The dead letter keeps no CID, so the CID check is skipped, as for a
    // reindex.
    let event = crate::ingest::RecordEvent {
        key: crate::ingest::RecordKey {
            did: dl.did.clone(),
            collection: dl.collection.clone(),
            rkey: dl.rkey.clone(),
        },
        action,
        cid: None,
        rev: None,
        body: record,
        time_us: None,
        origin: crate::ingest::Origin::Retry,
        // A claimed collection's record lives in the external storage, and
        // only its stored events reach a hook, so a retry applies a delta.
        stored: state.records.external_route(&dl.collection).is_some(),
    };

    // The script runs once; what it returns is applied, as the original
    // event would have been had it succeeded. A plugin's dead letter runs
    // the chain again from that plugin's script on.
    let applied = match &dl.plugin_id {
        Some(plugin_id) => crate::ingest::apply_plugin_retry(state, plugin_id, &event).await,
        None => {
            let project = state.project.load_full();
            let resolved = state
                .scripts
                .resolve_record_event_in(&project, &dl.collection, &dl.action)
                .await
                .ok_or_else(|| {
                    AppError::NotFound(format!(
                        "no script bound for record.{}:{} (or record.index:{})",
                        dl.action, dl.collection, dl.collection
                    ))
                })?;
            crate::ingest::apply_retry(state, &resolved, &event).await
        }
    };
    match applied {
        Ok(
            crate::ingest::IngestOutcome::Matched
            | crate::ingest::IngestOutcome::Skipped
            | crate::ingest::IngestOutcome::SchemaEvent,
        ) => {
            mark_resolved(state, &dl.id, dl.source).await?;
            Ok(())
        }
        Ok(outcome) => {
            let e = format!("the retried event did not apply ({outcome:?}); see the event log");
            update_error(state, &dl.id, dl.source, &e).await?;
            Err(AppError::Internal(format!(
                "retry failed for dead letter {id}: {e}"
            )))
        }
        Err(e) => {
            update_error(state, &dl.id, dl.source, &e).await?;
            Err(AppError::Internal(format!(
                "retry failed for dead letter {id}: {e}"
            )))
        }
    }
}

/// Run an identity, account or sync script again with the input it failed
/// on, for the account it was about.
async fn retry_repo_event(state: &AppState, dl: &DeadLetterRow) -> Result<(), AppError> {
    let trigger = crate::lua::scripts::ParsedTrigger::parse(&dl.script_ref).map_err(|e| {
        AppError::BadRequest(format!("dead letter {} names no trigger: {e}", dl.id))
    })?;
    let project = state.project.load_full();
    let resolved = state
        .scripts
        .resolve_in(&project, &trigger)
        .await
        .ok_or_else(|| AppError::NotFound(format!("no script bound for {}", dl.script_ref)))?;
    match crate::lua::scripts::run_repo_event_once(state, &resolved, &dl.payload).await {
        Ok(()) => mark_resolved(state, &dl.id, dl.source).await,
        Err(e) => {
            update_error(state, &dl.id, dl.source, &e).await?;
            Err(AppError::Internal(format!(
                "retry failed for dead letter {}: {e}",
                dl.id
            )))
        }
    }
}

/// Reindex by fetching the record fresh from the PDS. Only applies to
/// record-event dead letters.
async fn reindex_single(state: &AppState, id: &str) -> Result<(), AppError> {
    let dl = fetch_dead_letter_for_action(state, id).await?;

    if dl.host_kind == "label" {
        return Err(AppError::BadRequest(
            "label-arrival dead letters can't be reindexed — they don't have \
             a record to fetch."
                .into(),
        ));
    }
    if dl.host_kind == crate::lua::scripts::REPO_EVENT_HOST_KIND {
        return Err(AppError::BadRequest(
            "identity, account and sync dead letters have no record to fetch; retry instead".into(),
        ));
    }

    let pds_endpoint =
        crate::profile::resolve_pds_endpoint(&state.http, &state.config.plc_url, &dl.did).await?;

    let url = format!(
        "{}/xrpc/com.atproto.repo.getRecord?repo={}&collection={}&rkey={}",
        pds_endpoint, dl.did, dl.collection, dl.rkey
    );

    let resp = state
        .http
        .get(&url)
        .send()
        .await
        .map_err(|e| AppError::Internal(format!("failed to fetch record from PDS: {e}")))?;

    if !resp.status().is_success() {
        let status = resp.status();
        let body = resp.text().await.unwrap_or_else(|_| "unknown error".into());
        return Err(AppError::Internal(format!(
            "PDS returned {status} fetching record: {body}"
        )));
    }

    let body: Value = resp
        .json()
        .await
        .map_err(|e| AppError::Internal(format!("failed to parse PDS response: {e}")))?;

    let record = body.get("value").cloned();
    let cid = body
        .get("cid")
        .and_then(|v| v.as_str())
        .map(|s| s.to_string());

    let event = RecordEvent {
        did: dl.did.clone(),
        collection: dl.collection.clone(),
        rkey: dl.rkey.clone(),
        action: dl.action.clone(),
        record,
        cid,
        rev: None,
    };

    let _ = crate::record_handler::handle_record_event(state, &event).await;
    mark_resolved(state, &dl.id, dl.source).await?;

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_bulk_result_keeps_internal_detail_out() {
        let body = bulk_results(vec![
            ("a".to_string(), Ok(())),
            (
                "b".to_string(),
                Err(AppError::Internal("database driver detail".into())),
            ),
        ]);
        assert_eq!(body["failed"], 1);
        assert!(!body.to_string().contains("driver detail"));
    }
}
