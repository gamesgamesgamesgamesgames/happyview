//! Moving a space whose DID this instance created to another PDS, with this
//! instance kept as its managing app (HAP-588 phase c).
//!
//! The space keeps its DID and every `at:space/<did>/…` address. Its DID
//! becomes an account on the other PDS, which hosts the space; this instance
//! answers that host's `checkAccess` from the member list it keeps, and keeps
//! indexing the space as a syncer.
//!
//! [`crate::spaces::authority::Hosting`] records where the space stands:
//! `hosted`, `handing_off` (still hosted here, taking no writes) or
//! `delegated` (hosted elsewhere).

pub mod control;
pub mod job;
pub mod store;
pub mod syncer;
pub mod target;
pub mod watch;
pub mod writers;

use crate::AppState;
use crate::error::AppError;
use crate::spaces::types::Space;

/// A space switched to its new host: its DID points there and this instance
/// is its managing app.
pub const EVENT_SWITCHED: &str = "space_handoff.switched";
/// Something about a handed-off space needs an operator's look.
pub const EVENT_ALERT: &str = "space_handoff.alert";

/// Undo the freeze of a hand-off that never reached its PLC operation: the
/// space is hosted here again, and its published records come back.
pub async fn undo_freeze(state: &AppState, handoff_id: &str) -> Result<(), AppError> {
    let Some(handoff) = store::get(state, handoff_id).await? else {
        return Ok(());
    };
    crate::db::query(&crate::db::adapt_sql(
        "UPDATE happyview_space_authorities SET hosting = 'hosted', updated_at = ? WHERE did = ? AND hosting = 'handing_off'",
        state.db_backend,
    ))
    .bind(crate::db::now_rfc3339())
    .bind(&handoff.did)
    .execute(&state.db)
    .await
    .map_err(|e| AppError::Internal(format!("failed to unfreeze a space: {e}")))?;
    crate::spaces::publish::sync(state, &handoff.space_id, crate::spaces::publish::Scope::All).await
}

/// Drop the notification registrations this instance held for a space it no
/// longer hosts. A syncer that sees the DID's `#atproto_pds` change
/// re-authorizes with the new host, which registers it there.
pub async fn expire_registrations(state: &AppState, space: &Space) {
    let registrations = match crate::spaces::db::list_notify_registrations(
        &state.db,
        state.db_backend,
        &space.id,
    )
    .await
    {
        Ok(r) => r,
        Err(e) => {
            tracing::warn!(space = %space.id, error = %e, "couldn't list a handed-off space's registrations");
            return;
        }
    };
    for registration in registrations {
        if let Err(e) = crate::spaces::db::delete_notify_registration(
            &state.db,
            state.db_backend,
            &registration.id,
        )
        .await
        {
            tracing::warn!(space = %space.id, error = %e, "couldn't drop a handed-off space's registration");
        }
    }
}

#[cfg(test)]
mod flow_tests;
#[cfg(test)]
mod tests;
