//! Which queries are cached, and how: set per NSID in happyview.toml's
//! `[caches]` or through the admin API.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use sqlx::AnyPool;

use serde_json::Value;

use crate::catalog::lexicons::LexiconCatalog;
use crate::db::{DatabaseBackend, adapt_sql, now_rfc3339};
use crate::error::AppError;
use crate::jobs::schedule::{self, MIN_INTERVAL_SECS, ScheduleSpec};
use crate::lexicon::{LexiconType, ParsedLexicon};

use super::Nsid;

pub const DEFAULT_MAX_STALE_SECS: i64 = 7 * 24 * 60 * 60;
pub const DEFAULT_MAX_BODY_BYTES: i64 = 1024 * 1024;
pub const DEFAULT_IDLE_SECS: i64 = 24 * 60 * 60;
const MAX_SECS: i64 = 30 * 24 * 60 * 60;
const MAX_KEYS: i64 = 1000;
const MAX_BODY_BYTES: i64 = 10 * 1024 * 1024;

/// What parameters a query's lexicon declares, which sets the default
/// `max_keys` and whether a call without any can be cached.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Params {
    None,
    Optional,
    Required,
}

impl Params {
    pub fn of(lexicon: &ParsedLexicon) -> Self {
        let schema = lexicon.parameters.as_ref();
        let non_empty = |field: &str| {
            schema.and_then(|p| p.get(field)).is_some_and(|v| match v {
                Value::Object(o) => !o.is_empty(),
                Value::Array(a) => !a.is_empty(),
                _ => false,
            })
        };
        if non_empty("required") {
            Params::Required
        } else if non_empty("properties") {
            Params::Optional
        } else {
            Params::None
        }
    }

    pub fn default_max_keys(self) -> i64 {
        match self {
            Params::None => 1,
            Params::Optional | Params::Required => 100,
        }
    }
}

/// A `[caches."<nsid>"]` entry, and the admin API's body.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct CacheSpec {
    pub ttl_secs: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub warm: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_stale_secs: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_keys: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_body_bytes: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub idle_secs: Option<i64>,
}

impl CacheSpec {
    pub fn validate(&self) -> Result<Settings, String> {
        let settings = Settings {
            ttl_secs: self.ttl_secs,
            warm: self.warm.unwrap_or(false),
            max_stale_secs: self.max_stale_secs.unwrap_or(DEFAULT_MAX_STALE_SECS),
            max_keys: self.max_keys,
            max_body_bytes: self.max_body_bytes.unwrap_or(DEFAULT_MAX_BODY_BYTES),
            idle_secs: self.idle_secs.unwrap_or(DEFAULT_IDLE_SECS),
        };
        if !(MIN_INTERVAL_SECS..=MAX_SECS).contains(&settings.ttl_secs) {
            return Err(format!(
                "ttl_secs must be between {MIN_INTERVAL_SECS} and {MAX_SECS}"
            ));
        }
        if !(0..=MAX_SECS).contains(&settings.max_stale_secs) {
            return Err(format!("max_stale_secs must be between 0 and {MAX_SECS}"));
        }
        if settings
            .max_keys
            .is_some_and(|keys| !(1..=MAX_KEYS).contains(&keys))
        {
            return Err(format!("max_keys must be between 1 and {MAX_KEYS}"));
        }
        if !(1..=MAX_BODY_BYTES).contains(&settings.max_body_bytes) {
            return Err(format!(
                "max_body_bytes must be between 1 and {MAX_BODY_BYTES}"
            ));
        }
        if !(MIN_INTERVAL_SECS..=MAX_SECS).contains(&settings.idle_secs) {
            return Err(format!(
                "idle_secs must be between {MIN_INTERVAL_SECS} and {MAX_SECS}"
            ));
        }
        Ok(settings)
    }
}

/// A spec with its defaults filled in.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct Settings {
    pub ttl_secs: i64,
    pub warm: bool,
    pub max_stale_secs: i64,
    /// Unset, 1 for a query without parameters and 100 for one with them.
    pub max_keys: Option<i64>,
    pub max_body_bytes: i64,
    pub idle_secs: i64,
}

impl Settings {
    pub fn ttl_ms(&self) -> i64 {
        self.ttl_secs * 1000
    }

    pub fn servable_ms(&self) -> i64 {
        (self.ttl_secs + self.max_stale_secs) * 1000
    }

    pub fn idle_ms(&self) -> i64 {
        self.idle_secs * 1000
    }

