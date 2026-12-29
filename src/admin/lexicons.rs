use axum::Json;
use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use serde::Deserialize;
use serde_json::Value;

use crate::AppState;
use crate::catalog::PluginOrigin;
use crate::error::AppError;
use crate::event_log::{EventLog, Severity, log_event};
use crate::lexicon::LexiconType;

use super::auth::UserAuth;
use super::list_params::{self, Dir, Listed};
use super::permissions::Permission;
use super::types::{LexiconSummary, UploadLexiconBody};

/// Broadcast the current record collection list so the Jetstream
/// subscription syncs its filter. Stored even when nothing listens yet: the
/// backfill job system reads it to know what it may backfill.
async fn notify_collections(state: &AppState) {
    let collections = state.lexicons.get_record_collections().await;
    let _ = state.collections_tx.send_replace(collections);
}

/// Each installed plugin that ships `id`, and how its copy relates to the
/// one here.
async fn claims_of(state: &AppState, id: &str, here: &Value) -> Result<Vec<Value>, AppError> {
    use crate::lexicon::compat::{self, LexiconMatch};
    Ok(crate::plugin::claims::claims(state, id)
        .await?
        .into_iter()
        .map(|c| {
            let mut claim = serde_json::json!({ "plugin_id": c.origin.plugin_id });
            if let Some(publisher) = c.origin.publisher_did {
                claim["publisher_did"] = publisher.into();
            }
            match compat::compare(here, &c.copy) {
                LexiconMatch::Compatible(m) => claim["match"] = serde_json::json!(m),
                LexiconMatch::Incompatible(changes) => {
                    claim["match"] = "incompatible".into();
                    claim["changes"] = serde_json::json!(changes);
                }
            }
            claim
        })
        .collect())
}

/// Refuses replacing the copy of `id` here with `next`, an operator's own, when
/// an installed plugin that uses the current copy couldn't use it.
async fn refuse_breaking_claims(state: &AppState, id: &str, next: &Value) -> Result<(), AppError> {
    let claims = crate::plugin::claims::claims(state, id).await?;
    let current = state.lexicons.held_document(id);
    let network = state.lexicons.holder(id) == Some(crate::catalog::LexiconHolder::Network);
    if network {
        crate::plugin::claims::refuse_declared(
            id,
            &crate::plugin::claims::declarers(state, id).await?,
        )?;
    }
    let broken = crate::plugin::claims::broken_by(
        &claims,
        current.as_ref().map(|c| (c, network)),
        next,
        false,
    );
    crate::plugin::claims::refuse(id, broken)
}

