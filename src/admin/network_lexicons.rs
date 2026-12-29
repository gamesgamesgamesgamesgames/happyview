use std::collections::HashSet;

use axum::Json;
use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use serde_json::Value;
use sqlx::AnyPool;
use tracing::{info, warn};

use crate::AppState;
use crate::catalog::{CatalogError, LexiconCatalog, LexiconWrite};
use crate::db::DatabaseBackend;
use crate::error::AppError;
use crate::lexicon::LexiconType;
use crate::plugin::claims::NetworkUpdate;
use crate::resolve::{Authority, AuthorityLookup, fetch_lexicon_from_pds};

use super::auth::UserAuth;
use super::permissions::Permission;
use super::types::{AddNetworkLexiconBody, NetworkLexiconSummary};

/// Broadcast the current record collection list so the Jetstream
/// subscription syncs its filter. Stored even when nothing listens yet: the
/// backfill job system reads it to know what it may backfill.
async fn notify_collections(state: &AppState) {
    let collections = state.lexicons.get_record_collections().await;
    let _ = state.collections_tx.send_replace(collections);
}

/// GET /admin/network-lexicons/resolve/{nsid} — preview-resolve a network lexicon without persisting.
pub(super) async fn resolve(
    State(state): State<AppState>,
    auth: UserAuth,
    Path(nsid): Path<String>,
) -> Result<Json<Value>, AppError> {
    auth.require(Permission::LexiconsRead).await?;

    let authority = state
        .lexicon_authorities
        .lookup(&state.http, &state.config.plc_url, &nsid)
        .await?;
    let lexicon_json = fetch_lexicon_from_pds(&state.http, &authority, &nsid).await?;

    let main_type = lexicon_json
        .get("defs")
        .and_then(|d| d.get("main"))
        .and_then(|m| m.get("type"))
        .and_then(|t| t.as_str());

    Ok(Json(serde_json::json!({
        "nsid": nsid,
        "authority_did": authority.did,
        "type": main_type,
        "lexicon_json": lexicon_json,
    })))
}

pub(crate) struct TrackedNetworkLexicon {
    pub authority_did: String,
    pub revision: i32,
    pub is_record: bool,
    /// What was stored, after an omitted setting fell back to the existing
    /// row's or to indexed.
    pub indexed: bool,
}

/// Resolve an NSID's authority, fetch its lexicon and store it as a network
/// row through the catalog. Shared by the dashboard's add and the boot-time
/// application of `[network_lexicons]`.
#[allow(clippy::too_many_arguments)]
pub(crate) async fn track_network_lexicon(
    http: &reqwest::Client,
    plc_url: &str,
    db: &AnyPool,
    backend: DatabaseBackend,
    lexicons: &LexiconCatalog,
    nsid: &str,
    backfill: bool,
    indexed: Option<bool>,
    claims: &[crate::plugin::claims::Claim],
) -> Result<TrackedNetworkLexicon, AppError> {
    let fetched = fetch_network_lexicon(http, plc_url, &Default::default(), lexicons, nsid).await?;
    store_network_lexicon(
        db, backend, lexicons, nsid, backfill, indexed, claims, fetched,
    )
    .await
}

/// Refuses to add `nsid` again while a change of its authority waits for
/// the operator: adding it would act as accepting that change.
async fn refuse_while_authority_waits(
    db: &AnyPool,
    backend: DatabaseBackend,
    nsid: &str,
) -> Result<(), AppError> {
    let waiting = crate::plugin::claims::authority_waiting(db, backend, nsid)
        .await
        .map_err(|e| AppError::Internal(e.to_string()))?;
    match waiting {
        Some(_) => Err(AppError::Conflict(format!(
            "a change of authority for '{nsid}' waits for you; accept or reject it first"
        ))),
        None => Ok(()),
    }
}

/// A network lexicon as its authority publishes it: the authority's DID and
/// the document.
pub(crate) struct Fetched {
    authority_did: String,
    lexicon_json: Value,
}

pub(crate) async fn fetch_network_lexicon(
    http: &reqwest::Client,
    plc_url: &str,
    authorities: &crate::resolve::LexiconAuthorities,
    lexicons: &LexiconCatalog,
    nsid: &str,
) -> Result<Fetched, AppError> {
    if lexicons.plugin_owner(nsid).is_none() {
        lexicons.check_writable(nsid)?;
    }
    let authority = authorities.lookup(http, plc_url, nsid).await?;
    let lexicon_json = fetch_lexicon_from_pds(http, &authority, nsid).await?;
    Ok(Fetched {
        authority_did: authority.did,
        lexicon_json,
    })
}

