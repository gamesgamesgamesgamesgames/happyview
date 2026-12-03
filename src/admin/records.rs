use std::collections::HashMap;

use axum::Json;
use axum::extract::{Query, State};
use axum::http::StatusCode;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::AppState;
use crate::db::{adapt_sql, now_rfc3339};
use crate::error::AppError;

use super::auth::UserAuth;
use super::list_params::{self, Dir};
use super::permissions::Permission;
use crate::record_store::RecordListFilter;

#[derive(Deserialize)]
pub(super) struct ListRecordsParams {
    pub collection: String,
    pub limit: Option<i64>,
    pub cursor: Option<String>,
    /// Only this account's records.
    pub did: Option<String>,
    /// Indexed at or after this RFC 3339 time.
    pub after: Option<String>,
    /// Indexed before this RFC 3339 time.
    pub before: Option<String>,
    /// A field path in the record, such as `title` or `subject.uri`, that
    /// must equal `value`. Both or neither.
    pub field: Option<String>,
    /// Compared by its JSON type: a number numerically, `true` or `false` as
    /// a boolean, and anything else as a string. Quote it (`"1000"`) to
    /// compare a number-looking value as a string.
    pub value: Option<String>,
    /// `indexed_at`, the only order a collection is listed in.
    pub sort: Option<String>,
    /// `desc` (newest first, the default) or `asc`.
    pub dir: Option<Dir>,
}

/// A `value` as the JSON it compares as: a number or `true`/`false` as
/// itself, a quoted string as that string, and anything else as the text
/// given.
fn field_value(raw: &str) -> Value {
    match serde_json::from_str::<Value>(raw) {
        Ok(v @ (Value::Number(_) | Value::Bool(_) | Value::String(_))) => v,
        _ => Value::String(raw.to_string()),
    }
}

impl ListRecordsParams {
    fn filter(&self) -> Result<RecordListFilter, AppError> {
        list_params::sort_key(self.sort.as_deref(), &["indexed_at"])?;
        let micros = |name: &str, at: &Option<String>| -> Result<Option<i64>, AppError> {
            at.as_deref()
                .map(|at| {
                    chrono::DateTime::parse_from_rfc3339(at)
                        .map(|t| t.timestamp_micros())
                        .map_err(|_| {
                            AppError::BadRequest(format!("{name} must be an RFC 3339 time"))
                        })
                })
                .transpose()
        };
        let field = match (&self.field, &self.value) {
            (None, None) => None,
            (Some(path), Some(value)) => {
                crate::record_store::query::record_text_field_sql(path)
                    .map_err(|_| AppError::BadRequest(format!("'{path}' is not a field path")))?;
                Some((path.clone(), field_value(value)))
            }
            _ => {
                return Err(AppError::BadRequest("field and value go together".into()));
            }
        };
        Ok(RecordListFilter {
            did: self.did.clone(),
            after_us: micros("after", &self.after)?,
            before_us: micros("before", &self.before)?,
            field,
            oldest_first: self.dir == Some(Dir::Asc),
        })
    }
}

#[derive(Deserialize)]
pub(super) struct DeleteRecordParams {
    pub uri: String,
}

#[derive(Serialize)]
pub(super) struct RecordLabel {
    pub src: String,
    pub val: String,
    pub cts: String,
}

#[derive(Serialize)]
pub(super) struct RecordEntry {
    pub uri: String,
    pub did: String,
    pub collection: String,
    pub rkey: String,
    pub cid: String,
    #[serde(serialize_with = "crate::db::serialize_timestamp_opt")]
    pub indexed_at: Option<String>,
    pub record: Value,
    pub labels: Vec<RecordLabel>,
}

#[derive(Serialize)]
pub(super) struct ListRecordsResponse {
    pub records: Vec<RecordEntry>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cursor: Option<String>,
}

type RecordRow = (
    String,
    String,
    String,
    String,
    String,
    Option<String>,
    String,
);