/// POST /admin/lexicons — upload (upsert) a lexicon.
pub(super) async fn upload_lexicon(
    State(state): State<AppState>,
    auth: UserAuth,
    Json(body): Json<UploadLexiconBody>,
) -> Result<(StatusCode, Json<Value>), AppError> {
    auth.require(Permission::LexiconsCreate).await?;
    let backend = state.db_backend;
    let id = body
        .lexicon_json
        .get("id")
        .and_then(|v| v.as_str())
        .ok_or_else(|| AppError::BadRequest("lexicon JSON must have a string 'id' field".into()))?
        .to_string();

    if !state.project.load().lexicons.contains_key(&id)
        && let Some(plugin) = state.lexicons.plugin_owner(&id)
    {
        return upload_plugin_settings(&state, &auth, plugin, id, body).await;
    }

    // Before any other validation, so a project on disk is always a 409.
    let owner = super::project_edits::lexicon(&state, &id)?;

    // Per field rather than one sentence: an editor can point at each place
    // the document is wrong, and warnings ride along with the errors so one
    // answer says everything. Same rule set the project build uses.
    let issues = crate::lexicon::validate::validate(&body.lexicon_json);
    if issues
        .iter()
        .any(|i| i.severity == crate::lexicon::validate::Severity::Error)
    {
        return Err(AppError::InvalidLexicon(issues));
    }
    // A warning does not refuse the upload, but it still has to reach the
    // caller: a `subscription` lexicon is valid, stores, and generates
    // nothing, and succeeding in silence is what makes that read as support.
    // Carried on the success response, since there is no error to attach it
    // to.
    let warnings = issues;

    let _changes = state.plugin_registry.lock_changes().await;
    refuse_breaking_claims(&state, &id, &body.lexicon_json).await?;

    if owner == super::project_edits::Owner::Project {
        return upload_to_project(&state, &auth, id, body, warnings).await;
    }

    // An omitted setting keeps the stored row's, or is on for a new lexicon.
    let existing = match (body.indexed, body.rate_limited) {
        (Some(_), Some(_)) => None,
        _ => state.lexicons.get_listing(&state.db, backend, &id).await?,
    };
    let indexed = body
        .indexed
        .unwrap_or_else(|| existing.as_ref().is_none_or(|l| l.indexed));
    let rate_limited = body
        .rate_limited
        .unwrap_or_else(|| existing.as_ref().is_none_or(|l| l.rate_limited));

    let revision = state
        .lexicons
        .put_manual(
            &state.db,
            backend,
            crate::catalog::LexiconWrite {
                lexicon_json: body.lexicon_json,
                backfill: body.backfill.unwrap_or(true),
                token_cost: body.token_cost.flatten(),
                authority_did: None,
                indexed,
                rate_limited,
            },
        )
        .await?;
    crate::lexicon_publishing::spawn_reconcile(&state);

    let is_record = state
        .lexicons
        .get(&id)
        .await
        .is_some_and(|l| l.lexicon_type == LexiconType::Record);

    if is_record {
        notify_collections(&state).await;
    }

    let wants_backfill = is_record
        && body.backfill.unwrap_or(true)
        && indexed
        && revision == 1
        && auth.has(Permission::BackfillCreate);
    let backfill_job_id: Option<String> = if wants_backfill {
        match state.start_automatic_backfill(id.clone(), &auth.did).await {
            Ok(job_id) => job_id,
            Err(e) => {
                tracing::warn!(
                    lexicon = id.as_str(),
                    "failed to start backfill for uploaded lexicon: {e}"
                );
                None
            }
        }
    } else {
        None
    };

    let status = if revision == 1 {
        StatusCode::CREATED
    } else {
        StatusCode::OK
    };

    let event_type = if status == StatusCode::CREATED {
        "lexicon.created"
    } else {
        "lexicon.updated"
    };
    log_event(
        &state.db,
        EventLog {
            event_type: event_type.to_string(),
            severity: Severity::Info,
            actor_did: Some(auth.did.clone()),
            subject: Some(id.clone()),
            detail: serde_json::json!({
                "revision": revision,
                "source": "manual",
            }),
        },
        backend,
    )
    .await;

    Ok((
        status,
        Json(serde_json::json!({
            "id": id,
            "revision": revision,
            "backfill_job_id": backfill_job_id,
            "backfill_deferred": wants_backfill && state.config.ingest.is_paused(),
            "issues": warnings,
        })),
    ))
}

/// An upload of a lexicon a plugin owns, which may change its settings and
/// nothing else.
async fn upload_plugin_settings(
    state: &AppState,
    auth: &UserAuth,
    plugin: String,
    id: String,
    body: UploadLexiconBody,
) -> Result<(StatusCode, Json<Value>), AppError> {
    let backend = state.db_backend;
    let current = state
        .lexicons
        .get_listing(&state.db, backend, &id)
        .await?
        .ok_or_else(|| AppError::NotFound(format!("lexicon '{id}' not found")))?;
    let revision = state
        .lexicons
        .put_plugin_settings(
            &state.db,
            backend,
            &plugin,
            crate::catalog::LexiconWrite {
                lexicon_json: body.lexicon_json,
                backfill: body.backfill.unwrap_or(current.backfill),
                token_cost: body.token_cost.unwrap_or(current.token_cost),
                authority_did: None,
                indexed: body.indexed.unwrap_or(current.indexed),
                rate_limited: body.rate_limited.unwrap_or(current.rate_limited),
            },
        )
        .await?;
    if state
        .lexicons
        .get(&id)
        .await
        .is_some_and(|l| l.lexicon_type == LexiconType::Record)
    {
        notify_collections(state).await;
    }
    log_event(
        &state.db,
        EventLog {
            event_type: "lexicon.updated".to_string(),
            severity: Severity::Info,
            actor_did: Some(auth.did.clone()),
            subject: Some(id.clone()),
            detail: serde_json::json!({
                "revision": revision,
                "source": "plugin",
                "plugin": plugin,
            }),
        },
        backend,
    )
    .await;
    Ok((
        StatusCode::OK,
        Json(serde_json::json!({
            "id": id,
            "revision": revision,
            "backfill_job_id": null,
            "issues": [],
        })),
    ))
}

