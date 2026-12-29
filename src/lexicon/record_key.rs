//! A record lexicon's `key`: the record keys its records may have.
//!
//! A `literal:` key is enforced: a create or update at any other key is
//! refused. A `tid` or `nsid` key is checked, and a mismatch is counted and
//! logged but let through for now. Deletes are never checked.

use std::collections::HashMap;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use crate::AppState;
use crate::event_log::{EventLog, Severity, log_event};

/// How often one collection's mismatches are logged.
const REPORT_EVERY: Duration = Duration::from_secs(600);

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum KeyRule {
    Any,
    Tid,
    Nsid,
    Literal(String),
}

impl KeyRule {
    /// The rule a lexicon's `key` names. One HappyView doesn't know, or none,
    /// admits any key.
    pub fn parse(key: Option<&str>) -> Self {
        match key {
            Some("tid") => Self::Tid,
            Some("nsid") => Self::Nsid,
            Some(key) => match key.strip_prefix("literal:") {
                Some(literal) => Self::Literal(literal.to_string()),
                None => Self::Any,
            },
            None => Self::Any,
        }
    }

    fn name(&self) -> String {
        match self {
            Self::Any => "any".into(),
            Self::Tid => "tid".into(),
            Self::Nsid => "nsid".into(),
            Self::Literal(literal) => format!("literal:{literal}"),
        }
    }
}

/// What a create or update at `rkey` does under a rule. `None` is a key
/// the PDS picks, which is a TID.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum KeyVerdict {
    Fits,
    /// Not stored or written.
    Refused,
    /// Let through, and counted.
    Noted,
}

pub fn verdict(rule: &KeyRule, rkey: Option<&str>) -> KeyVerdict {
    let fits = match (rule, rkey) {
        (KeyRule::Any, _) => true,
        (KeyRule::Literal(literal), rkey) => {
            return if rkey == Some(literal.as_str()) {
                KeyVerdict::Fits
            } else {
                KeyVerdict::Refused
            };
        }
        (KeyRule::Tid, None) => true,
        (KeyRule::Tid, Some(rkey)) => crate::spaces::oplog::is_tid(rkey),
        (KeyRule::Nsid, None) => false,
        (KeyRule::Nsid, Some(rkey)) => happyview_nsid::validate_nsid(rkey).is_ok(),
    };
    if fits {
        KeyVerdict::Fits
    } else {
        KeyVerdict::Noted
    }
}

/// When each collection last logged a mismatch, and how many since.
#[derive(Default)]
pub struct KeyMismatches(Mutex<HashMap<String, (Instant, u64)>>);

impl KeyMismatches {
    /// Counts one mismatch of `collection` at `now`. How many to report,
    /// this one included, when a report is due.
    fn note(&self, collection: &str, now: Instant) -> Option<u64> {
        let mut seen = self.0.lock().unwrap_or_else(|e| e.into_inner());
        if let Some((last, since)) = seen.get_mut(collection)
            && now.duration_since(*last) < REPORT_EVERY
        {
            *since += 1;
            return None;
        }
        let count = seen.get(collection).map_or(0, |(_, since)| *since) + 1;
        seen.insert(collection.to_string(), (now, 0));
        Some(count)
    }
}

/// Checks a create or update of `collection` at `rkey` against its lexicon's
/// `key`, counting and logging a mismatch. `Err` says why it is refused.
pub async fn check(
    state: &AppState,
    did: &str,
    collection: &str,
    rkey: Option<&str>,
) -> Result<(), String> {
    let Some(rule) = state.lexicons.record_key_rule(collection) else {
        return Ok(());
    };
    let verdict = verdict(&rule, rkey);
    if verdict == KeyVerdict::Fits {
        return Ok(());
    }
    let refused = verdict == KeyVerdict::Refused;
    let shown = match rkey {
        Some(rkey) if crate::xrpc::validate::is_record_key(rkey) => rkey,
        Some(_) => "(not a valid record key)",
        None => "(chosen by the PDS)",
    };
    if let Some(count) = state.key_mismatches.note(collection, Instant::now()) {
        tracing::warn!(
            collection,
            rkey = shown,
            expected = %rule.name(),
            count,
            refused,
            "record key doesn't match its lexicon's key"
        );
        log_event(
            &state.db,
            EventLog {
                event_type: "record.key_mismatch".to_string(),
                severity: Severity::Warn,
                actor_did: None,
                subject: Some(match did {
                    "" => format!("{collection}/{shown}"),
                    did => format!("at://{did}/{collection}/{shown}"),
                }),
                detail: serde_json::json!({
                    "collection": collection,
                    "rkey": shown,
                    "expected": rule.name(),
                    "count": count,
                    "refused": refused,
                }),
            },
            state.db_backend,
        )
        .await;
    }
    match (refused, &rule) {
        (true, KeyRule::Literal(literal)) => Err(format!(
            "a {collection} record's key must be {literal:?}, as its lexicon says, not {shown:?}"
        )),
        _ => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_key_names_its_rule() {
        assert_eq!(KeyRule::parse(Some("tid")), KeyRule::Tid);
        assert_eq!(KeyRule::parse(Some("nsid")), KeyRule::Nsid);
        assert_eq!(
            KeyRule::parse(Some("literal:self")),
            KeyRule::Literal("self".into())
        );
        assert_eq!(KeyRule::parse(Some("any")), KeyRule::Any);
        assert_eq!(KeyRule::parse(Some("something-new")), KeyRule::Any);
        assert_eq!(KeyRule::parse(None), KeyRule::Any);
    }

    #[test]
    fn a_literal_key_is_refused_anywhere_else() {
        let rule = KeyRule::Literal("self".into());
        assert_eq!(verdict(&rule, Some("self")), KeyVerdict::Fits);
        assert_eq!(verdict(&rule, Some("other")), KeyVerdict::Refused);
        assert_eq!(verdict(&rule, None), KeyVerdict::Refused);
    }

    #[test]
    fn tid_and_nsid_mismatches_are_noted() {
        assert_eq!(
            verdict(&KeyRule::Tid, Some("3jzfcijpj2z2a")),
            KeyVerdict::Fits
        );
        assert_eq!(verdict(&KeyRule::Tid, None), KeyVerdict::Fits);
        assert_eq!(verdict(&KeyRule::Tid, Some("self")), KeyVerdict::Noted);
        assert_eq!(
            verdict(&KeyRule::Nsid, Some("com.example.thing")),
            KeyVerdict::Fits
        );
        assert_eq!(verdict(&KeyRule::Nsid, Some("self")), KeyVerdict::Noted);
        assert_eq!(verdict(&KeyRule::Nsid, None), KeyVerdict::Noted);
        assert_eq!(verdict(&KeyRule::Any, Some("anything")), KeyVerdict::Fits);
    }

    #[test]
    fn mismatches_are_reported_once_an_interval_with_a_count() {
        let seen = KeyMismatches::default();
        let start = Instant::now();
        assert_eq!(seen.note("a", start), Some(1));
        assert_eq!(seen.note("a", start + Duration::from_secs(1)), None);
        assert_eq!(seen.note("a", start + Duration::from_secs(2)), None);
        assert_eq!(seen.note("b", start), Some(1));
        assert_eq!(seen.note("a", start + REPORT_EVERY), Some(3));
    }
}
