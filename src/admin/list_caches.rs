//! Answers the admin lists show beside each row that are too slow to work
//! out on every page load: record counts per collection, and each lexicon
//! authority's `_lexicon` DNS record.

use std::collections::HashMap;
use std::future::Future;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use crate::AppState;
use crate::error::AppError;
use crate::record_store::CountError;

/// How long a count stays current. Between this and [`COUNTS_MAX_AGE`] the
/// last count is served while a fresh one is worked out in the background.
const COUNTS_FRESH: Duration = Duration::from_secs(60);
/// Past this a count is never served: the caller waits for a fresh one.
const COUNTS_MAX_AGE: Duration = Duration::from_secs(600);
/// How long a DNS answer that named a DID is kept.
const DNS_FOUND_FRESH: Duration = Duration::from_secs(300);
/// How long a DNS answer that named nothing, or failed, is kept: shorter, so
/// a record someone just published shows up soon.
const DNS_MISSING_FRESH: Duration = Duration::from_secs(60);
/// Authorities kept at most. Past it, stale answers are dropped, and if that
/// is not enough, all of them.
const DNS_MAX_ENTRIES: usize = 4096;

type Counts = Arc<HashMap<String, i64>>;

/// A DNS answer: the DID the record names, or why there is none.
pub(crate) type DnsAnswer = (Option<String>, Option<String>);

#[derive(Default)]
pub struct ListCaches {
    /// Held while a count with nothing to serve meanwhile runs, so a burst of
    /// first loads counts once.
    counts: tokio::sync::Mutex<Option<(Instant, Counts)>>,
    refreshing: Arc<AtomicBool>,
    dns: std::sync::Mutex<HashMap<String, (Instant, DnsAnswer)>>,
}

/// Clears the refresh flag however the refresh ends, a panic included.
struct Refreshing(Arc<AtomicBool>);

impl Drop for Refreshing {
    fn drop(&mut self) {
        self.0.store(false, Ordering::Release);
    }
}

impl ListCaches {
    /// Record counts by collection. A count under a minute old is served as
    /// it is. One under ten minutes old is served while a fresh count runs in
    /// the background. Otherwise the caller waits for the count.
    pub(crate) async fn collection_counts(
        self: &Arc<Self>,
        state: &AppState,
    ) -> Result<Counts, AppError> {
        let records = state.records.clone();
        self.counts_with(move || {
            let records = records.clone();
            async move { records.count_by_collection().await }
        })
        .await
        .map_err(|e| super::stats::count_error(state, "count records by collection", e))
    }

    async fn counts_with<F, Fut>(self: &Arc<Self>, count: F) -> Result<Counts, CountError>
    where
        F: Fn() -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Result<Vec<(String, i64)>, CountError>> + Send + 'static,
    {
        let mut cached = self.counts.lock().await;
        match cached.as_ref() {
            Some((at, counts)) if at.elapsed() < COUNTS_FRESH => Ok(counts.clone()),
            Some((at, counts)) if at.elapsed() < COUNTS_MAX_AGE => {
                let counts = counts.clone();
                drop(cached);
                if !self.refreshing.swap(true, Ordering::AcqRel) {
                    let caches = self.clone();
                    tokio::spawn(async move {
                        let _refreshing = Refreshing(caches.refreshing.clone());
                        match count().await {
                            Ok(fresh) => {
                                *caches.counts.lock().await =
                                    Some((Instant::now(), Arc::new(fresh.into_iter().collect())));
                            }
                            Err(e) => {
                                tracing::warn!("could not refresh the collection counts: {e}")
                            }
                        }
                    });
                }
                Ok(counts)
            }
            _ => {
                let counts: Counts = Arc::new(count().await?.into_iter().collect());
                *cached = Some((Instant::now(), counts.clone()));
                Ok(counts)
            }
        }
    }

    /// The cached answer for `authority`, while it is current.
    pub(crate) fn dns(&self, authority: &str) -> Option<DnsAnswer> {
        let cache = self.dns.lock().unwrap_or_else(|e| e.into_inner());
        let (at, answer) = cache.get(authority)?;
        fresh_dns(at, answer).then(|| answer.clone())
    }

    pub(crate) fn remember_dns(&self, authority: &str, answer: DnsAnswer) {
        let mut cache = self.dns.lock().unwrap_or_else(|e| e.into_inner());
        if cache.len() >= DNS_MAX_ENTRIES && !cache.contains_key(authority) {
            cache.retain(|_, (at, answer)| fresh_dns(at, answer));
            if cache.len() >= DNS_MAX_ENTRIES {
                cache.clear();
            }
        }
        cache.insert(authority.to_string(), (Instant::now(), answer));
    }
}

