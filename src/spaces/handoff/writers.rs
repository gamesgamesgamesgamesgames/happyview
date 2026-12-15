//! Write access lost in a space that isn't hosted here.
//!
//! Every member change goes through [`crate::spaces::service::readers_before`]
//! and [`crate::spaces::service::revoke_lost_readers`] under the space's lock;
//! they call in here. A change that takes write access from anyone is
//! refused while the space is handing off, since the target is being given
//! the writer set as it stands. Once the space is delegated, each writer lost
//! is queued in the same transaction, and [`drain`] sends `removeWriter` to
//! the new host as the space's account.

use std::collections::HashSet;

use crate::AppState;
use crate::db::{DatabaseBackend, adapt_sql};
use crate::error::AppError;
use crate::spaces::authority::Hosting;

/// The writers of a space not hosted here, from before a member change.
#[derive(Debug, Default)]
pub(crate) struct WritersBefore(Vec<(String, Hosting, HashSet<String>)>);

/// Where `space_id` is hosted, read on `conn`.
pub(crate) async fn hosting_on(
    conn: &mut sqlx::AnyConnection,
    backend: DatabaseBackend,
    space_id: &str,
) -> Result<Hosting, AppError> {
    crate::spaces::hosting::on(conn, backend, space_id).await
}

async fn writers_of(
    conn: &mut sqlx::AnyConnection,
    backend: DatabaseBackend,
    space_id: &str,
) -> Result<HashSet<String>, AppError> {
    Ok(
        crate::spaces::members::resolve_members_on(conn, backend, space_id)
            .await?
            .into_iter()
            .filter(|m| m.access.write)
            .map(|m| m.did)
            .collect(),
    )
}

/// The writers of `space_id` and of each space in `delegating` (which take
/// its members), for those not hosted here.
pub(crate) async fn before(
    conn: &mut sqlx::AnyConnection,
    backend: DatabaseBackend,
    space_id: &str,
    delegating: &[String],
) -> Result<WritersBefore, AppError> {
    let mut out = Vec::new();
    // Each space that takes this one's members is locked before its hosting
    // is read, so a freeze can't land between this read and the change.
    // These are the locks `revoke_lost_readers` takes later in the same
    // transaction, in the same order (the changed space first, then the
    // others sorted), taken earlier. Spaces can take each other's members,
    // so two changes can still lock the same pair in opposite orders, as they
    // already could there; the database then fails one, which is answered as
    // try-again rather than as an error.
    let mut others: Vec<&str> = delegating.iter().map(String::as_str).collect();
    others.sort();
    for id in &others {
        crate::spaces::db::lock_space_for_members(&mut *conn, backend, id)
            .await
            .map_err(|e| {
                if crate::db::is_retryable_write_error(&e) {
                    AppError::Unavailable {
                        code: "TryAgain",
                        message: "the space's members changed at the same moment; try again".into(),
                        retry_after: 1,
                    }
                } else {
                    AppError::Internal(format!("failed to lock a space: {e}"))
                }
            })?;
    }
    for id in std::iter::once(space_id).chain(others) {
        let hosting = hosting_on(conn, backend, id).await?;
        if hosting == Hosting::Hosted {
            continue;
        }
        out.push((
            id.to_string(),
            hosting,
            writers_of(conn, backend, id).await?,
        ));
    }
    Ok(WritersBefore(out))
}

/// Refused while a space is handing off: a change that takes write access.
pub fn handing_off() -> AppError {
    AppError::XrpcError {
        status: axum::http::StatusCode::SERVICE_UNAVAILABLE,
        code: "SpaceMoving",
        message: "this space is moving to another host; try again once it has".into(),
    }
}

/// Compare with `before` after the change, on the same transaction: refuse a
/// lost writer while handing off, queue it once delegated.
pub(crate) async fn after(
    conn: &mut sqlx::AnyConnection,
    backend: DatabaseBackend,
    before: WritersBefore,
) -> Result<(), AppError> {
    for (space_id, hosting, had) in before.0 {
        // A space not hosted here is never deleted here.
        if crate::spaces::db::get_space(&mut *conn, backend, &space_id)
            .await?
            .is_none()
        {
            continue;
        }
        let has = writers_of(conn, backend, &space_id).await?;
        let mut lost: Vec<&String> = had.difference(&has).collect();
        if lost.is_empty() {
            continue;
        }
        if hosting == Hosting::HandingOff {
            return Err(handing_off());
        }
        lost.sort();
        let now = crate::db::now_rfc3339();
        for did in lost {
            crate::db::query(&adapt_sql(
                "INSERT INTO happyview_space_writer_revocations (space_id, did, created_at) VALUES (?, ?, ?) ON CONFLICT (space_id, did) DO NOTHING",
                backend,
            ))
            .bind(&space_id)
            .bind(did)
            .bind(&now)
            .execute(&mut *conn)
            .await
            .map_err(|e| AppError::Internal(format!("failed to queue a writer's removal: {e}")))?;
        }
    }
    Ok(())
}