/// An upload of a lexicon the deployed project defines: the document goes to
/// its file and the settings to `happyview.toml`.
async fn upload_to_project(
    state: &AppState,
    auth: &UserAuth,
    id: String,
    body: UploadLexiconBody,
    warnings: Vec<crate::lexicon::validate::Issue>,
) -> Result<(StatusCode, Json<Value>), AppError> {
    use crate::project::deploy::edit::{LexiconSettings, ProjectEdit};
    let report = super::project_edits::edit(
        state,
        ProjectEdit::Lexicon {
            id: id.clone(),
            document: Some(body.lexicon_json),
            settings: LexiconSettings {
                backfill: body.backfill,
                token_cost: match body.token_cost {
                    None => None,
                    Some(None) => Some(None),
                    Some(Some(c)) => Some(Some(u32::try_from(c).map_err(|_| {
                        AppError::BadRequest("token_cost must be zero or more".into())
                    })?)),
                },
                indexed: body.indexed,
                rate_limited: body.rate_limited,
            },
        },
        auth,
    )
    .await?;
    let lexicon = state.lexicons.get(&id).await;
    if lexicon
        .as_ref()
        .is_some_and(|l| l.lexicon_type == LexiconType::Record)
    {
        notify_collections(state).await;
    }
    Ok((
        StatusCode::OK,
        Json(serde_json::json!({
            "id": id,
            "revision": lexicon.map(|l| l.revision).unwrap_or(1),
            "backfill_job_id": null,
            "issues": warnings,
            "project": report,
        })),
    ))
}

/// The refusal `delete_lexicon` answers is the one `declared` reports, so the
/// dashboard can leave out a Delete that could only fail.
fn summarize(
    state: &AppState,
    declared: &[String],
    marks: &Marks,
    listing: crate::catalog::LexiconListing,
) -> LexiconSummary {
    let mut summary = LexiconSummary::from(listing);
    summary.declared = declared.contains(&summary.id);
    if summary.layer == crate::catalog::Layer::Project {
        summary.locked = !crate::project::deploy::serves_deployed_project(state);
        summary.edited_since_deploy = marks
            .get(&(
                crate::project::deploy::drift::Kind::Lexicon,
                summary.id.clone(),
            ))
            .cloned();
    }
    summary
}

type Marks = std::collections::BTreeMap<
    (crate::project::deploy::drift::Kind, String),
    crate::project::deploy::EditedMark,
>;

/// The NSIDs a delete is refused for: the ones the boot file declares. The
/// deployed project's are deleted by taking them out of its file.
fn refused_declarations(state: &AppState) -> Vec<String> {
    state
        .config
        .project
        .as_deref()
        .map(|p| p.network_lexicons.include.clone())
        .unwrap_or_default()
}

/// `GET /admin/lexicons`'s search, sort, filters and page. See
/// [`super::list_params`] for the parameters every list shares.
#[derive(Debug, Default, Deserialize)]
pub(super) struct ListLexiconsQuery {
    /// Matched against the id and `defs.main.description`.
    q: Option<String>,
    /// `id`, `type`, `layer`, `created_at`, `updated_at` or `record_count`.
    /// Left out, the catalog's own order, or by id when `dir` is given.
    /// Ties go by id; a missing time or count goes last either way.
    sort: Option<String>,
    dir: Option<Dir>,
    #[serde(rename = "type")]
    lexicon_type: Option<String>,
    layer: Option<String>,
    indexed: Option<bool>,
    /// Adds `record_count` to each record lexicon, from counts kept for a
    /// minute and refreshed in the background.
    #[serde(default)]
    counts: bool,
    limit: Option<i64>,
    cursor: Option<String>,
}

