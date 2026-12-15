//! Where cached answers are kept. Behind a trait so they can move to another
//! store without touching how they are served.

use async_trait::async_trait;
use bytes::Bytes;
use sqlx::AnyPool;

use crate::db::{DatabaseBackend, adapt_sql};
use crate::error::AppError;

use super::{CacheKey, CacheParams, Nsid};

/// One stored answer.
#[derive(Debug, Clone)]
pub struct Entry {
    pub key: CacheKey,
    pub params: CacheParams,
    pub body: Bytes,
    pub content_type: String,
    pub generated_at: i64,
    pub last_read_at: i64,
    pub refresh_requested_at: Option<i64>,
    pub last_error: Option<String>,
    pub last_error_at: Option<i64>,
}

/// An entry without its body, for the admin API.
#[derive(Debug, Clone, serde::Serialize)]
pub struct EntrySummary {
    pub params: serde_json::Value,
    pub size: i64,
    pub content_type: String,
    pub generated_at: i64,
    pub last_read_at: i64,
    pub last_error: Option<String>,
    pub last_error_at: Option<i64>,
}

#[async_trait]
pub trait CacheStore: Send + Sync {
    async fn get(&self, nsid: &Nsid, key: &CacheKey) -> Result<Option<Entry>, AppError>;
    /// Store a fresh answer, clearing the entry's lease and last error.
    async fn put(
        &self,
        nsid: &Nsid,
        params: &CacheParams,
        body: &[u8],
        content_type: &str,
        at: i64,
    ) -> Result<(), AppError>;
    /// Record a failed refresh, keeping the stored answer.
    async fn fail(&self, nsid: &Nsid, key: &CacheKey, error: &str, at: i64)
    -> Result<(), AppError>;
    /// Take the entry's refresh lease until `until`, if no one holds it at
    /// `now`. Only one caller's compare-and-set lands.
    async fn take_lease(
        &self,
        nsid: &Nsid,
        key: &CacheKey,
        now: i64,
        until: i64,
    ) -> Result<bool, AppError>;
    /// Ask a running refresh of these entries to run again.
    async fn request_refresh(
        &self,
        nsid: &Nsid,
        key: Option<&CacheKey>,
        at: i64,
    ) -> Result<(), AppError>;
    async fn touch(&self, nsid: &Nsid, key: &CacheKey, at: i64) -> Result<(), AppError>;
    async fn params(&self, nsid: &Nsid) -> Result<Vec<CacheParams>, AppError>;
    async fn summaries(&self, nsid: &Nsid) -> Result<Vec<EntrySummary>, AppError>;
    async fn count(&self, nsid: &Nsid) -> Result<i64, AppError>;
    /// Remove one entry, or every entry of `nsid`.
    async fn remove(&self, nsid: &Nsid, key: Option<&CacheKey>) -> Result<u64, AppError>;
    /// Remove the least recently read entries past `max_keys`.
    async fn evict(&self, nsid: &Nsid, max_keys: i64) -> Result<u64, AppError>;
    /// Remove the entries last read before `read_before`.
    async fn remove_idle(&self, nsid: &Nsid, read_before: i64) -> Result<u64, AppError>;
}

/// The instance database.
pub struct SqlStore<'a> {
    db: &'a AnyPool,
    backend: DatabaseBackend,
}

impl<'a> SqlStore<'a> {
    pub fn new(db: &'a AnyPool, backend: DatabaseBackend) -> Self {
        Self { db, backend }
    }

    fn sql(&self, sql: &str) -> String {
        adapt_sql(sql, self.backend)
    }
}

fn db_err(what: &'static str) -> impl Fn(sqlx::Error) -> AppError {
    move |e| AppError::Internal(format!("failed to {what}: {e}"))
}

type EntryRow = (
    String,
    String,
    Vec<u8>,
    String,
    i64,
    i64,
    Option<i64>,
    Option<String>,
    Option<i64>,
);