/// Tracks `fetched` as the network lexicon `nsid`, unless a plugin relying on
/// the copy here couldn't use it.
#[allow(clippy::too_many_arguments)]
pub(crate) async fn store_network_lexicon(
    db: &AnyPool,
    backend: DatabaseBackend,
    lexicons: &LexiconCatalog,
    nsid: &str,
    backfill: bool,
    indexed: Option<bool>,
    claims: &[crate::plugin::claims::Claim],
    fetched: Fetched,
) -> Result<TrackedNetworkLexicon, AppError> {
    let Fetched {
        authority_did,
        lexicon_json,
    } = fetched;
    refuse_while_authority_waits(db, backend, nsid).await?;
    // A file the project owns is never the network's. A plugin's row becomes
    // the network's only when the plugins relying on it can use the
    // network's copy, which needs their claims.
    let owner = lexicons.plugin_owner(nsid).filter(|_| !claims.is_empty());
    if owner.is_none() {
        lexicons.check_writable(nsid)?;
    }

    let existing = lexicons.get_listing(db, backend, nsid).await?;
    let indexed = indexed.unwrap_or_else(|| existing.as_ref().is_none_or(|l| l.indexed));
    // Not a network setting: a refetch keeps what an operator chose.
    let rate_limited = existing.as_ref().is_none_or(|l| l.rate_limited);

    let current = lexicons.held_document(nsid);
    let network = lexicons.holder(nsid) == Some(crate::catalog::LexiconHolder::Network);
    crate::plugin::claims::refuse(
        nsid,
        crate::plugin::claims::broken_by(
            claims,
            current.as_ref().map(|c| (c, network)),
            &lexicon_json,
            true,
        ),
    )?;

    let write = LexiconWrite {
        lexicon_json,
        backfill,
        token_cost: None,
        authority_did: Some(authority_did.clone()),
        indexed,
        rate_limited,
    };
    let revision = if let Some(owner) = owner {
        lexicons
            .put_network_over_plugin(db, backend, nsid, write, &owner, None)
            .await?
            .ok_or_else(|| {
                AppError::Conflict(format!(
                    "'{nsid}' changed hands while it was being added; try again"
                ))
            })?
    } else {
        lexicons.put_network(db, backend, nsid, write).await?
    };
    let is_record = lexicons
        .get(nsid)
        .await
        .is_some_and(|l| l.lexicon_type == LexiconType::Record);

    Ok(TrackedNetworkLexicon {
        authority_did,
        revision,
        is_record,
        indexed,
    })
}

/// One network lexicon's refresh at boot, given how its NSID resolved. An
/// NSID that no longer has an authority keeps its document, but no schema
/// event applies to it until it resolves again.
#[allow(clippy::too_many_arguments)]
pub(crate) async fn refresh_resolved(
    http: &reqwest::Client,
    db: &AnyPool,
    backend: DatabaseBackend,
    lexicons: &LexiconCatalog,
    nsid: &str,
    resolved: Result<Authority, AuthorityLookup>,
    claims: &[crate::plugin::claims::Claim],
    declarers: &[crate::catalog::PluginOrigin],
) {
    match &resolved {
        Ok(authority) => {
            drop_stale_authority_change(db, backend, lexicons, nsid, Some(&authority.did)).await
        }
        Err(AuthorityLookup::Missing(_)) => {
            drop_stale_authority_change(db, backend, lexicons, nsid, None).await
        }
        Err(AuthorityLookup::Failed(_)) => {}
    }
    let authority = match resolved {
        Ok(authority) => authority,
        Err(AuthorityLookup::Missing(reason)) => {
            match lexicons.clear_network_authority(db, backend, nsid).await {
                Ok(Some(old)) => warn!(
                    nsid,
                    old_authority = %old,
                    "network lexicon has no authority any more ({reason}); its schema events no longer apply"
                ),
                Ok(None) => warn!(nsid, "network lexicon has no authority: {reason}"),
                Err(e) => warn!(nsid, "failed to clear network lexicon authority: {e}"),
            }
            return;
        }
        Err(AuthorityLookup::Failed(e)) => {
            warn!(nsid, "failed to resolve network lexicon authority: {e}");
            return;
        }
    };
    let before = lexicons
        .get_network(nsid)
        .await
        .and_then(|l| l.authority_did);
    let did = authority.did.clone();
    let moved = before.as_deref() != Some(did.as_str());
    let mut relying = crate::plugin::claims::relying_on(lexicons, nsid, claims);
    relying.extend(declarers.iter().map(|d| d.plugin_id.clone()));
    relying.sort();
    relying.dedup();
    if moved && !relying.is_empty() {
        let lexicon = match fetch_lexicon_from_pds(http, &authority, nsid).await {
            Ok(lexicon) => Some(lexicon),
            Err(e) => {
                warn!(
                    nsid,
                    "failed to fetch network lexicon from its new authority: {e}"
                );
                None
            }
        };
        let pending = crate::plugin::claims::PendingUpdate::Authority {
            authority: did,
            authority_changed_from: before,
            lexicon,
            plugins: relying,
        };
        match lexicons.hold_network(db, backend, nsid, &pending).await {
            Ok(_) => warn!(
                nsid,
                ?pending,
                "network lexicon authority change held: installed plugins rely on it"
            ),
            Err(e) => warn!(nsid, "failed to hold network lexicon authority change: {e}"),
        }
        return;
    }
    let changed = match lexicons
        .align_network_authority(db, backend, nsid, &did)
        .await
    {
        Ok(changed) => changed,
        Err(e) => {
            warn!(nsid, "failed to update network lexicon authority: {e}");
            false
        }
    };
    let lexicon_json = match fetch_lexicon_from_pds(http, &authority, nsid).await {
        Ok(lexicon_json) => lexicon_json,
        Err(e) if changed => {
            warn!(
                nsid,
                "network lexicon authority changed and refresh failed; stored document kept: {e}"
            );
            return;
        }
        Err(e) => {
            warn!(nsid, "failed to fetch network lexicon from PDS: {e}");
            return;
        }
    };
    match crate::plugin::claims::update_network(db, backend, lexicons, nsid, lexicon_json, claims)
        .await
    {
        Ok(NetworkUpdate::Applied(Some(_))) => info!(nsid, "refreshed network lexicon"),
        Ok(NetworkUpdate::Applied(None)) => {
            info!(nsid, "network lexicon was removed before it was refreshed")
        }
        Ok(NetworkUpdate::Held(pending)) => warn!(
            nsid,
            ?pending,
            "network lexicon update held: installed plugins rely on the copy here"
        ),
        Ok(NetworkUpdate::Deferred) => warn!(
            nsid,
            "network lexicon update not applied: an authority change waits for the operator"
        ),
        Err(e) => warn!(nsid, "failed to refresh network lexicon: {e}"),
    }
}