const LEXICON_SORTS: &[&str] = &[
    "id",
    "type",
    "layer",
    "created_at",
    "updated_at",
    "record_count",
];
const LEXICON_TYPES: &[&str] = &[
    "record",
    "query",
    "procedure",
    "space",
    "definitions",
    "unknown",
];
const LEXICON_LAYERS: &[&str] = &["project", "manual", "network", "plugin"];
const MAX_LEXICON_PAGE: i64 = 500;

/// GET /admin/lexicons — list the lexicons.
pub(super) async fn list_lexicons(
    State(state): State<AppState>,
    auth: UserAuth,
    Query(query): Query<ListLexiconsQuery>,
) -> Result<Json<Listed<LexiconSummary>>, AppError> {
    auth.require(Permission::LexiconsRead).await?;
    // `dir` alone orders by id.
    let sort =
        list_params::sort_key(query.sort.as_deref(), LEXICON_SORTS)?.or(query.dir.map(|_| "id"));
    list_params::one_of("type", query.lexicon_type.as_deref(), LEXICON_TYPES)?;
    list_params::one_of("layer", query.layer.as_deref(), LEXICON_LAYERS)?;
    let by_count = sort == Some("record_count");
    if query.counts || by_count {
        // The order alone would tell the counts.
        auth.require(Permission::RecordsRead).await?;
    }
    let listings = state.lexicons.list(&state.db, state.db_backend).await?;
    let declared = refused_declarations(&state);
    let marks = crate::project::deploy::edited_marks(&state).await;
    let q = list_params::normalized_q(query.q.as_deref());
    let mut lexicons: Vec<LexiconSummary> = listings
        .into_iter()
        .map(|l| summarize(&state, &declared, &marks, l))
        .filter(|l| list_params::matches_q(&q, [Some(l.id.as_str()), l.description.as_deref()]))
        .filter(|l| {
            query
                .lexicon_type
                .as_deref()
                .is_none_or(|t| l.lexicon_type == t)
        })
        .filter(|l| {
            query
                .layer
                .as_deref()
                .is_none_or(|layer| l.layer.as_str() == layer)
        })
        .filter(|l| query.indexed.is_none_or(|indexed| l.indexed == indexed))
        .collect();

    if query.counts || by_count {
        match state.list_caches.collection_counts(&state).await {
            Ok(counts) => {
                for lexicon in lexicons.iter_mut().filter(|l| l.lexicon_type == "record") {
                    lexicon.record_count = Some(counts.get(&lexicon.id).copied().unwrap_or(0));
                }
            }
            // Ordering by count can't be done without them. Showing them is
            // an extra the list can go without.
            Err(e) if by_count => return Err(e),
            Err(e) => tracing::warn!("listing lexicons without record counts: {e}"),
        }
    }

    if let Some(sort) = sort {
        let dir = query.dir.unwrap_or(Dir::Asc);
        let at = |t: &Option<String>| list_params::time(t.as_deref());
        lexicons.sort_by(|a, b| {
            let by = match sort {
                "type" => dir.apply(a.lexicon_type.cmp(&b.lexicon_type)),
                "layer" => dir.apply(a.layer.as_str().cmp(b.layer.as_str())),
                "created_at" => {
                    list_params::compare_present(&at(&a.created_at), &at(&b.created_at), dir)
                }
                "updated_at" => {
                    list_params::compare_present(&at(&a.updated_at), &at(&b.updated_at), dir)
                }
                "record_count" => {
                    list_params::compare_present(&a.record_count, &b.record_count, dir)
                }
                _ => dir.apply(a.id.cmp(&b.id)),
            };
            by.then_with(|| a.id.cmp(&b.id))
        });
    }
    if !query.counts {
        for lexicon in &mut lexicons {
            lexicon.record_count = None;
        }
    }

    let paged = query.limit.is_some() || query.cursor.is_some();
    let (lexicons, cursor) = list_params::page(
        lexicons,
        query.limit,
        query.cursor.as_deref(),
        MAX_LEXICON_PAGE,
    )?;
    Ok(Json(Listed::new("lexicons", lexicons, paged, cursor)))
}