    pub fn max_keys(&self, params: Params) -> i64 {
        self.max_keys.unwrap_or(params.default_max_keys())
    }
}

/// Where a policy was declared.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Source {
    Admin,
    /// happyview.toml's `[caches]`, which owns it: the admin API can't
    /// replace or delete it.
    Project,
}

#[derive(Debug, Clone, Serialize)]
pub struct CachePolicy {
    pub nsid: Nsid,
    #[serde(flatten)]
    pub settings: Settings,
    pub source: Source,
    pub created_by: String,
    #[serde(serialize_with = "crate::db::serialize_timestamp")]
    pub created_at: String,
    #[serde(serialize_with = "crate::db::serialize_timestamp")]
    pub updated_at: String,
    #[serde(skip)]
    project_spec: Option<String>,
}

/// The job schedule that refreshes a warm cache.
pub fn warm_schedule_id(nsid: &Nsid) -> String {
    format!("xrpc-cache:{nsid}")
}

const COLUMNS: &str = "nsid, ttl_secs, warm, max_stale_secs, max_keys, max_body_bytes, idle_secs, project_spec, created_by, created_at, updated_at";

type Row = (
    String,
    i64,
    i64,
    i64,
    Option<i64>,
    i64,
    i64,
    Option<String>,
    String,
    String,
    String,
);

fn from_row(
    (
        nsid,
        ttl_secs,
        warm,
        max_stale_secs,
        max_keys,
        max_body_bytes,
        idle_secs,
        project_spec,
        created_by,
        created_at,
        updated_at,
    ): Row,
) -> CachePolicy {
    CachePolicy {
        nsid: Nsid(nsid),
        settings: Settings {
            ttl_secs,
            warm: warm != 0,
            max_stale_secs,
            max_keys,
            max_body_bytes,
            idle_secs,
        },
        source: if project_spec.is_some() {
            Source::Project
        } else {
            Source::Admin
        },
        created_by,
        created_at,
        updated_at,
        project_spec,
    }
}

fn db_err(what: &'static str) -> impl Fn(sqlx::Error) -> AppError {
    move |e| AppError::Internal(format!("failed to {what}: {e}"))
}

pub async fn list(db: &AnyPool, backend: DatabaseBackend) -> Result<Vec<CachePolicy>, AppError> {
    let rows: Vec<Row> = crate::db::query_as(&adapt_sql(
        &format!("SELECT {COLUMNS} FROM happyview_xrpc_cache_config ORDER BY nsid"),
        backend,
    ))
    .fetch_all(db)
    .await
    .map_err(db_err("list XRPC caches"))?;
    Ok(rows.into_iter().map(from_row).collect())
}

pub async fn get(
    db: &AnyPool,
    backend: DatabaseBackend,
    nsid: &Nsid,
) -> Result<Option<CachePolicy>, AppError> {
    let row: Option<Row> = crate::db::query_as(&adapt_sql(
        &format!("SELECT {COLUMNS} FROM happyview_xrpc_cache_config WHERE nsid = ?"),
        backend,
    ))
    .bind(nsid.as_str())
    .fetch_optional(db)
    .await
    .map_err(db_err("read XRPC cache"))?;
    Ok(row.map(from_row))
}

/// The query lexicon a cache for `nsid` serves.
pub async fn query_lexicon(
    lexicons: &LexiconCatalog,
    nsid: &Nsid,
) -> Result<ParsedLexicon, AppError> {
    match lexicons.get(nsid.as_str()).await {
        Some(lexicon) => is_query(lexicon),
        None => Err(AppError::BadRequest(format!("no query lexicon for {nsid}"))),
    }
}

fn is_query(lexicon: ParsedLexicon) -> Result<ParsedLexicon, AppError> {
    if lexicon.lexicon_type == LexiconType::Query {
        Ok(lexicon)
    } else {
        Err(AppError::BadRequest(format!(
            "{} is not a query",
            lexicon.id
        )))
    }
}

/// Create or replace the cache for `nsid`, and its warm schedule.
pub async fn put(
    db: &AnyPool,
    backend: DatabaseBackend,
    nsid: &Nsid,
    spec: &CacheSpec,
    created_by: &str,
) -> Result<CachePolicy, AppError> {
    save(db, backend, nsid, spec, created_by, None).await
}