/// Drops a held change of `nsid`'s authority to a DID its NSID no longer
/// resolves to; `named` is the DID it resolves to now, if any.
async fn drop_stale_authority_change(
    db: &AnyPool,
    backend: DatabaseBackend,
    lexicons: &LexiconCatalog,
    nsid: &str,
    named: Option<&str>,
) {
    let held = match crate::plugin::claims::authority_waiting(db, backend, nsid).await {
        Ok(Some(crate::plugin::claims::PendingUpdate::Authority { authority, .. })) => authority,
        Ok(_) => return,
        Err(e) => {
            warn!(nsid, "failed to read held network lexicon change: {e}");
            return;
        }
    };
    if named == Some(held.as_str()) {
        return;
    }
    match lexicons.clear_pending_network(db, backend, nsid).await {
        Ok(_) => warn!(
            nsid,
            held_authority = %held,
            "held network lexicon authority change dropped: the NSID no longer resolves to it"
        ),
        Err(e) => warn!(nsid, "failed to drop held network lexicon change: {e}"),
    }
}

/// POST /admin/network-lexicons — add a network lexicon to watch.
pub(super) async fn add(
    State(state): State<AppState>,
    auth: UserAuth,
    Json(body): Json<AddNetworkLexiconBody>,
) -> Result<(StatusCode, Json<Value>), AppError> {
    auth.require(Permission::LexiconsCreate).await?;
    let nsid = &body.nsid;
    refuse_while_authority_waits(&state.db, state.db_backend, nsid).await?;
    let fetched = fetch_network_lexicon(
        &state.http,
        &state.config.plc_url,
        &state.lexicon_authorities,
        &state.lexicons,
        nsid,
    )
    .await?;
    let _changes = state.plugin_registry.lock_changes().await;
    let claims = crate::plugin::claims::claims(&state, nsid).await?;

    let tracked = store_network_lexicon(
        &state.db,
        state.db_backend,
        &state.lexicons,
        nsid,
        body.backfill,
        body.indexed,
        &claims,
        fetched,
    )
    .await?;

    if tracked.is_record {
        notify_collections(&state).await;
    }

    let wants_backfill = tracked.is_record
        && body.backfill
        && tracked.indexed
        && tracked.revision == 1
        && auth.has(Permission::BackfillCreate);
    let backfill_job_id: Option<String> = if wants_backfill {
        match state
            .start_automatic_backfill(nsid.clone(), &auth.did)
            .await
        {
            Ok(job_id) => job_id,
            Err(e) => {
                warn!(
                    lexicon = nsid.as_str(),
                    "failed to start backfill for network lexicon: {e}"
                );
                None
            }
        }
    } else {
        None
    };

    Ok((
        StatusCode::CREATED,
        Json(serde_json::json!({
            "nsid": nsid,
            "authority_did": tracked.authority_did,
            "revision": tracked.revision,
            "backfill_job_id": backfill_job_id,
            "backfill_deferred": wants_backfill && state.config.ingest.is_paused(),
        })),
    ))
}

#[derive(Debug, serde::Deserialize)]
pub(super) struct PendingDecision {
    accept: bool,
}