/// GET /admin/lexicons/:id — get a single lexicon.
pub(super) async fn get_lexicon(
    State(state): State<AppState>,
    auth: UserAuth,
    Path(id): Path<String>,
) -> Result<Json<Value>, AppError> {
    auth.require(Permission::LexiconsRead).await?;
    let listing = state
        .lexicons
        .get_listing(&state.db, state.db_backend, &id)
        .await?
        .ok_or_else(|| AppError::NotFound(format!("lexicon '{id}' not found")))?;
    let lexicon_json = listing.lexicon_json.clone();
    let summary = summarize(
        &state,
        &refused_declarations(&state),
        &crate::project::deploy::edited_marks(&state).await,
        listing,
    );
    let mut out = serde_json::to_value(&summary)
        .map_err(|e| AppError::Internal(format!("failed to encode lexicon: {e}")))?;
    out["claims"] = serde_json::json!(claims_of(&state, &id, &lexicon_json).await?);
    let declared_by: Vec<String> = crate::plugin::claims::declarers(&state, &id)
        .await?
        .into_iter()
        .map(|d| d.plugin_id)
        .collect();
    if !declared_by.is_empty() {
        out["declared_by"] = serde_json::json!(declared_by);
    }
    if let Some(pending) = state
        .lexicons
        .pending_network(&state.db, state.db_backend, &id)
        .await?
    {
        out["pending_update"] = serde_json::json!(pending);
    }
    out["lexicon_json"] = lexicon_json;
    if let Some(obj) = out.as_object_mut() {
        obj.remove("record_schema");
    }
    Ok(Json(out))
}

/// `?delete_records=true` on a lexicon delete.
#[derive(Debug, Default, Deserialize)]
pub(super) struct DeleteLexiconParams {
    /// Also delete every record indexed under this collection. Opt-in: a
    /// lexicon delete alone has never touched the records and must not start
    /// doing so for a caller that did not ask.
    #[serde(default)]
    delete_records: bool,
}

/// GET /admin/lexicons/:id/record-count — how many records are indexed under
/// a record lexicon's collection.
///
/// Its own route rather than a field on the lexicon, because this is a
/// `COUNT(*)` over the collection and the lexicon list and detail pages are
/// loaded far more often than anyone deletes a lexicon. The delete confirm
/// asks for it once, when it opens.
pub(super) async fn lexicon_record_count(
    State(state): State<AppState>,
    auth: UserAuth,
    Path(id): Path<String>,
) -> Result<Json<Value>, AppError> {
    auth.require(Permission::LexiconsRead).await?;
    auth.require(Permission::RecordsRead).await?;
    let lexicon = state
        .lexicons
        .get(&id)
        .await
        .ok_or_else(|| AppError::NotFound(format!("lexicon '{id}' not found")))?;
    if lexicon.lexicon_type != LexiconType::Record {
        return Err(AppError::BadRequest(not_a_record_lexicon(&id, &lexicon)));
    }
    // The count only informs the confirm. One that fails leaves `count` null
    // and the delete still offered, since deleting does not depend on it.
    let count = match state.records.count_collection(&id).await {
        Ok(n) => Some(n),
        Err(e) => {
            tracing::warn!(collection = %id, "could not count the collection for the delete confirm: {e}");
            None
        }
    };
    // So the confirm can offer the option only where it would be honoured,
    // rather than showing a control the delete would refuse.
    let refusal = records_not_locally_deletable(&state, &id);
    Ok(Json(serde_json::json!({
        "collection": id,
        "count": count,
        "deletable": refusal.is_none(),
        "not_deletable_reason": refusal,
    })))
}