/// GET /admin/records?collection=X — browse a collection's records, newest
/// arrival first, narrowed by [`ListRecordsParams`]; `cursor` is an offset.
pub(super) async fn list_records(
    State(state): State<AppState>,
    auth: UserAuth,
    Query(params): Query<ListRecordsParams>,
) -> Result<Json<ListRecordsResponse>, AppError> {
    auth.require(Permission::RecordsRead).await?;
    let backend = state.db_backend;
    let filter = params.filter()?;
    let limit = params.limit.unwrap_or(20).clamp(1, 100);
    let offset: i64 = match params.cursor.as_deref() {
        None => 0,
        Some(cursor) => cursor
            .parse::<u32>()
            .map(i64::from)
            .map_err(|_| AppError::BadRequest("cursor is not one this route issued".into()))?,
    };

    let rows: Vec<RecordRow> = state
        .records
        .list_filtered(&params.collection, &filter, limit + 1, offset)
        .await
        .map_err(|e| record_error(&state, Some(&params.collection), "list records", e))?
        .into_iter()
        .map(|r| {
            (
                r.uri,
                r.did,
                r.collection,
                r.rkey,
                r.cid.unwrap_or_default(),
                r.indexed_at,
                r.record,
            )
        })
        .collect();

    let has_more = rows.len() as i64 > limit;
    let visible_rows: Vec<RecordRow> = rows.into_iter().take(limit as usize).collect();

    // Batch-query external labels for all visible URIs
    let uris: Vec<&str> = visible_rows
        .iter()
        .map(|(uri, _, _, _, _, _, _)| uri.as_str())
        .collect();

    let label_rows: Vec<(String, String, String, String)> = if uris.is_empty() {
        Vec::new()
    } else {
        let now = now_rfc3339();
        let ph_str = (0..uris.len()).map(|_| "?").collect::<Vec<_>>().join(", ");
        let raw_sql = format!(
            "SELECT uri, src, val, cts FROM happyview_labels WHERE uri IN ({ph_str}) AND (exp IS NULL OR exp > ?)"
        );
        let sql = adapt_sql(&raw_sql, backend);
        let mut q = crate::db::query_as(&sql);
        for uri in &uris {
            q = q.bind(*uri);
        }
        q = q.bind(&now);
        q.fetch_all(&state.db)
            .await
            .map_err(|e| AppError::Internal(format!("failed to fetch labels: {e}")))?
    };

    // Group external labels by URI
    let mut labels_by_uri: HashMap<String, Vec<RecordLabel>> = HashMap::new();
    for (uri, src, val, cts) in label_rows {
        labels_by_uri
            .entry(uri)
            .or_default()
            .push(RecordLabel { src, val, cts });
    }

    let records: Vec<RecordEntry> = visible_rows
        .into_iter()
        .map(
            |(uri, did, collection, rkey, cid, indexed_at, record_str)| {
                let record: Value = serde_json::from_str(&record_str).unwrap_or_default();
                let mut labels = labels_by_uri.remove(&uri).unwrap_or_default();

                // Extract self-labels from record JSONB
                if let Some(values) = record
                    .get("labels")
                    .and_then(|l| l.get("values"))
                    .and_then(|v| v.as_array())
                {
                    for entry in values {
                        if let Some(val) = entry.get("val").and_then(|v| v.as_str()) {
                            labels.push(RecordLabel {
                                src: did.clone(),
                                val: val.to_string(),
                                cts: String::new(),
                            });
                        }
                    }
                }

                RecordEntry {
                    uri,
                    did,
                    collection,
                    rkey,
                    cid,
                    indexed_at,
                    record,
                    labels,
                }
            },
        )
        .collect();

    let cursor = if has_more {
        Some((offset + limit).to_string())
    } else {
        None
    };

    Ok(Json(ListRecordsResponse { records, cursor }))
}

#[derive(Deserialize)]
pub(super) struct DeleteCollectionParams {
    pub collection: String,
}

/// DELETE /admin/records/collection?collection=X — enqueue deletion of every
/// record in a collection.
///
/// Returns `202` with a job id rather than deleting inline: a large collection
/// takes long enough that a synchronous request would time out, and running it
/// as a job gives progress, pause and cancel through the existing jobs UI.
///
/// A collection a shared record store serves is refused — see
/// [`super::lexicons::records_not_locally_deletable`] for why. This is a
/// change in behaviour: it used to answer `202`, run, and report success
/// having emptied only this instance's overlay while the shared records it
/// unions with stayed where they were.
pub(super) async fn delete_collection_records(
    State(state): State<AppState>,
    auth: UserAuth,
    Query(params): Query<DeleteCollectionParams>,
) -> Result<(StatusCode, Json<serde_json::Value>), AppError> {
    auth.require(Permission::RecordsDeleteCollection).await?;
    auth.require(Permission::RecordsDelete).await?;

    let collection = params.collection.trim();
    if collection.is_empty() {
        return Err(AppError::BadRequest("collection is required".into()));
    }
    if let Some(reason) = super::lexicons::records_not_locally_deletable(&state, collection) {
        return Err(AppError::BadRequest(reason));
    }

    let job_id = crate::jobs::db::create_job(
        &state,
        "happyview.delete-collection",
        &serde_json::json!({ "collection": params.collection }),
        &auth.did,
        false,
        None,
        None,
    )
    .await?;

    Ok((
        StatusCode::ACCEPTED,
        Json(serde_json::json!({ "job_id": job_id })),
    ))
}