fn fresh_dns(at: &Instant, answer: &DnsAnswer) -> bool {
    let window = if answer.0.is_some() {
        DNS_FOUND_FRESH
    } else {
        DNS_MISSING_FRESH
    };
    at.elapsed() < window
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::AtomicUsize;

    use super::*;

    fn counter(
        calls: Arc<AtomicUsize>,
    ) -> impl Fn() -> std::future::Ready<Result<Vec<(String, i64)>, CountError>> + Send + Sync + 'static
    {
        move || {
            let n = calls.fetch_add(1, Ordering::SeqCst) as i64 + 1;
            std::future::ready(Ok(vec![("a.b.c".to_string(), n)]))
        }
    }

    async fn set_age(caches: &ListCaches, age: Duration, n: i64) {
        *caches.counts.lock().await = Some((
            Instant::now() - age,
            Arc::new(HashMap::from([("a.b.c".to_string(), n)])),
        ));
    }

    #[tokio::test]
    async fn a_fresh_count_is_served_without_counting() {
        let caches = Arc::new(ListCaches::default());
        let calls = Arc::new(AtomicUsize::new(0));
        let first = caches.counts_with(counter(calls.clone())).await.unwrap();
        let again = caches.counts_with(counter(calls.clone())).await.unwrap();
        assert_eq!((first["a.b.c"], again["a.b.c"]), (1, 1));
        assert_eq!(calls.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn a_stale_count_is_served_while_a_fresh_one_runs() {
        let caches = Arc::new(ListCaches::default());
        set_age(&caches, COUNTS_FRESH + Duration::from_secs(1), 7).await;
        let calls = Arc::new(AtomicUsize::new(0));
        let served = caches.counts_with(counter(calls.clone())).await.unwrap();
        assert_eq!(served["a.b.c"], 7, "the stale count, at once");

        for _ in 0..100 {
            if !caches.refreshing.load(Ordering::Acquire) {
                break;
            }
            tokio::task::yield_now().await;
        }
        let refreshed = caches.counts_with(counter(calls.clone())).await.unwrap();
        assert_eq!(refreshed["a.b.c"], 1, "the background count replaced it");
        assert_eq!(calls.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn a_count_past_its_maximum_age_is_never_served() {
        let caches = Arc::new(ListCaches::default());
        set_age(&caches, COUNTS_MAX_AGE + Duration::from_secs(1), 7).await;
        let calls = Arc::new(AtomicUsize::new(0));
        let served = caches.counts_with(counter(calls.clone())).await.unwrap();
        assert_eq!(served["a.b.c"], 1);
    }

    #[tokio::test]
    async fn a_refresh_that_panics_does_not_stop_later_ones() {
        let caches = Arc::new(ListCaches::default());
        set_age(&caches, COUNTS_FRESH + Duration::from_secs(1), 7).await;
        let panicking = || -> std::future::Ready<Result<Vec<(String, i64)>, CountError>> {
            panic!("the count failed badly")
        };
        caches.counts_with(panicking).await.unwrap();
        for _ in 0..100 {
            if !caches.refreshing.load(Ordering::Acquire) {
                break;
            }
            tokio::task::yield_now().await;
        }
        assert!(!caches.refreshing.load(Ordering::Acquire));
    }

    #[test]
    fn a_dns_answer_is_served_until_it_goes_stale() {
        let caches = ListCaches::default();
        assert_eq!(caches.dns("example.com"), None);
        caches.remember_dns("example.com", (Some("did:plc:a".into()), None));
        assert_eq!(
            caches.dns("example.com"),
            Some((Some("did:plc:a".into()), None))
        );

        let insert_aged = |name: &str, age: Duration, answer: DnsAnswer| {
            caches
                .dns
                .lock()
                .unwrap()
                .insert(name.into(), (Instant::now() - age, answer));
        };
        // A missing record is looked up again sooner than a found one.
        let between = DNS_MISSING_FRESH + Duration::from_secs(1);
        insert_aged("found.example", between, (Some("did:plc:b".into()), None));
        insert_aged("missing.example", between, (None, Some("no record".into())));
        assert!(caches.dns("found.example").is_some());
        assert_eq!(caches.dns("missing.example"), None);
        insert_aged(
            "old.example",
            DNS_FOUND_FRESH + Duration::from_secs(1),
            (Some("did:plc:c".into()), None),
        );
        assert_eq!(caches.dns("old.example"), None);
    }

    #[test]
    fn the_dns_cache_stays_bounded() {
        let caches = ListCaches::default();
        for i in 0..DNS_MAX_ENTRIES + 10 {
            caches.remember_dns(&format!("a{i}.example"), (Some("did:plc:x".into()), None));
        }
        assert!(caches.dns.lock().unwrap().len() <= DNS_MAX_ENTRIES);
    }
}