/// Why this instance may not delete a collection's indexed records, or
/// `None` when it may.
///
/// A collection an external `RecordStorage` claims — the shared network store
/// on a managed instance — is not this instance's to empty. The delete would
/// reach only the tenant's own overlay rows while the shared records those
/// union with stay exactly where they are, so the job would report success
/// having removed a fraction of what the operator was looking at. Refusing
/// says the true thing. The shared rows are safe either way: a tenant holds
/// `SELECT` on them and nothing more.
pub(crate) fn records_not_locally_deletable(state: &AppState, collection: &str) -> Option<String> {
    state.records.external_route(collection).is_some().then(|| {
        format!(
            "'{collection}' is served from a shared record store, so this instance cannot delete its records: they belong to every instance reading that store, not to this one. Delete the lexicon on its own, or ask whoever runs the store."
        )
    })
}

/// Why the records of a lexicon installed plugins ship can't be deleted.
pub(super) fn shared_records(id: &str, sharers: &[(PluginOrigin, Value)]) -> String {
    let plugins = sharers
        .iter()
        .map(|(origin, _)| format!("'{}'", origin.plugin_id))
        .collect::<Vec<_>>()
        .join(", ");
    format!(
        "'{id}' is shipped by the installed plugin {plugins}, which still uses its records. Delete the lexicon without its records, and that plugin takes it over."
    )
}

/// Why a lexicon has no records of its own to delete. A query or procedure
/// is an endpoint, and the records its script reads or writes belong to a
/// record lexicon nobody asked about.
pub(super) fn not_a_record_lexicon(id: &str, lexicon: &crate::lexicon::ParsedLexicon) -> String {
    let kind = match lexicon.lexicon_type {
        LexiconType::Record => "record",
        LexiconType::Query => "query",
        LexiconType::Procedure => "procedure",
        LexiconType::Space => "space",
        LexiconType::Definitions => "definitions",
    };
    format!("'{id}' is a {kind} lexicon, so it stores no records of its own")
}

