//! What each instance keeps in memory in front of the database: the policies,
//! recently read answers, and the misses being filled.

use std::collections::HashMap;
use std::num::NonZeroUsize;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use futures_util::future::{BoxFuture, FutureExt, Shared};

use crate::AppState;

use super::store::Entry;
use super::{CacheKey, CachePolicy, Nsid};

/// How long policies read from the database are used before being read
/// again, which is how long a change made on another instance takes here.
const POLICIES_FRESH: Duration = Duration::from_secs(5);
/// How long an answer read from the database is served from memory, which
/// bounds how long an invalidation on another instance takes to reach this one.
const LOCAL_FRESH: Duration = Duration::from_secs(5);
const LOCAL_ENTRIES: usize = 256;
const LOCAL_BYTES: usize = 32 * 1024 * 1024;

struct Policies {
    read_at: Instant,
    by_nsid: HashMap<String, Arc<CachePolicy>>,
}

/// An answer a miss produced, shared with every request that waited on it.
#[derive(Debug, Clone)]
pub(crate) struct Filled {
    pub status: axum::http::StatusCode,
    pub headers: axum::http::HeaderMap,
    pub body: bytes::Bytes,
    pub generated_at: Option<i64>,
}

pub(crate) type Flight = Shared<BoxFuture<'static, Arc<Filled>>>;

struct Local {
    entry: Arc<Entry>,
    loaded_at: Instant,
}

struct Lru {
    entries: lru::LruCache<(Nsid, CacheKey), Local>,
    bytes: usize,
}

pub struct XrpcCaches {
    policies: arc_swap::ArcSwapOption<Policies>,
    reading: tokio::sync::Mutex<()>,
    lru: Mutex<Lru>,
    flights: Mutex<HashMap<(Nsid, CacheKey), Flight>>,
}

impl Default for XrpcCaches {
    fn default() -> Self {
        Self {
            policies: arc_swap::ArcSwapOption::empty(),
            reading: tokio::sync::Mutex::new(()),
            lru: Mutex::new(Lru {
                entries: lru::LruCache::new(
                    NonZeroUsize::new(LOCAL_ENTRIES).expect("a nonzero capacity"),
                ),
                bytes: 0,
            }),
            flights: Mutex::new(HashMap::new()),
        }
    }
}

impl XrpcCaches {
    /// The policy caching `nsid`, if any. A failed read keeps the policies
    /// last read rather than turning caching off.
    pub async fn policy(&self, state: &AppState, nsid: &str) -> Option<Arc<CachePolicy>> {
        if let Some(policies) = self.fresh_policies() {
            return policies.by_nsid.get(nsid).cloned();
        }
        let _reading = self.reading.lock().await;
        if let Some(policies) = self.fresh_policies() {
            return policies.by_nsid.get(nsid).cloned();
        }
        let by_nsid = match super::policy::list(&state.db, state.db_backend).await {
            Ok(list) => list
                .into_iter()
                .map(|p| (p.nsid.to_string(), Arc::new(p)))
                .collect(),
            Err(e) => {
                tracing::warn!(error = %e, "XRPC caches: failed to read policies");
                self.policies
                    .load_full()
                    .map(|old| old.by_nsid.clone())
                    .unwrap_or_default()
            }
        };
        let policies = Arc::new(Policies {
            read_at: Instant::now(),
            by_nsid,
        });
        self.policies.store(Some(policies.clone()));
        policies.by_nsid.get(nsid).cloned()
    }

    fn fresh_policies(&self) -> Option<Arc<Policies>> {
        self.policies
            .load_full()
            .filter(|p| p.read_at.elapsed() < POLICIES_FRESH)
    }

    /// Forget the policies and every answer held for `nsid`, after a change
    /// made on this instance.
    pub fn forget(&self, nsid: &Nsid) {
        self.policies.store(None);
        self.forget_entries(nsid, None);
    }

