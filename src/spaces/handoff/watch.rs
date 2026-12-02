//! The background pass over handed-off spaces, once a minute:
//!
//! - sends queued writer removals to each space's new host;
//! - keeps this instance's sync credential fresh and reads the space's
//!   writer set from the new host, syncing each repo that advanced;
//! - watches each space's DID: every five minutes for the 72 hours after the
//!   switch, in which a rotation key above the target's can still undo it,
//!   then daily. An operation this instance didn't sign, or one that points
//!   the DID somewhere else, raises an alert; one that points it back here
//!   hosts the space here again.

use std::time::Duration;

use crate::AppState;
use crate::error::AppError;
use crate::spaces::handoff::{job, store, syncer};

/// Who the watcher acts as in the audit log.
const WATCHER: &str = "happyview:handoff-watcher";
const TICK: Duration = Duration::from_secs(60);
const CLOSE_WATCH: chrono::Duration = chrono::Duration::minutes(5);
const LOOSE_WATCH: chrono::Duration = chrono::Duration::days(1);

pub async fn run(state: AppState) {
    let mut tick = tokio::time::interval(TICK);
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        tick.tick().await;
        pass(&state).await;
    }
}

pub async fn pass(state: &AppState) {
    super::writers::drain(state).await;
    let handoffs = match store::switched(state).await {
        Ok(h) => h,
        Err(e) => {
            tracing::warn!(error = %e, "couldn't list handed-off spaces");
            return;
        }
    };
    for handoff in handoffs {
        let Ok(Some(space)) =
            crate::spaces::db::get_space(&state.db, state.db_backend, &handoff.space_id).await
        else {
            continue;
        };
        if let Err(e) = watch_did(state, &handoff, &space).await {
            tracing::warn!(space = %space.id, error = %e, "couldn't watch a handed-off space's DID");
        }
        if handoff.state == store::COMPLETED
            && let Err(e) = syncer::poll(state, &handoff, &space).await
        {
            tracing::warn!(space = %space.id, error = %e, "couldn't sync a handed-off space");
        }
    }
}

fn due(watched_at: Option<&str>, watch_until: Option<&str>) -> bool {
    let now = chrono::Utc::now();
    let close = watch_until
        .and_then(|w| chrono::DateTime::parse_from_rfc3339(w).ok())
        .is_some_and(|w| w > now);
    let every = if close { CLOSE_WATCH } else { LOOSE_WATCH };
    watched_at
        .and_then(|w| chrono::DateTime::parse_from_rfc3339(w).ok())
        .is_none_or(|w| now - w.with_timezone(&chrono::Utc) >= every)
}

/// What about the DID's operation in effect needs an operator, if anything.
pub fn concern(
    current: &serde_json::Value,
    ours: Option<&serde_json::Value>,
    target_url: &str,
) -> Option<String> {
    if !job::points_at(current, target_url) {
        let endpoint = current["services"]["atproto_pds"]["endpoint"]
            .as_str()
            .unwrap_or("nowhere");
        return Some(format!(
            "the space's DID now points at {endpoint}, not the host it was handed to"
        ));
    }
    match ours {
        Some(ours) if strip_sig(ours) == strip_sig(current) => None,
        _ => Some("the space's DID was changed by an operation this instance didn't sign".into()),
    }
}

fn strip_sig(op: &serde_json::Value) -> serde_json::Value {
    let mut op = op.clone();
    if let Some(o) = op.as_object_mut() {
        o.remove("sig");
    }
    op
}

async fn watch_did(
    state: &AppState,
    handoff: &store::Handoff,
    space: &crate::spaces::types::Space,
) -> Result<(), AppError> {
    let (watched_at, watched_head) = store::watched(state, &handoff.id).await?;
    if !due(watched_at.as_deref(), handoff.watch_until.as_deref()) {
        return Ok(());
    }
    let (cid, current) = crate::spaces::identity::current_head(state, &space.did).await?;
    // The DID points here again: a rotation key above the target's undid the
    // hand-off. The space is hosted here again, with nothing to sign.
    if job::points_at(&current, &state.config.public_url) {
        job::alert(
            state,
            space,
            "the space's DID points at this instance again; hosting it here",
        )
        .await;
        return super::control::undelegate(state, WATCHER, space).await;
    }
    if watched_head.as_deref() != Some(cid.as_str()) {
        let ours = match &handoff.plc_op_id {
            Some(id) => store::submitted_operation(state, id).await?,
            None => None,
        };
        if let Some(concern) = concern(&current, ours.as_ref(), &handoff.target_pds) {
            job::alert(state, space, &concern).await;
        }
    }
    store::set_watched(state, &handoff.id, &cid).await
}

#[cfg(test)]
mod tests {
    use super::*;

    fn op(endpoint: &str, sig: &str) -> serde_json::Value {
        serde_json::json!({
            "type": "plc_operation",
            "services": { "atproto_pds": { "type": "AtprotoPersonalDataServer", "endpoint": endpoint } },
            "sig": sig,
        })
    }

    #[test]
    fn our_own_operation_raises_nothing() {
        let ours = op("https://pds.example", "a");
        assert_eq!(concern(&ours, Some(&ours), "https://pds.example"), None);
    }

    #[test]
    fn an_operation_we_didnt_sign_raises_an_alert() {
        let ours = op("https://pds.example", "a");
        let mut theirs = op("https://pds.example", "b");
        theirs["rotationKeys"] = serde_json::json!(["did:key:zSomeoneElse"]);
        assert!(concern(&theirs, Some(&ours), "https://pds.example").is_some());
    }

    #[test]
    fn pointing_elsewhere_raises_an_alert() {
        let ours = op("https://pds.example", "a");
        let back = op("https://hv.example", "c");
        assert!(
            concern(&back, Some(&ours), "https://pds.example")
                .unwrap()
                .contains("hv.example")
        );
    }

    #[test]
    fn close_then_daily() {
        let now = chrono::Utc::now();
        let ago = |m: i64| (now - chrono::Duration::minutes(m)).to_rfc3339();
        let later = (now + chrono::Duration::hours(1)).to_rfc3339();
        let past = (now - chrono::Duration::hours(1)).to_rfc3339();
        assert!(due(None, Some(&later)));
        assert!(!due(Some(&ago(2)), Some(&later)));
        assert!(due(Some(&ago(6)), Some(&later)));
        assert!(!due(Some(&ago(6)), Some(&past)));
        assert!(due(Some(&ago(60 * 25)), Some(&past)));
    }
}