/// DELETE /admin/lexicons/:id — remove a lexicon, and with
/// `?delete_records=true` also enqueue deletion of its indexed records.
///
/// Answers `204` as it always has, or `202` with the job id when records are
/// being deleted: the delete runs as `happyview.delete-collection`, in batches
/// with progress, pause and cancel, because a large collection takes far
/// longer than a request may.
///
/// **The records are deleted whatever a record script would have done with an
/// upstream delete.** A script that keeps a row when the record is deleted at
/// the source (HAP-268) is describing what the network did; this is an
/// operator deleting the collection on purpose, which is a different act and
/// wins. The count the confirm shows therefore includes rows kept that way,
/// and the event log records how many there were.
pub(super) async fn delete_lexicon(
    State(state): State<AppState>,
    auth: UserAuth,
    Path(id): Path<String>,
    Query(params): Query<DeleteLexiconParams>,
) -> Result<Response, AppError> {
    auth.require(Permission::LexiconsDelete).await?;
    let backend = state.db_backend;
    // The same rules as the network-lexicon route: one the boot file declares
    // is refused, since that file would restore it at the next boot; one the
    // deployed project declares is taken out of its happyview.toml.
    let declared = super::project_edits::network_lexicon_declared(&state, &id)?;
    let owner = super::project_edits::lexicon(&state, &id)?;

    // Everything the records half needs has to be decided while the lexicon
    // still exists: its type, and whether this caller may delete records at
    // all. Removing it first and then refusing would leave the lexicon gone
    // and the records orphaned, which is the state this route exists to stop.
    // Held to the hand-off, so the plugin chosen can't be uninstalled first.
    let _changes = state.plugin_registry.lock_changes().await;
    let handoff = crate::plugin::lexicons::handoff(&state, &id, &[]).await?;
    if handoff.is_empty() {
        crate::plugin::claims::refuse_declared(
            &id,
            &crate::plugin::claims::declarers(&state, &id).await?,
        )?;
    }
    if params.delete_records && !handoff.is_empty() {
        return Err(AppError::BadRequest(shared_records(&id, &handoff.sharers)));
    }
    let mut counted: Option<i64> = None;
    if params.delete_records {
        // The same pair `DELETE /admin/records/collection` requires. Deleting
        // a collection through a different door must not be a weaker gate.
        auth.require(Permission::RecordsDeleteCollection).await?;
        auth.require(Permission::RecordsDelete).await?;
        let lexicon = state
            .lexicons
            .get(&id)
            .await
            .ok_or_else(|| AppError::NotFound(format!("lexicon '{id}' not found")))?;
        if lexicon.lexicon_type != LexiconType::Record {
            return Err(AppError::BadRequest(not_a_record_lexicon(&id, &lexicon)));
        }
        if let Some(reason) = records_not_locally_deletable(&state, &id) {
            return Err(AppError::BadRequest(reason));
        }
        // Recorded for the event log, not to gate anything: a collection that
        // counts zero now may still have rows the job finds, and a count that
        // cannot be read must not stop a delete the caller asked for.
        counted = state.records.count_collection(&id).await.ok();
    }

    use crate::project::deploy::edit::ProjectEdit;
    let mut warnings: Vec<String> = Vec::new();
    let mut edits = Vec::new();
    if declared {
        edits.push(ProjectEdit::RemoveNetworkLexicon { nsid: id.clone() });
    }
    if owner == super::project_edits::Owner::Project {
        let shadows = state
            .lexicons
            .get_listing(&state.db, backend, &id)
            .await?
            .is_some_and(|l| l.shadows_stored);
        if shadows {
            warnings.push(format!(
                "a stored lexicon '{id}' was under the project's file and now answers in its place"
            ));
        }
        edits.push(ProjectEdit::RemoveLexicon { id: id.clone() });
    }
    if !edits.is_empty() {
        super::project_edits::edit(&state, ProjectEdit::All(edits), &auth).await?;
    }
    let handed = if owner == super::project_edits::Owner::Project {
        crate::plugin::lexicons::hand_to_sharer(&state, &id, handoff).await?
    } else {
        state.lexicons.check_writable(&id)?;
        match crate::plugin::lexicons::hand_row(&state, &id, None, handoff).await? {
            Some(handed) => Some(handed),
            None if state.lexicons.remove(&state.db, backend, &id).await? || declared => None,
            None => return Err(AppError::NotFound(format!("lexicon '{id}' not found"))),
        }
    };
    if let Some(handed) = handed {
        warnings.extend(handed.warnings());
    }
    // Before the job: this stops live indexing, so the delete is not racing
    // Jetstream putting the same collection's records back as it runs.
    notify_collections(&state).await;

    let job_id = if params.delete_records {
        Some(
            crate::jobs::db::create_job(
                &state,
                "happyview.delete-collection",
                &serde_json::json!({ "collection": id }),
                &auth.did,
                false,
                None,
                None,
            )
            .await?,
        )
    } else {
        None
    };

    let mut detail = serde_json::json!({});
    if let Some(job_id) = &job_id {
        detail["delete_records_job"] = serde_json::json!(job_id);
        detail["records_at_delete"] = match counted {
            Some(n) => serde_json::json!(n),
            None => Value::Null,
        };
    }
    log_event(
        &state.db,
        EventLog {
            event_type: "lexicon.deleted".to_string(),
            severity: Severity::Info,
            actor_did: Some(auth.did.clone()),
            subject: Some(id.clone()),
            detail,
        },
        backend,
    )
    .await;

    Ok(match job_id {
        Some(job_id) => (
            StatusCode::ACCEPTED,
            Json(serde_json::json!({ "job_id": job_id, "collection": id, "warnings": warnings })),
        )
            .into_response(),
        None if !warnings.is_empty() => (
            StatusCode::OK,
            Json(serde_json::json!({ "warnings": warnings })),
        )
            .into_response(),
        None => StatusCode::NO_CONTENT.into_response(),
    })
}