async fn save(
    db: &AnyPool,
    backend: DatabaseBackend,
    nsid: &Nsid,
    spec: &CacheSpec,
    created_by: &str,
    project_spec: Option<&str>,
) -> Result<CachePolicy, AppError> {
    let settings = spec.validate().map_err(AppError::BadRequest)?;
    let now = now_rfc3339();
    crate::db::query(&adapt_sql(
        "INSERT INTO happyview_xrpc_cache_config \
           (nsid, ttl_secs, warm, max_stale_secs, max_keys, max_body_bytes, idle_secs, project_spec, created_by, created_at, updated_at) \
         VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?) \
         ON CONFLICT (nsid) DO UPDATE SET ttl_secs = excluded.ttl_secs, warm = excluded.warm, \
           max_stale_secs = excluded.max_stale_secs, max_keys = excluded.max_keys, \
           max_body_bytes = excluded.max_body_bytes, idle_secs = excluded.idle_secs, \
           project_spec = excluded.project_spec, \
           updated_at = excluded.updated_at",
        backend,
    ))
    .bind(nsid.as_str())
    .bind(settings.ttl_secs)
    .bind(i64::from(settings.warm))
    .bind(settings.max_stale_secs)
    .bind(settings.max_keys)
    .bind(settings.max_body_bytes)
    .bind(settings.idle_secs)
    .bind(project_spec)
    .bind(created_by)
    .bind(&now)
    .bind(&now)
    .execute(db)
    .await
    .map_err(db_err("save XRPC cache"))?;
    sync_warm(db, backend, nsid, &settings, created_by).await?;
    if let Some(max_keys) = settings.max_keys {
        super::store::CacheStore::evict(&super::store::SqlStore::new(db, backend), nsid, max_keys)
            .await?;
    }
    get(db, backend, nsid)
        .await?
        .ok_or_else(|| AppError::Internal("a saved XRPC cache could not be read back".into()))
}

async fn sync_warm(
    db: &AnyPool,
    backend: DatabaseBackend,
    nsid: &Nsid,
    settings: &Settings,
    created_by: &str,
) -> Result<(), AppError> {
    let id = warm_schedule_id(nsid);
    if !settings.warm {
        schedule::delete_in(db, backend, &id).await?;
        return Ok(());
    }
    let spec = ScheduleSpec {
        job_type: super::refresh::JOB_TYPE.to_string(),
        cron: None,
        interval_secs: Some(settings.ttl_secs),
        input: Some(
            serde_json::to_value(super::refresh::RefreshInput::warm(nsid)).map_err(|e| {
                AppError::Internal(format!("failed to serialize refresh input: {e}"))
            })?,
        ),
        enabled: None,
        missed: Some(schedule::Missed::Skip),
        max_retries: None,
        backoff_ms: None,
    };
    schedule::put_builtin(db, backend, &id, &spec, created_by).await?;
    Ok(())
}

/// Delete the policy for `nsid`, its answers and its warm schedule. `false`
/// when there was none.
pub async fn delete(db: &AnyPool, backend: DatabaseBackend, nsid: &Nsid) -> Result<bool, AppError> {
    super::store::CacheStore::remove(&super::store::SqlStore::new(db, backend), nsid, None).await?;
    schedule::delete_in(db, backend, &warm_schedule_id(nsid)).await?;
    let deleted = crate::db::query(&adapt_sql(
        "DELETE FROM happyview_xrpc_cache_config WHERE nsid = ?",
        backend,
    ))
    .bind(nsid.as_str())
    .execute(db)
    .await
    .map_err(db_err("delete XRPC cache"))?;
    Ok(deleted.rows_affected() > 0)
}

/// What syncing happyview.toml's `[caches]` did.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Synced {
    pub created: Vec<String>,
    pub updated: Vec<String>,
    pub deleted: Vec<String>,
    /// Entries whose NSID the admin API already caches; left alone.
    pub taken: Vec<String>,
    /// Entries whose lexicon isn't a query, with why.
    pub refused: Vec<(String, String)>,
}

pub const PROJECT_CREATOR: &str = "happyview.toml";