#[async_trait]
impl CacheStore for SqlStore<'_> {
    async fn get(&self, nsid: &Nsid, key: &CacheKey) -> Result<Option<Entry>, AppError> {
        let row: Option<EntryRow> = crate::db::query_as(&self.sql(
            "SELECT params_key, params, body, content_type, generated_at, last_read_at, \
             refresh_requested_at, last_error, last_error_at \
             FROM happyview_xrpc_cache WHERE nsid = ? AND params_key = ?",
        ))
        .bind(nsid.as_str())
        .bind(key.as_str())
        .fetch_optional(self.db)
        .await
        .map_err(db_err("read a cached answer"))?;
        Ok(row.and_then(
            |(
                key,
                params,
                body,
                content_type,
                generated_at,
                last_read_at,
                refresh_requested_at,
                last_error,
                last_error_at,
            )| {
                Some(Entry {
                    key: CacheKey::from_stored(key),
                    params: CacheParams::from_json(&params)?,
                    body: Bytes::from(body),
                    content_type,
                    generated_at,
                    last_read_at,
                    refresh_requested_at,
                    last_error,
                    last_error_at,
                })
            },
        ))
    }

    async fn put(
        &self,
        nsid: &Nsid,
        params: &CacheParams,
        body: &[u8],
        content_type: &str,
        at: i64,
    ) -> Result<(), AppError> {
        crate::db::query(&self.sql(
            "INSERT INTO happyview_xrpc_cache \
               (nsid, params_key, params, body, content_type, generated_at, last_read_at) \
             VALUES (?, ?, ?, ?, ?, ?, ?) \
             ON CONFLICT (nsid, params_key) DO UPDATE SET body = excluded.body, \
               content_type = excluded.content_type, generated_at = excluded.generated_at, \
               refresh_lease_until = NULL, last_error = NULL, last_error_at = NULL",
        ))
        .bind(nsid.as_str())
        .bind(params.key().as_str())
        .bind(params.to_json())
        .bind(body.to_vec())
        .bind(content_type)
        .bind(at)
        .bind(at)
        .execute(self.db)
        .await
        .map_err(db_err("store a cached answer"))?;
        Ok(())
    }

    async fn fail(
        &self,
        nsid: &Nsid,
        key: &CacheKey,
        error: &str,
        at: i64,
    ) -> Result<(), AppError> {
        crate::db::query(&self.sql(
            "UPDATE happyview_xrpc_cache SET last_error = ?, last_error_at = ? \
             WHERE nsid = ? AND params_key = ?",
        ))
        .bind(error)
        .bind(at)
        .bind(nsid.as_str())
        .bind(key.as_str())
        .execute(self.db)
        .await
        .map_err(db_err("record a failed cache refresh"))?;
        Ok(())
    }

    async fn take_lease(
        &self,
        nsid: &Nsid,
        key: &CacheKey,
        now: i64,
        until: i64,
    ) -> Result<bool, AppError> {
        let taken = crate::db::query(&self.sql(
            "UPDATE happyview_xrpc_cache SET refresh_lease_until = ? \
             WHERE nsid = ? AND params_key = ? \
               AND (refresh_lease_until IS NULL OR refresh_lease_until <= ?)",
        ))
        .bind(until)
        .bind(nsid.as_str())
        .bind(key.as_str())
        .bind(now)
        .execute(self.db)
        .await
        .map_err(db_err("take a cache refresh lease"))?
        .rows_affected();
        Ok(taken == 1)
    }

    async fn request_refresh(
        &self,
        nsid: &Nsid,
        key: Option<&CacheKey>,
        at: i64,
    ) -> Result<(), AppError> {
        let query = match key {
            Some(key) => crate::db::query(&self.sql(
                "UPDATE happyview_xrpc_cache SET refresh_requested_at = ? \
                 WHERE nsid = ? AND params_key = ?",
            ))
            .bind(at)
            .bind(nsid.as_str())
            .bind(key.as_str()),
            None => crate::db::query(
                &self
                    .sql("UPDATE happyview_xrpc_cache SET refresh_requested_at = ? WHERE nsid = ?"),
            )
            .bind(at)
            .bind(nsid.as_str()),
        };
        query
            .execute(self.db)
            .await
            .map_err(db_err("request a cache refresh"))?;
        Ok(())
    }

    async fn touch(&self, nsid: &Nsid, key: &CacheKey, at: i64) -> Result<(), AppError> {
        crate::db::query(&self.sql(
            "UPDATE happyview_xrpc_cache SET last_read_at = ? \
             WHERE nsid = ? AND params_key = ?",
        ))
        .bind(at)
        .bind(nsid.as_str())
        .bind(key.as_str())
        .execute(self.db)
        .await
        .map_err(db_err("record a cache read"))?;
        Ok(())
    }

    async fn params(&self, nsid: &Nsid) -> Result<Vec<CacheParams>, AppError> {
        let rows: Vec<(String,)> = crate::db::query_as(&self.sql(
            "SELECT params FROM happyview_xrpc_cache WHERE nsid = ? \
             ORDER BY last_read_at DESC",
        ))
        .bind(nsid.as_str())
        .fetch_all(self.db)
        .await
        .map_err(db_err("list cached parameters"))?;
        Ok(rows
            .into_iter()
            .filter_map(|(params,)| CacheParams::from_json(&params))
            .collect())
    }

    async fn summaries(&self, nsid: &Nsid) -> Result<Vec<EntrySummary>, AppError> {
        type Row = (String, i64, String, i64, i64, Option<String>, Option<i64>);
        let rows: Vec<Row> = crate::db::query_as(&self.sql(
            "SELECT params, CAST(LENGTH(body) AS BIGINT), content_type, generated_at, last_read_at, \
             last_error, last_error_at FROM happyview_xrpc_cache WHERE nsid = ? \
             ORDER BY last_read_at DESC",
        ))
        .bind(nsid.as_str())
        .fetch_all(self.db)
        .await
        .map_err(db_err("list cached answers"))?;
        Ok(rows
            .into_iter()
            .map(
                |(
                    params,
                    size,
                    content_type,
                    generated_at,
                    last_read_at,
                    last_error,
                    last_error_at,
                )| {
                    EntrySummary {
                        params: serde_json::from_str(&params).unwrap_or_default(),
                        size,
                        content_type,
                        generated_at,
                        last_read_at,
                        last_error,
                        last_error_at,
                    }
                },
            )
            .collect())
    }

    async fn count(&self, nsid: &Nsid) -> Result<i64, AppError> {
        crate::db::query_scalar(
            &self.sql("SELECT CAST(COUNT(*) AS BIGINT) FROM happyview_xrpc_cache WHERE nsid = ?"),
        )
        .bind(nsid.as_str())
        .fetch_one(self.db)
        .await
        .map_err(db_err("count cached answers"))
    }

    async fn remove(&self, nsid: &Nsid, key: Option<&CacheKey>) -> Result<u64, AppError> {
        let query = match key {
            Some(key) => crate::db::query(
                &self.sql("DELETE FROM happyview_xrpc_cache WHERE nsid = ? AND params_key = ?"),
            )
            .bind(nsid.as_str())
            .bind(key.as_str()),
            None => crate::db::query(&self.sql("DELETE FROM happyview_xrpc_cache WHERE nsid = ?"))
                .bind(nsid.as_str()),
        };
        Ok(query
            .execute(self.db)
            .await
            .map_err(db_err("remove cached answers"))?
            .rows_affected())
    }

    async fn evict(&self, nsid: &Nsid, max_keys: i64) -> Result<u64, AppError> {
        let over = self.count(nsid).await? - max_keys;
        if over <= 0 {
            return Ok(0);
        }
        let oldest: Vec<(String,)> = crate::db::query_as(&self.sql(
            "SELECT params_key FROM happyview_xrpc_cache WHERE nsid = ? \
             ORDER BY last_read_at, generated_at LIMIT ?",
        ))
        .bind(nsid.as_str())
        .bind(over)
        .fetch_all(self.db)
        .await
        .map_err(db_err("find cached answers to evict"))?;
        let mut evicted = 0;
        for (key,) in oldest {
            evicted += self.remove(nsid, Some(&CacheKey::from_stored(key))).await?;
        }
        Ok(evicted)
    }

    async fn remove_idle(&self, nsid: &Nsid, read_before: i64) -> Result<u64, AppError> {
        Ok(crate::db::query(
            &self.sql("DELETE FROM happyview_xrpc_cache WHERE nsid = ? AND last_read_at < ?"),
        )
        .bind(nsid.as_str())
        .bind(read_before)
        .execute(self.db)
        .await
        .map_err(db_err("remove idle cached answers"))?
        .rows_affected())
    }
}
