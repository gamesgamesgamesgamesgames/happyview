use std::collections::HashMap;
use std::sync::Arc;

use axum::body::Body;
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use futures_util::FutureExt;
use serde_json::Value;

use crate::AppState;
use crate::error::AppError;
use crate::lexicon::ParsedLexicon;

use super::local::Filled;
use super::policy::Params;
use super::store::{CacheStore, Entry, SqlStore};
use super::{CacheParams, CachePolicy, CacheStatus, now_millis};

/// How often a read moves an entry's `last_read_at` on. Reads in between
/// don't write, so a hot entry costs one write a minute.
const TOUCH_EVERY_MS: i64 = 60_000;

/// Answer a cached query: from the cache when it holds a servable answer,
/// otherwise by running the query once for everyone asking.
pub async fn serve(
    state: &AppState,
    policy: &CachePolicy,
    params: &HashMap<String, Value>,
    lexicon: &ParsedLexicon,
) -> Result<Response, AppError> {
    let params = CacheParams::declared(params, lexicon.parameters.as_ref());
    let key = params.key();
    let nsid = &policy.nsid;
    let settings = &policy.settings;
    let now = now_millis();

    if let Some(entry) = state.xrpc_caches.get(nsid, &key)
        && now - entry.generated_at < settings.ttl_ms()
    {
        return Ok(answer(&entry, CacheStatus::Hit, settings.ttl_ms(), now));
    }

    let store = SqlStore::new(&state.db, state.db_backend);
    if let Some(entry) = store.get(nsid, &key).await? {
        let age = now - entry.generated_at;
        if age < settings.servable_ms() {
            if now - entry.last_read_at >= TOUCH_EVERY_MS
                && let Err(e) = store.touch(nsid, &key, now).await
            {
                tracing::warn!(nsid = %nsid, error = %e, "XRPC cache: failed to record a read");
            }
            let entry = Arc::new(entry);
            if age < settings.ttl_ms() {
                state.xrpc_caches.put(nsid, entry.clone());
                return Ok(answer(&entry, CacheStatus::Hit, settings.ttl_ms(), now));
            }
            super::refresh::refresh_stale(state, policy, &params, now).await;
            return Ok(answer(&entry, CacheStatus::Stale, settings.ttl_ms(), now));
        }
    }

    let start = {
        let state = state.clone();
        let policy = policy.clone();
        let lexicon = lexicon.clone();
        let params = params.clone();
        move || {
            let task = tokio::spawn(async move {
                let _landing = Landing(&state, &policy.nsid, params.key());
                Arc::new(fill(&state, &policy, &lexicon, &params).await)
            });
            async move {
                match task.await {
                    Ok(filled) => filled,
                    Err(e) => {
                        Arc::new(failed(AppError::Internal(format!("XRPC cache: {e}"))).await)
                    }
                }
            }
            .boxed()
        }
    };
    let filled = state.xrpc_caches.flight(nsid, &key, start).await;
    let mut response = Response::builder()
        .status(filled.status)
        .body(Body::from(filled.body.clone()))
        .map_err(|e| AppError::Internal(format!("XRPC cache: {e}")))?;
    *response.headers_mut() = filled.headers.clone();
    if let Some(generated_at) = filled.generated_at {
        cache_headers(
            response.headers_mut(),
            generated_at,
            settings.ttl_ms(),
            now_millis(),
        );
    }
    status_header(response.headers_mut(), CacheStatus::Miss);
    Ok(response)
}

/// Ends a miss's flight however its fill ends, so a fill that panicked isn't
/// the answer every later request for its key waits on.
struct Landing<'a>(&'a AppState, &'a super::Nsid, super::CacheKey);

impl Drop for Landing<'_> {
    fn drop(&mut self) {
        self.0.xrpc_caches.land(self.1, &self.2);
    }
}

/// Run the query anonymously and store a successful answer.
async fn fill(
    state: &AppState,
    policy: &CachePolicy,
    lexicon: &ParsedLexicon,
    params: &CacheParams,
) -> Filled {
    let (status, headers, body) = match run(state, lexicon, params).await {
        Ok(ran) => ran,
        Err(e) => return failed(e).await,
    };
    let generated_at = match store_answer(state, policy, lexicon, params, status, &headers, &body)
        .await
    {
        Ok(Ok(at)) => Some(at),
        Ok(Err(NotKept::TooLarge(size))) => {
            tracing::warn!(nsid = %policy.nsid, size, "XRPC cache: an answer is over max_body_bytes, so it is not kept");
            None
        }
        Ok(Err(_)) => None,
        Err(e) => {
            tracing::warn!(nsid = %policy.nsid, error = %e, "XRPC cache: failed to store an answer");
            None
        }
    };
    Filled {
        status,
        headers,
        body,
        generated_at,
    }
}