/// After this many failed sends, a removal raises an alert each time.
const ALERT_AFTER: i64 = 3;

/// Send each queued removal to its space's host. A removal that takes, or
/// whose space is hosted here again, is dropped from the queue.
pub async fn drain(state: &AppState) {
    let rows: Vec<(String, String, i64)> = match crate::db::query_as(&adapt_sql(
        "SELECT space_id, did, attempts FROM happyview_space_writer_revocations ORDER BY created_at LIMIT 100",
        state.db_backend,
    ))
    .fetch_all(&state.db)
    .await
    {
        Ok(rows) => rows,
        Err(e) => {
            tracing::warn!(error = %e, "couldn't read queued writer removals");
            return;
        }
    };
    let mut sessions: std::collections::HashMap<
        String,
        Option<(super::target::Target, super::target::Session)>,
    > = Default::default();
    for (space_id, did, attempts) in rows {
        let Ok(Some(space)) =
            crate::spaces::db::get_space(&state.db, state.db_backend, &space_id).await
        else {
            continue;
        };
        let hosting = crate::spaces::authority::space_hosting(&state.db, state.db_backend, &space)
            .await
            .unwrap_or(Hosting::Delegated);
        let result =
            if hosting == Hosting::Hosted {
                Ok(())
            } else if let Some(creator) = creator_session(state, &space).await {
                // A space moved onto its creator's PDS: removed with the
                // creator's app session, as the move ran.
                match creator {
                Some(session) => session
                    .post(
                        state,
                        "com.atproto.space.removeWriter",
                        &serde_json::json!({ "space": super::job::space_ref(&space), "repo": did }),
                    )
                    .await
                    .map(|_| ()),
                None => Err(AppError::Internal("the creator's app session can't be used".into())),
            }
            } else {
                if !sessions.contains_key(&space_id) {
                    sessions.insert(
                        space_id.clone(),
                        account_session(state, &space_id).await.ok(),
                    );
                }
                match sessions.get(&space_id).and_then(Option::as_ref) {
                    Some((target, session)) => {
                        target
                            .remove_writer(session, &super::job::space_ref(&space), &did)
                            .await
                    }
                    None => Err(AppError::Internal("no session on the space's host".into())),
                }
            };
        let done = match &result {
            Ok(()) => true,
            // The host has no such writer: nothing left to remove.
            Err(AppError::XrpcError { message, .. }) => message.contains("NotFound"),
            Err(_) => false,
        };
        if done {
            let _ = crate::db::query(&adapt_sql(
                "DELETE FROM happyview_space_writer_revocations WHERE space_id = ? AND did = ?",
                state.db_backend,
            ))
            .bind(&space_id)
            .bind(&did)
            .execute(&state.db)
            .await;
            continue;
        }
        let error = result.err().map(|e| e.to_string()).unwrap_or_default();
        let _ = crate::db::query(&adapt_sql(
            "UPDATE happyview_space_writer_revocations SET attempts = attempts + 1, last_error = ? WHERE space_id = ? AND did = ?",
            state.db_backend,
        ))
        .bind(&error)
        .bind(&space_id)
        .bind(&did)
        .execute(&state.db)
        .await;
        if attempts + 1 >= ALERT_AFTER {
            super::job::alert(
                state,
                &space,
                &format!("the space's host hasn't dropped a writer who lost access here: {error}"),
            )
            .await;
        }
    }
}

/// For a space moved onto its creator's PDS, the creator's app session the
/// move ran with (`Some(None)` when it can no longer be used); `None` for any
/// other space.
async fn creator_session(
    state: &AppState,
    space: &crate::spaces::types::Space,
) -> Option<Option<super::legacy::AppSession>> {
    // A read that fails keeps the removal queued, rather than sending it
    // another way.
    let handoff = match super::store::latest(state, &space.id).await {
        Ok(handoff) => handoff?,
        Err(_) => return Some(None),
    };
    let Ok(moved) = super::store::user_move(state, &handoff.id).await else {
        return Some(None);
    };
    if moved.kind != super::store::KIND_USER_AUTHORITY {
        return None;
    }
    let (Some(client), Some(key)) = (moved.api_client_id, moved.dpop_key_id) else {
        return Some(None);
    };
    Some(
        super::legacy::AppSession::load(state, &client, &key, &space.did)
            .await
            .ok()
            .flatten()
            .map(|(s, _)| s),
    )
}

/// A session as the space's account on its host, from its newest hand-off.
async fn account_session(
    state: &AppState,
    space_id: &str,
) -> Result<(super::target::Target, super::target::Session), AppError> {
    let handoff = super::store::latest(state, space_id)
        .await?
        .ok_or_else(|| AppError::Internal("no hand-off".into()))?;
    let target = super::target::Target::open(&handoff.target_pds, &state.config.user_agent).await?;
    let (password, _) = super::store::secrets(state, &handoff.id).await?;
    let session = target.create_session(&handoff.did, &password).await?;
    Ok((target, session))
}