#[derive(Deserialize)]
pub(super) struct ReconcileBody {
    pub collection: String,
    #[serde(default = "reconcile_dry_run_default")]
    pub dry_run: bool,
    #[serde(default)]
    pub dids: Option<Vec<String>>,
    #[serde(default)]
    pub pds_requests_per_second: Option<u32>,
    #[serde(default)]
    pub allow_suspicious: Vec<String>,
}

fn reconcile_dry_run_default() -> bool {
    true
}

/// POST /admin/records/collection/reconcile — enqueue a check of a
/// collection's stored records against its accounts' PDSes, which in an
/// apply deletes the ones the PDSes no longer hold.
///
/// A dry run (the default) only reads, so it needs `records:read`; an apply
/// deletes, so it needs `records:delete`. Returns `202` with a job id.
pub(super) async fn reconcile_collection(
    State(state): State<AppState>,
    auth: UserAuth,
    Json(body): Json<ReconcileBody>,
) -> Result<(StatusCode, Json<serde_json::Value>), AppError> {
    if body.dry_run {
        auth.require(Permission::RecordsRead).await?;
    } else {
        auth.require(Permission::RecordsDelete).await?;
    }
    use crate::jobs::native::reconcile_collection as reconcile;
    if let Some(reason) = reconcile::refusal(&state, &body.collection) {
        return Err(AppError::BadRequest(reason));
    }
    let is_record = state
        .lexicons
        .get(&body.collection)
        .await
        .is_some_and(|l| l.lexicon_type == crate::lexicon::LexiconType::Record);
    if !is_record {
        return Err(AppError::BadRequest(format!(
            "'{}' is not a record collection this instance has a lexicon for",
            body.collection
        )));
    }
    if let Some(rate) = body.pds_requests_per_second
        && !(1..=reconcile::MAX_REQUESTS_PER_SECOND).contains(&rate)
    {
        return Err(AppError::BadRequest(format!(
            "pds_requests_per_second must be between 1 and {}",
            reconcile::MAX_REQUESTS_PER_SECOND
        )));
    }

    let job_id = crate::jobs::db::create_job(
        &state,
        reconcile::JOB_TYPE,
        &serde_json::json!({
            "collection": body.collection,
            "dry_run": body.dry_run,
            "dids": body.dids,
            "pds_requests_per_second": body.pds_requests_per_second,
            "allow_suspicious": body.allow_suspicious,
        }),
        &auth.did,
        false,
        None,
        None,
    )
    .await?;

    Ok((
        StatusCode::ACCEPTED,
        Json(serde_json::json!({ "job_id": job_id })),
    ))
}

/// DELETE /admin/records?uri=at://... — delete a single record by URI.
pub(super) async fn delete_record(
    State(state): State<AppState>,
    auth: UserAuth,
    Query(params): Query<DeleteRecordParams>,
) -> Result<StatusCode, AppError> {
    auth.require(Permission::RecordsDelete).await?;
    let collection = crate::record_store::codec::parse_record_uri(&params.uri)
        .map(|(_, collection, _)| collection);
    let deleted = state
        .records
        .delete(&params.uri)
        .await
        .map_err(|e| record_error(&state, collection, "delete record", e))?;
    if !deleted {
        return Err(AppError::NotFound("record not found".into()));
    }
    Ok(StatusCode::NO_CONTENT)
}

/// GET /admin/records/collections — list collection names (fast, no record counting).
pub(super) async fn list_collections(
    State(state): State<AppState>,
    auth: UserAuth,
) -> Result<Json<Value>, AppError> {
    auth.require(Permission::RecordsRead).await?;

    let collections = state.lexicons.get_record_lexicon_ids().await;
    // Which of them a shared record store serves, so a caller can tell
    // before it asks that `DELETE /admin/records/collection` will refuse.
    // Additive rather than a shape change: `collections` stays a plain list
    // of names, as every existing caller reads it.
    let shared: Vec<&String> = collections
        .iter()
        .filter(|c| state.records.external_route(c).is_some())
        .collect();
    Ok(Json(serde_json::json!({
        "collections": collections,
        "shared": shared,
    })))
}

/// A failed record call on `collection`: 503 when the external storage that
/// claims it is unreachable, otherwise a 500.
fn record_error(
    state: &AppState,
    collection: Option<&str>,
    what: &str,
    e: sqlx::Error,
) -> AppError {
    let storage_down = collection
        .and_then(|collection| state.records.external_route(collection))
        .is_some_and(|ext| ext.unavailable(&e));
    if storage_down {
        crate::error::storage_unavailable()
    } else {
        AppError::Internal(format!("failed to {what}: {e}"))
    }
}