/// Run the cached query with no caller.
pub(super) async fn run(
    state: &AppState,
    lexicon: &ParsedLexicon,
    params: &CacheParams,
) -> Result<(StatusCode, HeaderMap, bytes::Bytes), AppError> {
    let response =
        crate::xrpc::query::run_query(state, &lexicon.id, &params.to_map(), lexicon, None).await?;
    let (parts, body) = response.into_parts();
    let body = axum::body::to_bytes(body, usize::MAX)
        .await
        .map_err(|e| AppError::Internal(format!("failed to read a query's answer: {e}")))?;
    Ok((parts.status, parts.headers, body))
}

/// Why an answer wasn't stored.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum NotKept {
    Status(StatusCode),
    NotAnObject,
    TooLarge(usize),
}

impl std::fmt::Display for NotKept {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            NotKept::Status(status) => write!(f, "the query answered {status}"),
            NotKept::NotAnObject => f.write_str("the query's answer is not a JSON object"),
            NotKept::TooLarge(size) => write!(f, "the answer is {size} bytes, over max_body_bytes"),
        }
    }
}

/// Store an answer worth keeping: a 200 JSON object within the policy's
/// size. Returns when it was stored.
pub(super) async fn store_answer(
    state: &AppState,
    policy: &CachePolicy,
    lexicon: &ParsedLexicon,
    params: &CacheParams,
    status: StatusCode,
    headers: &HeaderMap,
    body: &bytes::Bytes,
) -> Result<Result<i64, NotKept>, AppError> {
    let nsid = &policy.nsid;
    if status != StatusCode::OK {
        return Ok(Err(NotKept::Status(status)));
    }
    if body.len() as i64 > policy.settings.max_body_bytes {
        return Ok(Err(NotKept::TooLarge(body.len())));
    }
    if !serde_json::from_slice::<Value>(body).is_ok_and(|v| v.is_object()) {
        return Ok(Err(NotKept::NotAnObject));
    }
    let content_type = headers
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("application/json")
        .to_string();
    let store = SqlStore::new(&state.db, state.db_backend);
    let at = now_millis();
    store.put(nsid, params, body, &content_type, at).await?;
    store
        .evict(nsid, policy.settings.max_keys(Params::of(lexicon)))
        .await?;
    state.xrpc_caches.forget_entries(nsid, Some(&params.key()));
    Ok(Ok(at))
}

async fn failed(error: AppError) -> Filled {
    let (parts, body) = error.into_response().into_parts();
    let body = axum::body::to_bytes(body, usize::MAX)
        .await
        .unwrap_or_default();
    Filled {
        status: parts.status,
        headers: parts.headers,
        body,
        generated_at: None,
    }
}

fn answer(entry: &Entry, status: CacheStatus, ttl_ms: i64, now: i64) -> Response {
    let mut response = (
        StatusCode::OK,
        [(header::CONTENT_TYPE, entry.content_type.as_str())],
        entry.body.clone(),
    )
        .into_response();
    let headers = response.headers_mut();
    if status == CacheStatus::Stale {
        headers.insert(
            header::CACHE_CONTROL,
            HeaderValue::from_static("public, max-age=0"),
        );
        last_modified(headers, entry.generated_at);
    } else {
        cache_headers(headers, entry.generated_at, ttl_ms, now);
    }
    status_header(headers, status);
    response
}

fn cache_headers(headers: &mut HeaderMap, generated_at: i64, ttl_ms: i64, now: i64) {
    let remaining = ((generated_at + ttl_ms - now) / 1000).max(0);
    if let Ok(value) = HeaderValue::from_str(&format!("public, max-age={remaining}")) {
        headers.insert(header::CACHE_CONTROL, value);
    }
    last_modified(headers, generated_at);
}

fn last_modified(headers: &mut HeaderMap, generated_at: i64) {
    let Some(at) = chrono::DateTime::<chrono::Utc>::from_timestamp_millis(generated_at) else {
        return;
    };
    if let Ok(value) = HeaderValue::from_str(&at.format("%a, %d %b %Y %H:%M:%S GMT").to_string()) {
        headers.insert(header::LAST_MODIFIED, value);
    }
}

fn status_header(headers: &mut HeaderMap, status: CacheStatus) {
    headers.insert(
        CacheStatus::HEADER,
        HeaderValue::from_static(status.as_str()),
    );
}