    pub(crate) fn forget_entries(&self, nsid: &Nsid, key: Option<&CacheKey>) {
        let mut lru = self.lru.lock().expect("XRPC cache lock");
        let doomed: Vec<(Nsid, CacheKey)> = lru
            .entries
            .iter()
            .filter(|((n, k), _)| n == nsid && key.is_none_or(|key| key == k))
            .map(|(id, _)| id.clone())
            .collect();
        for id in doomed {
            if let Some(local) = lru.entries.pop(&id) {
                lru.bytes -= local.entry.body.len();
            }
        }
    }

    pub(crate) fn get(&self, nsid: &Nsid, key: &CacheKey) -> Option<Arc<Entry>> {
        let mut lru = self.lru.lock().expect("XRPC cache lock");
        let id = (nsid.clone(), key.clone());
        match lru.entries.get(&id) {
            Some(local) if local.loaded_at.elapsed() < LOCAL_FRESH => Some(local.entry.clone()),
            Some(_) => {
                if let Some(local) = lru.entries.pop(&id) {
                    lru.bytes -= local.entry.body.len();
                }
                None
            }
            None => None,
        }
    }

    pub(crate) fn put(&self, nsid: &Nsid, entry: Arc<Entry>) {
        let size = entry.body.len();
        if size > LOCAL_BYTES {
            return;
        }
        let mut lru = self.lru.lock().expect("XRPC cache lock");
        let id = (nsid.clone(), entry.key.clone());
        let local = Local {
            entry,
            loaded_at: Instant::now(),
        };
        if let Some((_, old)) = lru.entries.push(id, local) {
            lru.bytes -= old.entry.body.len();
        }
        lru.bytes += size;
        while lru.bytes > LOCAL_BYTES {
            match lru.entries.pop_lru() {
                Some((_, old)) => lru.bytes -= old.entry.body.len(),
                None => break,
            }
        }
    }

    /// The miss being filled for `key`, or `start`'s, which every later
    /// request for the key waits on until it finishes.
    pub(crate) fn flight(
        &self,
        nsid: &Nsid,
        key: &CacheKey,
        start: impl FnOnce() -> BoxFuture<'static, Arc<Filled>>,
    ) -> Flight {
        let mut flights = self.flights.lock().expect("XRPC cache lock");
        flights
            .entry((nsid.clone(), key.clone()))
            .or_insert_with(|| start().shared())
            .clone()
    }

    pub(crate) fn land(&self, nsid: &Nsid, key: &CacheKey) {
        self.flights
            .lock()
            .expect("XRPC cache lock")
            .remove(&(nsid.clone(), key.clone()));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    #[tokio::test]
    async fn requests_for_one_key_share_one_fill() {
        let caches = XrpcCaches::default();
        let nsid = Nsid::parse("com.example.getThing").unwrap();
        let key = super::super::CacheParams::declared(&HashMap::new(), None).key();
        let started = Arc::new(AtomicUsize::new(0));
        let (release, released) = tokio::sync::oneshot::channel::<()>();
        let released = Arc::new(tokio::sync::Mutex::new(Some(released)));

        let start = || {
            let started = started.clone();
            let released = released.clone();
            move || {
                async move {
                    started.fetch_add(1, Ordering::SeqCst);
                    if let Some(rx) = released.lock().await.take() {
                        let _ = rx.await;
                    }
                    Arc::new(Filled {
                        status: axum::http::StatusCode::OK,
                        headers: Default::default(),
                        body: bytes::Bytes::from_static(b"{}"),
                        generated_at: None,
                    })
                }
                .boxed()
            }
        };
        let first = caches.flight(&nsid, &key, start());
        let second = caches.flight(&nsid, &key, start());
        let waiting = tokio::spawn(async move { tokio::join!(first, second) });
        tokio::task::yield_now().await;
        release.send(()).unwrap();
        let (a, b) = waiting.await.unwrap();
        assert!(Arc::ptr_eq(&a, &b));
        assert_eq!(started.load(Ordering::SeqCst), 1);

        caches.land(&nsid, &key);
        let third = caches.flight(&nsid, &key, start());
        third.await;
        assert_eq!(started.load(Ordering::SeqCst), 2);
    }
}
