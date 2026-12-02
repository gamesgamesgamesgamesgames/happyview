//! Answers the admin lists show beside each row that are too slow to work
//! out on every page load: record counts per collection, and each lexicon
//! authority's `_lexicon` DNS record.

use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use crate::AppState;
use crate::error::AppError;

/// How long a count stays current. An older one is still served while a
/// fresh one is worked out in the background.
const COUNTS_FRESH: Duration = Duration::from_secs(60);
/// How long a DNS answer that named a DID is kept.
const DNS_FOUND_FRESH: Duration = Duration::from_secs(300);
/// How long a DNS answer that named nothing, or failed, is kept: shorter, so
/// a record someone just published shows up soon.
const DNS_MISSING_FRESH: Duration = Duration::from_secs(60);

type Counts = Arc<HashMap<String, i64>>;

/// A DNS answer: the DID the record names, or why there is none.
pub(crate) type DnsAnswer = (Option<String>, Option<String>);

#[derive(Default)]
pub struct ListCaches {
    counts: tokio::sync::Mutex<Option<(Instant, Counts)>>,
    counting: Arc<AtomicBool>,
    dns: std::sync::Mutex<HashMap<String, (Instant, DnsAnswer)>>,
}

impl ListCaches {
    /// Record counts by collection. The first call counts; after that a page
    /// load gets the last counts at once, and a count older than a minute is
    /// redone in the background.
    pub(crate) async fn collection_counts(&self, state: &AppState) -> Result<Counts, AppError> {
        let cached = self.counts.lock().await.clone();
        match cached {
            Some((at, counts)) if at.elapsed() < COUNTS_FRESH => Ok(counts),
            Some((_, counts)) => {
                if !self.counting.swap(true, Ordering::AcqRel) {
                    let state = state.clone();
                    let counting = self.counting.clone();
                    tokio::spawn(async move {
                        let caches = state.list_caches.clone();
                        if let Err(e) = caches.count_now(&state).await {
                            tracing::warn!("could not refresh the collection counts: {e}");
                        }
                        counting.store(false, Ordering::Release);
                    });
                }
                Ok(counts)
            }
            None => self.count_now(state).await,
        }
    }

    async fn count_now(&self, state: &AppState) -> Result<Counts, AppError> {
        let counts: Counts = Arc::new(
            state
                .records
                .count_by_collection()
                .await
                .map_err(|e| AppError::Internal(format!("failed to count by collection: {e:?}")))?
                .into_iter()
                .collect(),
        );
        *self.counts.lock().await = Some((Instant::now(), counts.clone()));
        Ok(counts)
    }

    /// The cached answer for `authority`, while it is current.
    pub(crate) fn dns(&self, authority: &str) -> Option<DnsAnswer> {
        let cache = self.dns.lock().unwrap_or_else(|e| e.into_inner());
        let (at, answer) = cache.get(authority)?;
        let fresh = if answer.0.is_some() {
            DNS_FOUND_FRESH
        } else {
            DNS_MISSING_FRESH
        };
        (at.elapsed() < fresh).then(|| answer.clone())
    }

    pub(crate) fn remember_dns(&self, authority: &str, answer: DnsAnswer) {
        let mut cache = self.dns.lock().unwrap_or_else(|e| e.into_inner());
        cache.insert(authority.to_string(), (Instant::now(), answer));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_dns_answer_is_served_until_it_goes_stale() {
        let caches = ListCaches::default();
        assert_eq!(caches.dns("example.com"), None);
        caches.remember_dns("example.com", (Some("did:plc:a".into()), None));
        assert_eq!(
            caches.dns("example.com"),
            Some((Some("did:plc:a".into()), None))
        );

        // An answer older than its window is not served.
        caches.dns.lock().unwrap().insert(
            "old.example".into(),
            (
                Instant::now() - DNS_MISSING_FRESH - Duration::from_secs(1),
                (None, Some("none".into())),
            ),
        );
        assert_eq!(caches.dns("old.example"), None);
    }
}