/// Make the project's policies match `[caches]`. Policies made through the
/// admin API are never touched.
pub async fn sync_project(
    db: &AnyPool,
    backend: DatabaseBackend,
    lexicons: &LexiconCatalog,
    entries: &BTreeMap<String, CacheSpec>,
) -> Result<Synced, AppError> {
    let existing: BTreeMap<String, CachePolicy> = list(db, backend)
        .await?
        .into_iter()
        .map(|p| (p.nsid.to_string(), p))
        .collect();
    let mut synced = Synced::default();
    for (nsid, spec) in entries {
        let parsed = Nsid::parse(nsid).map_err(AppError::BadRequest)?;
        if let Some(Err(e)) = lexicons.get(nsid).await.map(is_query) {
            synced.refused.push((nsid.clone(), e.to_string()));
            continue;
        }
        let declared = serde_json::to_string(spec)
            .map_err(|e| AppError::Internal(format!("failed to serialize [caches.{nsid}]: {e}")))?;
        match existing.get(nsid) {
            Some(current) if current.source == Source::Admin => synced.taken.push(nsid.clone()),
            Some(current) if current.project_spec.as_deref() == Some(declared.as_str()) => {}
            current => {
                save(db, backend, &parsed, spec, PROJECT_CREATOR, Some(&declared)).await?;
                if current.is_some() {
                    synced.updated.push(nsid.clone());
                } else {
                    synced.created.push(nsid.clone());
                }
            }
        }
    }
    for (nsid, current) in &existing {
        if current.source == Source::Project && !entries.contains_key(nsid) {
            delete(db, backend, &current.nsid).await?;
            synced.deleted.push(nsid.clone());
        }
    }
    Ok(synced)
}

/// `[caches]` entries the admin API would refuse, for `happyview check`.
pub fn project_diagnostics(
    entries: &BTreeMap<String, CacheSpec>,
) -> Vec<crate::project::diagnostic::Diagnostic> {
    use crate::config::project::PROJECT_FILE;
    use crate::project::diagnostic::Diagnostic;
    entries
        .iter()
        .filter_map(|(nsid, spec)| {
            spec.validate()
                .err()
                .map(|e| Diagnostic::error(PROJECT_FILE, format!("[caches.\"{nsid}\"]: {e}")))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn spec(ttl_secs: i64) -> CacheSpec {
        CacheSpec {
            ttl_secs,
            warm: None,
            max_stale_secs: None,
            max_keys: None,
            max_body_bytes: None,
            idle_secs: None,
        }
    }

    #[test]
    fn defaults_fill_in() {
        let settings = spec(300).validate().unwrap();
        assert_eq!(settings.max_stale_secs, DEFAULT_MAX_STALE_SECS);
        assert_eq!(settings.max_keys(Params::Optional), 100);
        assert_eq!(settings.max_keys(Params::None), 1);
        assert_eq!(settings.max_body_bytes, DEFAULT_MAX_BODY_BYTES);
        assert_eq!(settings.idle_secs, DEFAULT_IDLE_SECS);
        assert!(!settings.warm);
    }

    #[test]
    fn out_of_range_settings_are_refused() {
        let err = spec(59).validate().unwrap_err();
        assert!(err.contains("ttl_secs"), "{err}");
        for bad in [
            CacheSpec {
                max_keys: Some(0),
                ..spec(60)
            },
            CacheSpec {
                max_keys: Some(1001),
                ..spec(60)
            },
            CacheSpec {
                max_body_bytes: Some(10 * 1024 * 1024 + 1),
                ..spec(60)
            },
            CacheSpec {
                max_stale_secs: Some(-1),
                ..spec(60)
            },
        ] {
            assert!(bad.validate().is_err(), "{bad:?}");
        }
    }

    #[test]
    fn params_are_none_optional_or_required() {
        let lexicon = |parameters: Option<Value>| {
            let mut main = serde_json::json!({ "type": "query" });
            if let Some(parameters) = parameters {
                main["parameters"] = parameters;
            }
            ParsedLexicon::parse(
                serde_json::json!({ "lexicon": 1, "id": "com.example.getThing", "defs": { "main": main } }),
                1,
                None,
            )
            .unwrap()
        };
        assert_eq!(Params::of(&lexicon(None)), Params::None);
        let optional = serde_json::json!({ "type": "params", "properties": {
            "limit": { "type": "integer" }
        } });
        assert_eq!(Params::of(&lexicon(Some(optional))), Params::Optional);
        let required = serde_json::json!({ "type": "params", "required": ["did"], "properties": {
            "did": { "type": "string" }
        } });
        assert_eq!(Params::of(&lexicon(Some(required))), Params::Required);
    }

    #[test]
    fn unknown_fields_are_refused() {
        let err = serde_json::from_value::<CacheSpec>(serde_json::json!({
            "ttl_secs": 60,
            "ttl": 60,
        }))
        .unwrap_err();
        assert!(err.to_string().contains("unknown field"), "{err}");
    }
}