/// POST /admin/network-lexicons/{nsid}/pending — accept or reject the update
/// held on a network lexicon. Accepting a new copy installed plugins still
/// can't use is refused; accepting a delete hands the lexicon to a plugin
/// relying on it, as deleting it here would.
pub(super) async fn decide_pending(
    State(state): State<AppState>,
    auth: UserAuth,
    Path(nsid): Path<String>,
    Json(body): Json<PendingDecision>,
) -> Result<axum::response::Response, AppError> {
    use crate::plugin::claims::PendingUpdate;
    use axum::response::IntoResponse;

    auth.require(Permission::LexiconsCreate).await?;
    let (db, backend) = (&state.db, state.db_backend);
    let pending = state
        .lexicons
        .pending_network(db, backend, &nsid)
        .await?
        .ok_or_else(|| AppError::NotFound(format!("no update is held for '{nsid}'")))?;
    if !body.accept {
        let _changes = state.plugin_registry.lock_changes().await;
        state
            .lexicons
            .clear_pending_network(db, backend, &nsid)
            .await?;
        return Ok(StatusCode::NO_CONTENT.into_response());
    }
    if let PendingUpdate::Authority { authority, .. } = &pending {
        let named = state
            .lexicon_authorities
            .lookup(&state.http, &state.config.plc_url, &nsid)
            .await;
        match named {
            Ok(named) if &named.did == authority => {}
            Ok(_) | Err(AuthorityLookup::Missing(_)) => {
                return Err(AppError::Conflict(format!(
                    "'{nsid}' no longer resolves to {authority}; reject this change"
                )));
            }
            Err(AuthorityLookup::Failed(e)) => {
                return Err(AppError::BadGateway(format!(
                    "couldn't resolve '{nsid}' to check its authority: {e}"
                )));
            }
        }
    }
    let _changes = state.plugin_registry.lock_changes().await;
    if state
        .lexicons
        .pending_network(db, backend, &nsid)
        .await?
        .as_ref()
        != Some(&pending)
    {
        return Err(AppError::Conflict(format!(
            "the change held for '{nsid}' changed while it was being accepted; look at it again"
        )));
    }
    let claims = crate::plugin::claims::claims(&state, &nsid).await?;
    match pending {
        PendingUpdate::Update { lexicon, .. } => {
            let current = state.lexicons.held_document(&nsid);
            crate::plugin::claims::refuse(
                &nsid,
                crate::plugin::claims::broken_by(
                    &claims,
                    current.as_ref().map(|c| (c, true)),
                    &lexicon,
                    true,
                ),
            )?;
            state
                .lexicons
                .refresh_network(db, backend, &nsid, lexicon)
                .await?;
            notify_collections(&state).await;
            Ok(StatusCode::NO_CONTENT.into_response())
        }
        PendingUpdate::Authority {
            authority, lexicon, ..
        } => {
            if let Some(lexicon) = &lexicon {
                let current = state.lexicons.held_document(&nsid);
                crate::plugin::claims::refuse(
                    &nsid,
                    crate::plugin::claims::broken_by(
                        &claims,
                        current.as_ref().map(|c| (c, true)),
                        lexicon,
                        true,
                    ),
                )?;
            }
            state
                .lexicons
                .align_network_authority(db, backend, &nsid, &authority)
                .await?;
            if let Some(lexicon) = lexicon {
                state
                    .lexicons
                    .refresh_network(db, backend, &nsid, lexicon)
                    .await?;
            }
            state
                .lexicons
                .clear_pending_network(db, backend, &nsid)
                .await?;
            notify_collections(&state).await;
            Ok(StatusCode::NO_CONTENT.into_response())
        }
        PendingUpdate::Delete { .. } => {
            let handoff = crate::plugin::lexicons::handoff(&state, &nsid, &[]).await?;
            if handoff.is_empty() {
                crate::plugin::claims::refuse_declared(
                    &nsid,
                    &crate::plugin::claims::declarers(&state, &nsid).await?,
                )?;
            }
            let handed = crate::plugin::lexicons::hand_row(
                &state,
                &nsid,
                Some(crate::catalog::Layer::Network),
                handoff,
            )
            .await?;
            if handed.is_none() {
                state.lexicons.remove_network(db, backend, &nsid).await?;
            }
            notify_collections(&state).await;
            match handed {
                Some(handed) => Ok((
                    StatusCode::OK,
                    Json(serde_json::json!({ "warnings": handed.warnings() })),
                )
                    .into_response()),
                None => Ok(StatusCode::NO_CONTENT.into_response()),
            }
        }
    }
}

/// GET /admin/network-lexicons — list tracked network lexicons.
pub(super) async fn list(
    State(state): State<AppState>,
    auth: UserAuth,
) -> Result<Json<Vec<NetworkLexiconSummary>>, AppError> {
    auth.require(Permission::LexiconsRead).await?;

    // Only the boot file's declarations refuse a delete; the deployed
    // project's are taken out of its happyview.toml.
    let declared: Vec<String> = state
        .config
        .project
        .as_deref()
        .map(|p| p.network_lexicons.include.clone())
        .unwrap_or_default();
    let summaries: Vec<NetworkLexiconSummary> = state
        .lexicons
        .list_network(&state.db, state.db_backend)
        .await?
        .into_iter()
        .map(|l| NetworkLexiconSummary {
            declared: declared.contains(&l.id),
            nsid: l.id,
            authority_did: l.authority_did.unwrap_or_default(),
            last_fetched_at: l.last_fetched_at,
            created_at: l.created_at.unwrap_or_default(),
            indexed: l.indexed,
        })
        .collect();

    Ok(Json(summaries))
}

/// DELETE /admin/network-lexicons/{nsid} — stop watching a network lexicon.
/// `?delete_records=true`, as on the dashboard lexicon route.
#[derive(Debug, Default, serde::Deserialize)]
pub(super) struct RemoveParams {
    #[serde(default)]
    delete_records: bool,
}

