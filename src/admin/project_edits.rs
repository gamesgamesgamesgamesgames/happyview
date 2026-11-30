//! Which admin writes go to the deployed project's files rather than to a
//! dashboard row.

use std::path::Path;

use crate::AppState;
use crate::catalog::CatalogError;
use crate::error::AppError;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Owner {
    /// A dashboard row, or nothing yet: the write is a row.
    Dashboard,
    /// The deployed project: the write is an edit to its files.
    Project,
}

/// The refusal for a resource whose file is on this instance's disk.
fn from_disk(path: &Path) -> AppError {
    AppError::Conflict(format!(
        "defined by {} in the project this instance serves from disk (HAPPYVIEW_PROJECT); change that file instead",
        crate::catalog::path_string(path)
    ))
}

fn owner(state: &AppState, writable: Result<(), CatalogError>) -> Result<Owner, AppError> {
    match writable {
        Ok(()) => Ok(Owner::Dashboard),
        Err(CatalogError::ProjectOwned { path }) => {
            if crate::project::deploy::serves_deployed_project(state) {
                Ok(Owner::Project)
            } else {
                Err(from_disk(&path))
            }
        }
        Err(e) => Err(e.into()),
    }
}

pub(super) fn lexicon(state: &AppState, id: &str) -> Result<Owner, AppError> {
    owner(state, state.lexicons.check_writable(id))
}

pub(super) fn script(state: &AppState, id: &str) -> Result<Owner, AppError> {
    owner(state, state.scripts.check_writable(id))
}

/// Whether the deployed project declares this network lexicon, after
/// refusing one the boot file declares.
pub(super) fn network_lexicon_declared(state: &AppState, nsid: &str) -> Result<bool, AppError> {
    if crate::project::deploy::boot_file_declares_network_lexicon(state, nsid) {
        return Err(AppError::Conflict(format!(
            "'{nsid}' is declared in the happyview.toml this instance boots from; remove it from that file instead"
        )));
    }
    Ok(crate::project::deploy::deployed_config(state)
        .is_some_and(|c| c.declares_network_lexicon(nsid)))
}

/// The same for a labeler.
pub(super) fn labeler_declared(state: &AppState, did: &str) -> Result<bool, AppError> {
    if state.config.declares_labeler(did) {
        return Err(AppError::Conflict(format!(
            "labeler {did} is declared in the happyview.toml this instance boots from; remove it from that file instead"
        )));
    }
    Ok(crate::project::deploy::deployed_config(state).is_some_and(|c| c.declares_labeler(did)))
}

pub(super) async fn edit(
    state: &AppState,
    edit: crate::project::deploy::edit::ProjectEdit,
    auth: &super::auth::UserAuth,
) -> Result<crate::project::deploy::edit::EditReport, AppError> {
    let did = auth.did.as_str();
    let may_backfill = auth.has(super::permissions::Permission::BackfillCreate);
    let report = crate::project::deploy::edit::edit(state, &edit, did, may_backfill).await?;
    crate::event_log::log_event(
        &state.db,
        crate::event_log::EventLog {
            event_type: "project.edited".to_string(),
            severity: crate::event_log::Severity::Info,
            actor_did: Some(did.to_string()),
            subject: Some(report.sha256.clone()),
            detail: serde_json::json!({
                "edited": report.edited,
                "changes": report.changes,
            }),
        },
        state.db_backend,
    )
    .await;
    Ok(report)
}