/// DELETE /admin/network-lexicons/:nsid — stop tracking a network lexicon,
/// and with `?delete_records=true` also enqueue deletion of its indexed
/// records.
///
/// Everything about the records half matches `lexicons::delete_lexicon`,
/// deliberately: the same permission pair, the same record-lexicon-only rule,
/// the same refusal for a collection a shared store serves, and the same
/// ordering, so neither door is the lenient one.
pub(super) async fn remove(
    State(state): State<AppState>,
    auth: UserAuth,
    Path(nsid): Path<String>,
    Query(params): Query<RemoveParams>,
) -> Result<axum::response::Response, AppError> {
    use axum::response::IntoResponse;

    auth.require(Permission::LexiconsDelete).await?;

    // The dashboard's error toast rewrites any message containing "network"
    // into a connection failure, so the refusal names the file instead.
    let declared = super::project_edits::network_lexicon_declared(&state, &nsid)?;

    state.lexicons.check_writable(&nsid)?;

    // Decided while the lexicon still exists, as on the other route: a
    // refusal must not leave it removed and its records orphaned.
    // Held to the hand-off, so the plugin chosen can't be uninstalled first.
    let _changes = state.plugin_registry.lock_changes().await;
    let handoff = crate::plugin::lexicons::handoff(&state, &nsid, &[]).await?;
    if handoff.is_empty() {
        crate::plugin::claims::refuse_declared(
            &nsid,
            &crate::plugin::claims::declarers(&state, &nsid).await?,
        )?;
    }
    if params.delete_records && !handoff.is_empty() {
        return Err(AppError::BadRequest(super::lexicons::shared_records(
            &nsid,
            &handoff.sharers,
        )));
    }
    let mut counted: Option<i64> = None;
    if params.delete_records {
        auth.require(Permission::RecordsDeleteCollection).await?;
        auth.require(Permission::RecordsDelete).await?;
        let lexicon = state
            .lexicons
            .get(&nsid)
            .await
            .ok_or_else(|| AppError::NotFound(format!("network lexicon '{nsid}' not found")))?;
        if lexicon.lexicon_type != LexiconType::Record {
            return Err(AppError::BadRequest(super::lexicons::not_a_record_lexicon(
                &nsid, &lexicon,
            )));
        }
        if let Some(reason) = super::lexicons::records_not_locally_deletable(&state, &nsid) {
            return Err(AppError::BadRequest(reason));
        }
        counted = state.records.count_collection(&nsid).await.ok();
    }

    if declared {
        super::project_edits::edit(
            &state,
            crate::project::deploy::edit::ProjectEdit::RemoveNetworkLexicon { nsid: nsid.clone() },
            &auth,
        )
        .await?;
    }
    let handed = crate::plugin::lexicons::hand_row(
        &state,
        &nsid,
        Some(crate::catalog::Layer::Network),
        handoff,
    )
    .await?;
    if handed.is_none()
        && !state
            .lexicons
            .remove_network(&state.db, state.db_backend, &nsid)
            .await?
        && !declared
    {
        return Err(AppError::NotFound(format!(
            "network lexicon '{nsid}' not found"
        )));
    }
    notify_collections(&state).await;

    if let Some(handed) = handed {
        return Ok((
            StatusCode::OK,
            axum::Json(serde_json::json!({ "warnings": handed.warnings() })),
        )
            .into_response());
    }
    if !params.delete_records {
        return Ok(StatusCode::NO_CONTENT.into_response());
    }
    let job_id = crate::jobs::db::create_job(
        &state,
        "happyview.delete-collection",
        &serde_json::json!({ "collection": nsid }),
        &auth.did,
        false,
        None,
        None,
    )
    .await?;
    tracing::info!(
        collection = %nsid,
        job = %job_id,
        records = ?counted,
        "deleting a network lexicon's indexed records"
    );
    Ok((
        StatusCode::ACCEPTED,
        axum::Json(serde_json::json!({ "job_id": job_id, "collection": nsid })),
    )
        .into_response())
}

pub(crate) struct DeclaredPlan {
    pub to_track: Vec<String>,
    pub owned_by_dashboard: Vec<String>,
}

/// Which declared NSIDs still need tracking. One a dashboard lexicon already
/// uses is reported rather than tracked: tracking would rewrite that row as
/// a network lexicon, and the project never changes a dashboard row.
pub(crate) fn plan_declared(declared: &[String], existing: &[(String, String)]) -> DeclaredPlan {
    let mut plan = DeclaredPlan {
        to_track: Vec::new(),
        owned_by_dashboard: Vec::new(),
    };
    let mut seen = HashSet::new();
    for nsid in declared {
        if !seen.insert(nsid.as_str()) {
            continue;
        }
        match existing.iter().find(|(id, _)| id == nsid) {
            None => plan.to_track.push(nsid.clone()),
            Some((_, source)) if source == "network" => {}
            Some(_) => plan.owned_by_dashboard.push(nsid.clone()),
        }
    }
    plan
}

/// Every lexicon id the catalog answers for, with the layer it comes from.
pub(crate) async fn existing_lexicon_sources(
    lexicons: &LexiconCatalog,
    db: &AnyPool,
    backend: DatabaseBackend,
) -> Result<Vec<(String, String)>, CatalogError> {
    Ok(lexicons
        .list(db, backend)
        .await?
        .into_iter()
        .map(|l| (l.id, l.layer.as_str().to_string()))
        .collect())
}

/// Track every declared network lexicon not already tracked. An NSID that
/// fails to resolve is skipped with a warning and tried again next boot,
/// so an offline laptop still starts. No backfill starts: nobody asked for
/// a relay crawl at boot.
pub(crate) async fn track_declared<T, Fut>(
    lexicons: &LexiconCatalog,
    db: &AnyPool,
    backend: DatabaseBackend,
    declared: &[String],
    track: T,
) -> Result<DeclaredPlan, CatalogError>
where
    T: Fn(String) -> Fut,
    Fut: std::future::Future<Output = Result<TrackedNetworkLexicon, AppError>>,
{
    let existing = existing_lexicon_sources(lexicons, db, backend).await?;
    let plan = plan_declared(declared, &existing);
    for nsid in &plan.owned_by_dashboard {
        let layer = existing
            .iter()
            .find(|(id, _)| id == nsid)
            .map(|(_, layer)| layer.as_str());
        let owner = if layer == Some("project") {
            "a project file defines"
        } else {
            "a dashboard lexicon has"
        };
        warn!(
            nsid,
            "happyview.toml declares this network lexicon, but {owner} the same id; that one is kept"
        );
    }
    for nsid in &plan.to_track {
        match track(nsid.clone()).await {
            Ok(_) => info!(nsid, "tracking network lexicon declared in happyview.toml"),
            Err(e) => warn!(
                nsid,
                "could not track network lexicon declared in happyview.toml: {e}"
            ),
        }
    }
    Ok(plan)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::migrated_memory_pool;

    fn ids(items: &[&str]) -> Vec<String> {
        items.iter().map(|s| s.to_string()).collect()
    }

    const NET: &str = "com.example.net.thing";
    const OLD: &str = "did:plc:oldauthority";

    async fn tracked() -> (AnyPool, LexiconCatalog) {
        let db = migrated_memory_pool().await;
        let lexicons = LexiconCatalog::detached();
        lexicons
            .put_network(
                &db,
                DatabaseBackend::Sqlite,
                NET,
                LexiconWrite {
                    lexicon_json: serde_json::json!({
                        "lexicon": 1, "id": NET,
                        "defs": { "main": { "type": "record", "key": "tid" } },
                    }),
                    backfill: false,
                    token_cost: None,
                    authority_did: Some(OLD.into()),
                    indexed: true,
                    rate_limited: true,
                },
            )
            .await
            .unwrap();
        (db, lexicons)
    }

    async fn stored_authority(db: &AnyPool) -> Option<String> {
        let fresh = LexiconCatalog::detached();
        fresh.load_from_db(db).await.unwrap();
        fresh.get_network(NET).await.unwrap().authority_did
    }

    #[tokio::test]
    async fn an_nsid_with_no_authority_any_more_loses_its_stored_one() {
        let (db, lexicons) = tracked().await;
        let missing = Err(AuthorityLookup::Missing("no did= TXT record".into()));
        refresh_resolved(
            &reqwest::Client::new(),
            &db,
            DatabaseBackend::Sqlite,
            &lexicons,
            NET,
            missing,
            &[],
            &[],
        )
        .await;
        assert_eq!(lexicons.get_network(NET).await.unwrap().authority_did, None);
        assert_eq!(stored_authority(&db).await, None);
    }

    fn claim(copy: Value) -> crate::plugin::claims::Claim {
        crate::plugin::claims::Claim {
            origin: crate::catalog::PluginOrigin {
                plugin_id: "p".into(),
                publisher_did: None,
            },
            copy,
        }
    }

    fn net(key: &str) -> Value {
        serde_json::json!({
            "lexicon": 1, "id": NET,
            "defs": { "main": { "type": "record", "key": key } },
        })
    }

    fn signer() -> crate::record_proof::fixture::Signer {
        crate::record_proof::fixture::Signer::new(5)
    }

    fn authority(did: &str, pds: &str) -> Authority {
        signer().authority(did, pds)
    }

    /// A PDS answering for any repo with `copy`, as that repo signs it.
    async fn serving(copy: Value) -> wiremock::MockServer {
        use wiremock::{Mock, MockServer, Request, ResponseTemplate, matchers::method};
        let pds = MockServer::start().await;
        Mock::given(method("GET"))
            .respond_with(move |request: &Request| {
                let did = request
                    .url
                    .query_pairs()
                    .find(|(k, _)| k == "did")
                    .map(|(_, v)| v.into_owned())
                    .unwrap_or_default();
                ResponseTemplate::new(200).set_body_bytes(signer().lexicon_car(&did, &copy))
            })
            .mount(&pds)
            .await;
        pds
    }

    #[tokio::test]
    async fn a_refresh_a_plugin_cant_use_is_held() {
        let (db, lexicons) = tracked().await;
        let pds = serving(net("any")).await;
        refresh_resolved(
            &reqwest::Client::new(),
            &db,
            DatabaseBackend::Sqlite,
            &lexicons,
            NET,
            Ok(authority(OLD, &pds.uri())),
            &[claim(net("tid"))],
            &[],
        )
        .await;
        assert_eq!(lexicons.held_document(NET), Some(net("tid")));
        let pending = lexicons
            .pending_network(&db, DatabaseBackend::Sqlite, NET)
            .await
            .unwrap();
        assert!(
            matches!(&pending, Some(crate::plugin::claims::PendingUpdate::Update { plugins, .. }) if plugins == &["p"]),
            "{pending:?}"
        );
    }

    async fn refresh_as(
        db: &AnyPool,
        lexicons: &LexiconCatalog,
        did: &str,
        pds: &str,
        claims: &[crate::plugin::claims::Claim],
    ) {
        refresh_resolved(
            &reqwest::Client::new(),
            db,
            DatabaseBackend::Sqlite,
            lexicons,
            NET,
            Ok(authority(did, pds)),
            claims,
            &[],
        )
        .await;
    }

    #[tokio::test]
    async fn a_new_authority_waits_while_plugins_rely_on_the_lexicon() {
        let (db, lexicons) = tracked().await;
        let pds = serving(net("tid")).await;
        let new = "did:plc:newauthority";
        for _ in 0..2 {
            refresh_as(&db, &lexicons, new, &pds.uri(), &[claim(net("tid"))]).await;
        }
        let pending = lexicons
            .pending_network(&db, DatabaseBackend::Sqlite, NET)
            .await
            .unwrap();
        assert!(
            matches!(
                &pending,
                Some(crate::plugin::claims::PendingUpdate::Authority { authority, authority_changed_from: Some(old), lexicon: Some(_), plugins })
                    if authority == new && old == OLD && plugins == &["p"]
            ),
            "{pending:?}"
        );
        let net_row = lexicons.get_network(NET).await.unwrap();
        assert_eq!(net_row.authority_did.as_deref(), Some(OLD));
        assert_eq!(net_row.parsed.revision, 1);
        assert_eq!(stored_authority(&db).await.as_deref(), Some(OLD));
    }

    #[tokio::test]
    async fn a_new_authority_waits_while_a_plugin_declares_the_lexicon() {
        let (db, lexicons) = tracked().await;
        let pds = serving(net("tid")).await;
        let new = "did:plc:newauthority";
        let declarer = crate::catalog::PluginOrigin {
            plugin_id: "d".into(),
            publisher_did: None,
        };
        refresh_resolved(
            &reqwest::Client::new(),
            &db,
            DatabaseBackend::Sqlite,
            &lexicons,
            NET,
            Ok(authority(new, &pds.uri())),
            &[],
            &[declarer],
        )
        .await;
        let pending = lexicons
            .pending_network(&db, DatabaseBackend::Sqlite, NET)
            .await
            .unwrap();
        assert!(
            matches!(
                &pending,
                Some(crate::plugin::claims::PendingUpdate::Authority { authority, plugins, .. })
                    if authority == new && plugins == &["d"]
            ),
            "{pending:?}"
        );
        assert_eq!(stored_authority(&db).await.as_deref(), Some(OLD));
    }

    #[tokio::test]
    async fn a_held_authority_change_is_dropped_once_the_nsid_resolves_elsewhere() {
        let (db, lexicons) = tracked().await;
        let pds = serving(net("tid")).await;
        let held = |db: AnyPool, lexicons: LexiconCatalog| async move {
            lexicons
                .pending_network(&db, DatabaseBackend::Sqlite, NET)
                .await
                .unwrap()
        };

        refresh_as(
            &db,
            &lexicons,
            "did:plc:newauthority",
            &pds.uri(),
            &[claim(net("tid"))],
        )
        .await;
        assert!(held(db.clone(), lexicons.clone()).await.is_some());
        refresh_as(&db, &lexicons, OLD, &pds.uri(), &[claim(net("tid"))]).await;
        assert_eq!(held(db.clone(), lexicons.clone()).await, None);
        assert_eq!(stored_authority(&db).await.as_deref(), Some(OLD));

        refresh_as(
            &db,
            &lexicons,
            "did:plc:newauthority",
            &pds.uri(),
            &[claim(net("tid"))],
        )
        .await;
        refresh_resolved(
            &reqwest::Client::new(),
            &db,
            DatabaseBackend::Sqlite,
            &lexicons,
            NET,
            Err(AuthorityLookup::Missing("no did= TXT record".into())),
            &[claim(net("tid"))],
            &[],
        )
        .await;
        assert_eq!(held(db.clone(), lexicons.clone()).await, None);
    }

    #[tokio::test]
    async fn a_held_authority_change_follows_the_nsid_to_a_third_authority() {
        let (db, lexicons) = tracked().await;
        let pds = serving(net("tid")).await;
        let third = "did:plc:thirdauthority";
        refresh_as(
            &db,
            &lexicons,
            "did:plc:newauthority",
            &pds.uri(),
            &[claim(net("tid"))],
        )
        .await;
        refresh_as(&db, &lexicons, third, &pds.uri(), &[claim(net("tid"))]).await;
        let pending = lexicons
            .pending_network(&db, DatabaseBackend::Sqlite, NET)
            .await
            .unwrap();
        assert!(
            matches!(
                &pending,
                Some(crate::plugin::claims::PendingUpdate::Authority { authority, authority_changed_from: Some(old), .. })
                    if authority == third && old == OLD
            ),
            "{pending:?}"
        );
        assert_eq!(stored_authority(&db).await.as_deref(), Some(OLD));
    }

    #[tokio::test]
    async fn a_held_authority_change_stays_while_its_nsid_still_resolves_to_it() {
        let (db, lexicons) = tracked().await;
        let pds = serving(net("tid")).await;
        let new = "did:plc:newauthority";
        refresh_as(&db, &lexicons, new, &pds.uri(), &[claim(net("tid"))]).await;
        refresh_resolved(
            &reqwest::Client::new(),
            &db,
            DatabaseBackend::Sqlite,
            &lexicons,
            NET,
            Err(AuthorityLookup::Failed(AppError::Internal(
                "timed out".into(),
            ))),
            &[claim(net("tid"))],
            &[],
        )
        .await;
        refresh_as(&db, &lexicons, new, &pds.uri(), &[claim(net("tid"))]).await;
        let pending = lexicons
            .pending_network(&db, DatabaseBackend::Sqlite, NET)
            .await
            .unwrap();
        assert!(
            matches!(&pending, Some(crate::plugin::claims::PendingUpdate::Authority { authority, .. }) if authority == new),
            "{pending:?}"
        );
    }

    #[tokio::test]
    async fn a_new_authority_whose_fetch_fails_is_held_while_plugins_rely_on_the_lexicon() {
        use wiremock::{Mock, MockServer, ResponseTemplate, matchers::method};
        let pds = MockServer::start().await;
        Mock::given(method("GET"))
            .respond_with(ResponseTemplate::new(500))
            .mount(&pds)
            .await;
        let (db, lexicons) = tracked().await;
        let new = "did:plc:newauthority";
        refresh_as(&db, &lexicons, new, &pds.uri(), &[claim(net("tid"))]).await;
        let pending = lexicons
            .pending_network(&db, DatabaseBackend::Sqlite, NET)
            .await
            .unwrap();
        assert!(
            matches!(
                &pending,
                Some(crate::plugin::claims::PendingUpdate::Authority { authority, lexicon: None, .. }) if authority == new
            ),
            "{pending:?}"
        );
        assert_eq!(stored_authority(&db).await.as_deref(), Some(OLD));
    }

    #[tokio::test]
    async fn a_new_authority_is_followed_when_no_plugin_relies_on_the_lexicon() {
        let (db, lexicons) = tracked().await;
        let pds = serving(net("any")).await;
        let new = "did:plc:newauthority";
        refresh_as(&db, &lexicons, new, &pds.uri(), &[]).await;
        let net_row = lexicons.get_network(NET).await.unwrap();
        assert_eq!(net_row.authority_did.as_deref(), Some(new));
        assert_eq!(net_row.parsed.raw, net("any"));
    }

    #[tokio::test]
    async fn a_lookup_that_failed_keeps_the_stored_authority() {
        let (db, lexicons) = tracked().await;
        let failed = Err(AuthorityLookup::Failed(AppError::Internal(
            "timed out".into(),
        )));
        refresh_resolved(
            &reqwest::Client::new(),
            &db,
            DatabaseBackend::Sqlite,
            &lexicons,
            NET,
            failed,
            &[],
            &[],
        )
        .await;
        assert_eq!(
            lexicons
                .get_network(NET)
                .await
                .unwrap()
                .authority_did
                .as_deref(),
            Some(OLD)
        );
        assert_eq!(stored_authority(&db).await.as_deref(), Some(OLD));
    }

    #[tokio::test]
    async fn a_new_authority_is_followed_even_when_its_fetch_fails() {
        use wiremock::{Mock, MockServer, ResponseTemplate, matchers::method};
        let pds = MockServer::start().await;
        Mock::given(method("GET"))
            .respond_with(ResponseTemplate::new(500))
            .mount(&pds)
            .await;
        let (db, lexicons) = tracked().await;
        let new = "did:plc:newauthority";
        refresh_resolved(
            &reqwest::Client::new(),
            &db,
            DatabaseBackend::Sqlite,
            &lexicons,
            NET,
            Ok(authority(new, &pds.uri())),
            &[],
            &[],
        )
        .await;
        let net = lexicons.get_network(NET).await.unwrap();
        assert_eq!(
            (net.authority_did.as_deref(), net.parsed.revision),
            (Some(new), 1)
        );
        assert_eq!(stored_authority(&db).await.as_deref(), Some(new));
    }

    #[test]
    fn only_untracked_declarations_are_tracked() {
        let existing = vec![
            ("app.bsky.actor.profile".to_string(), "network".to_string()),
            ("at.example.mine".to_string(), "manual".to_string()),
            ("at.example.file".to_string(), "project".to_string()),
        ];
        let plan = plan_declared(
            &ids(&[
                "app.bsky.actor.profile",
                "app.bsky.feed.post",
                "at.example.mine",
                "at.example.file",
                "app.bsky.feed.post",
            ]),
            &existing,
        );
        assert_eq!(
            plan.to_track,
            ids(&["app.bsky.feed.post"]),
            "tracked once, already-tracked skipped"
        );
        assert_eq!(
            plan.owned_by_dashboard,
            ids(&["at.example.mine", "at.example.file"])
        );
    }

    #[tokio::test]
    async fn a_dashboard_lexicon_with_a_declared_id_is_never_converted() {
        let db = migrated_memory_pool().await;
        let lexicons = LexiconCatalog::detached();
        lexicons
            .put_manual(
                &db,
                DatabaseBackend::Sqlite,
                LexiconWrite {
                    lexicon_json: serde_json::json!({"lexicon":1,"id":"at.example.mine","defs":{"main":{"type":"record","key":"tid","record":{"type":"object","properties":{}}}}}),
                    backfill: false,
                    token_cost: None,
                    rate_limited: true,
                    authority_did: None,
                    indexed: true,
                },
            )
            .await
            .unwrap();

        let existing = existing_lexicon_sources(&lexicons, &db, DatabaseBackend::Sqlite)
            .await
            .unwrap();
        let plan = plan_declared(&ids(&["at.example.mine"]), &existing);
        assert!(plan.to_track.is_empty());
        assert_eq!(plan.owned_by_dashboard, ids(&["at.example.mine"]));
    }

    fn stub_tracked() -> TrackedNetworkLexicon {
        TrackedNetworkLexicon {
            authority_did: "did:plc:x".into(),
            revision: 1,
            is_record: true,
            indexed: true,
        }
    }

    #[tokio::test]
    async fn one_failed_track_does_not_stop_the_rest_and_owned_ids_are_skipped() {
        let db = migrated_memory_pool().await;
        let lexicons = LexiconCatalog::detached();
        lexicons
            .put_manual(
                &db,
                DatabaseBackend::Sqlite,
                LexiconWrite {
                    lexicon_json: serde_json::json!({"lexicon":1,"id":"at.example.mine","defs":{"main":{"type":"record","key":"tid","record":{"type":"object","properties":{}}}}}),
                    backfill: false,
                    token_cost: None,
                    rate_limited: true,
                    authority_did: None,
                    indexed: true,
                },
            )
            .await
            .unwrap();

        let seen = std::sync::Mutex::new(Vec::new());
        let plan = track_declared(
            &lexicons,
            &db,
            DatabaseBackend::Sqlite,
            &ids(&["at.example.bad", "at.example.mine", "at.example.good"]),
            |nsid| {
                seen.lock().unwrap().push(nsid.clone());
                async move {
                    if nsid == "at.example.bad" {
                        Err(AppError::BadRequest("unresolvable".into()))
                    } else {
                        Ok(stub_tracked())
                    }
                }
            },
        )
        .await
        .unwrap();

        assert_eq!(
            *seen.lock().unwrap(),
            ids(&["at.example.bad", "at.example.good"]),
            "the failure came first and the next id was still tried; the manual id never reached the tracker"
        );
        assert_eq!(plan.owned_by_dashboard, ids(&["at.example.mine"]));
    }
}
