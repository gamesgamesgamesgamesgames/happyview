//! Every statement that names the lexicons table. Nothing outside
//! `src/catalog/` may name it; `catalog::tests` enforces that.

use serde_json::Value;
use sqlx::AnyPool;

use super::lexicons::{LexiconWrite, PluginOrigin};
use crate::db::{DatabaseBackend, adapt_sql, now_rfc3339};

pub const TABLE: &str = "happyview_lexicons";

/// The columns the catalog keeps in memory for a stored row.
pub(crate) struct LoadedRow {
    pub id: String,
    pub lexicon_json: String,
    pub revision: i32,
    pub token_cost: Option<i32>,
    pub source: String,
    pub authority_did: Option<String>,
    pub indexed: bool,
    pub rate_limited: bool,
    pub plugin_id: Option<String>,
    pub plugin_dropped: bool,
    pub kept_from: Option<PluginOrigin>,
    pub declared_by: Option<String>,
}

#[allow(clippy::type_complexity)]
pub(crate) async fn load_all(db: &AnyPool) -> Result<Vec<LoadedRow>, sqlx::Error> {
    let rows: Vec<(
        String,
        String,
        i32,
        Option<i32>,
        String,
        Option<String>,
        i32,
        i32,
        Option<String>,
        Option<String>,
        Option<String>,
        Option<String>,
        Option<String>,
    )> = crate::db::query_as(
        "SELECT id, lexicon_json, revision, token_cost, source, authority_did, indexed, rate_limited, plugin_id, plugin_dropped_at, kept_from_plugin, kept_from_publisher, declared_by FROM happyview_lexicons",
    )
    .fetch_all(db)
    .await?;
    Ok(rows
        .into_iter()
        .map(
            |(
                id,
                lexicon_json,
                revision,
                token_cost,
                source,
                authority_did,
                indexed,
                rate_limited,
                plugin_id,
                plugin_dropped_at,
                kept_from_plugin,
                kept_from_publisher,
                declared_by,
            )| LoadedRow {
                id,
                lexicon_json,
                revision,
                token_cost,
                source,
                authority_did,
                indexed: indexed != 0,
                rate_limited: rate_limited != 0,
                plugin_id,
                plugin_dropped: plugin_dropped_at.is_some(),
                kept_from: kept_from_plugin.map(|plugin_id| PluginOrigin {
                    plugin_id,
                    publisher_did: kept_from_publisher,
                }),
                declared_by,
            },
        )
        .collect())
}

pub const COUNT_ALL_SQL: &str = "SELECT COUNT(*) FROM happyview_lexicons";
pub const COUNT_CREATED_SINCE_SQL: &str =
    "SELECT COUNT(*) FROM happyview_lexicons WHERE created_at >= ?";

/// Every column, as the admin API lists a row.
pub(crate) struct FullRow {
    pub id: String,
    pub revision: i32,
    pub lexicon_json: String,
    pub backfill: bool,
    pub source: String,
    pub authority_did: Option<String>,
    pub last_fetched_at: Option<String>,
    pub created_at: String,
    pub updated_at: String,
    pub token_cost: Option<i32>,
    pub indexed: bool,
    pub rate_limited: bool,
    pub plugin_id: Option<String>,
    pub plugin_dropped_at: Option<String>,
}

const FULL_COLUMNS: &str = "id, revision, lexicon_json, backfill, source, authority_did, last_fetched_at, created_at, updated_at, token_cost, indexed, rate_limited, plugin_id, plugin_dropped_at";

type FullColumns = (
    String,
    i32,
    String,
    i32,
    String,
    Option<String>,
    Option<String>,
    String,
    String,
    Option<i32>,
    i32,
    i32,
    Option<String>,
    Option<String>,
);

fn full(c: FullColumns) -> FullRow {
    FullRow {
        id: c.0,
        revision: c.1,
        lexicon_json: c.2,
        backfill: c.3 != 0,
        source: c.4,
        authority_did: c.5,
        last_fetched_at: c.6,
        created_at: c.7,
        updated_at: c.8,
        token_cost: c.9,
        indexed: c.10 != 0,
        rate_limited: c.11 != 0,
        plugin_id: c.12,
        plugin_dropped_at: c.13,
    }
}

pub(crate) async fn list_full(
    db: &AnyPool,
    backend: DatabaseBackend,
) -> Result<Vec<FullRow>, sqlx::Error> {
    let sql = adapt_sql(
        &format!("SELECT {FULL_COLUMNS} FROM happyview_lexicons ORDER BY id"),
        backend,
    );
    let rows: Vec<FullColumns> = crate::db::query_as(&sql).fetch_all(db).await?;
    Ok(rows.into_iter().map(full).collect())
}

pub(crate) async fn get_full(
    db: &AnyPool,
    backend: DatabaseBackend,
    id: &str,
) -> Result<Option<FullRow>, sqlx::Error> {
    let sql = adapt_sql(
        &format!("SELECT {FULL_COLUMNS} FROM happyview_lexicons WHERE id = ?"),
        backend,
    );
    let row: Option<FullColumns> = crate::db::query_as(&sql)
        .bind(id)
        .fetch_optional(db)
        .await?;
    Ok(row.map(full))
}

/// Replaces the document of the manual row for `id` while it is still at
/// `revision`, keeping its settings. `None` when it isn't.
pub(crate) async fn update_manual_document(
    db: &AnyPool,
    backend: DatabaseBackend,
    id: &str,
    revision: i32,
    lexicon_json: &Value,
) -> Result<Option<i32>, sqlx::Error> {
    let sql = adapt_sql(
        "UPDATE happyview_lexicons SET lexicon_json = ?, kept_from_plugin = NULL, kept_from_publisher = NULL, revision = revision + 1, updated_at = ? WHERE id = ? AND source = 'manual' AND revision = ? RETURNING revision",
        backend,
    );
    let row: Option<(i32,)> = crate::db::query_as(&sql)
        .bind(lexicon_json.to_string())
        .bind(now_rfc3339())
        .bind(id)
        .bind(revision)
        .fetch_optional(db)
        .await?;
    Ok(row.map(|(r,)| r))
}

pub(crate) async fn upsert_manual(
    db: &AnyPool,
    backend: DatabaseBackend,
    id: &str,
    lexicon: &LexiconWrite,
) -> Result<i32, sqlx::Error> {
    let sql = adapt_sql(
        r#"
        INSERT INTO happyview_lexicons (id, lexicon_json, backfill, token_cost, indexed, rate_limited, source, created_at)
        VALUES (?, ?, ?, ?, ?, ?, 'manual', ?)
        ON CONFLICT (id) DO UPDATE SET
            lexicon_json = EXCLUDED.lexicon_json,
            backfill = EXCLUDED.backfill,
            token_cost = EXCLUDED.token_cost,
            indexed = EXCLUDED.indexed,
            rate_limited = EXCLUDED.rate_limited,
            source = 'manual',
            plugin_id = NULL,
            plugin_dropped_at = NULL,
            kept_from_plugin = NULL,
            kept_from_publisher = NULL,
            authority_did = NULL,
            last_fetched_at = NULL,
            revision = happyview_lexicons.revision + 1,
            updated_at = ?
        RETURNING revision
        "#,
        backend,
    );
    let now = now_rfc3339();
    let row: (i32,) = crate::db::query_as(&sql)
        .bind(id)
        .bind(serde_json::to_string(&lexicon.lexicon_json).unwrap_or_default())
        .bind(if lexicon.backfill { 1_i32 } else { 0_i32 })
        .bind(lexicon.token_cost)
        .bind(if lexicon.indexed { 1_i32 } else { 0_i32 })
        .bind(if lexicon.rate_limited { 1_i32 } else { 0_i32 })
        .bind(&now)
        .bind(&now)
        .fetch_one(db)
        .await?;
    Ok(row.0)
}

pub(crate) async fn upsert_network(
    db: &AnyPool,
    backend: DatabaseBackend,
    id: &str,
    lexicon: &LexiconWrite,
    authority_did: &str,
) -> Result<i32, sqlx::Error> {
    let sql = adapt_sql(
        r#"
        INSERT INTO happyview_lexicons (id, lexicon_json, backfill, indexed, rate_limited, source, authority_did, last_fetched_at, created_at)
        VALUES (?, ?, ?, ?, ?, 'network', ?, ?, ?)
        ON CONFLICT (id) DO UPDATE SET
            lexicon_json = EXCLUDED.lexicon_json,
            backfill = EXCLUDED.backfill,
            indexed = EXCLUDED.indexed,
            rate_limited = EXCLUDED.rate_limited,
            source = 'network',
            plugin_id = NULL,
            plugin_dropped_at = NULL,
            kept_from_plugin = NULL,
            kept_from_publisher = NULL,
            authority_did = EXCLUDED.authority_did,
            pending_update = NULL,
            declared_by = CASE WHEN happyview_lexicons.source = 'network' THEN happyview_lexicons.declared_by END,
            last_fetched_at = ?,
            revision = happyview_lexicons.revision + 1,
            updated_at = ?
        RETURNING revision
        "#,
        backend,
    );
    let now = now_rfc3339();
    let row: (i32,) = crate::db::query_as(&sql)
        .bind(id)
        .bind(serde_json::to_string(&lexicon.lexicon_json).unwrap_or_default())
        .bind(if lexicon.backfill { 1_i32 } else { 0_i32 })
        .bind(if lexicon.indexed { 1_i32 } else { 0_i32 })
        .bind(if lexicon.rate_limited { 1_i32 } else { 0_i32 })
        .bind(authority_did)
        .bind(&now)
        .bind(&now)
        .bind(&now)
        .bind(&now)
        .fetch_one(db)
        .await?;
    Ok(row.0)
}

/// Leaves the network rows `plugin_id`'s declarations tracked to no plugin.
pub(crate) async fn forget_declarer(
    db: &AnyPool,
    backend: DatabaseBackend,
    plugin_id: &str,
) -> Result<(), sqlx::Error> {
    let sql = adapt_sql(
        "UPDATE happyview_lexicons SET declared_by = NULL WHERE source = 'network' AND declared_by = ?",
        backend,
    );
    crate::db::query(&sql).bind(plugin_id).execute(db).await?;
    Ok(())
}

/// Inserts the network row for `id` when no row has the id. `None` when one
/// does.
pub(crate) async fn insert_network(
    db: &AnyPool,
    backend: DatabaseBackend,
    id: &str,
    lexicon: &LexiconWrite,
    authority_did: &str,
    declared_by: &str,
) -> Result<Option<i32>, sqlx::Error> {
    let sql = adapt_sql(
        r#"
        INSERT INTO happyview_lexicons (id, lexicon_json, backfill, indexed, rate_limited, source, authority_did, declared_by, last_fetched_at, created_at)
        VALUES (?, ?, ?, ?, ?, 'network', ?, ?, ?, ?)
        ON CONFLICT (id) DO NOTHING
        RETURNING revision
        "#,
        backend,
    );
    let now = now_rfc3339();
    let row: Option<(i32,)> = crate::db::query_as(&sql)
        .bind(id)
        .bind(serde_json::to_string(&lexicon.lexicon_json).unwrap_or_default())
        .bind(if lexicon.backfill { 1_i32 } else { 0_i32 })
        .bind(if lexicon.indexed { 1_i32 } else { 0_i32 })
        .bind(if lexicon.rate_limited { 1_i32 } else { 0_i32 })
        .bind(authority_did)
        .bind(declared_by)
        .bind(&now)
        .bind(&now)
        .fetch_optional(db)
        .await?;
    Ok(row.map(|r| r.0))
}

/// Turns `plugin_id`'s row for `id` into the network's. `None` when no row
/// for `id` is that plugin's.
pub(crate) async fn network_over_plugin(
    db: &AnyPool,
    backend: DatabaseBackend,
    id: &str,
    lexicon: &LexiconWrite,
    authority_did: &str,
    plugin_id: &str,
    declared_by: Option<&str>,
) -> Result<Option<i32>, sqlx::Error> {
    let sql = adapt_sql(
        r#"
        UPDATE happyview_lexicons SET
            lexicon_json = ?,
            backfill = ?,
            indexed = ?,
            rate_limited = ?,
            source = 'network',
            plugin_id = NULL,
            plugin_dropped_at = NULL,
            kept_from_plugin = NULL,
            kept_from_publisher = NULL,
            authority_did = ?,
            pending_update = NULL,
            declared_by = ?,
            last_fetched_at = ?,
            revision = revision + 1,
            updated_at = ?
        WHERE id = ? AND source = 'plugin' AND plugin_id = ?
        RETURNING revision
        "#,
        backend,
    );
    let now = now_rfc3339();
    let row: Option<(i32,)> = crate::db::query_as(&sql)
        .bind(serde_json::to_string(&lexicon.lexicon_json).unwrap_or_default())
        .bind(if lexicon.backfill { 1_i32 } else { 0_i32 })
        .bind(if lexicon.indexed { 1_i32 } else { 0_i32 })
        .bind(if lexicon.rate_limited { 1_i32 } else { 0_i32 })
        .bind(authority_did)
        .bind(declared_by)
        .bind(&now)
        .bind(&now)
        .bind(id)
        .bind(plugin_id)
        .fetch_optional(db)
        .await?;
    Ok(row.map(|r| r.0))
}

/// Sets a network row's authority to `did`, or clears it. `None` when there
/// is no network row for `id`.
pub(crate) async fn set_network_authority(
    db: &AnyPool,
    backend: DatabaseBackend,
    id: &str,
    did: Option<&str>,
) -> Result<Option<()>, sqlx::Error> {
    let sql = adapt_sql(
        "UPDATE happyview_lexicons SET authority_did = ?, updated_at = ? WHERE id = ? AND source = 'network' RETURNING id",
        backend,
    );
    let row: Option<(String,)> = crate::db::query_as(&sql)
        .bind(did)
        .bind(now_rfc3339())
        .bind(id)
        .fetch_optional(db)
        .await?;
    Ok(row.map(|_| ()))
}

/// `None` when no network row has this id.
pub(crate) async fn refresh_network(
    db: &AnyPool,
    backend: DatabaseBackend,
    id: &str,
    lexicon_json: &Value,
) -> Result<Option<i32>, sqlx::Error> {
    let sql = adapt_sql(
        r#"UPDATE happyview_lexicons SET lexicon_json = ?, pending_update = CASE WHEN pending_update LIKE '{"kind":"authority"%' THEN pending_update END, last_fetched_at = ?, revision = revision + 1, updated_at = ? WHERE id = ? AND source = 'network' RETURNING revision"#,
        backend,
    );
    let now = now_rfc3339();
    let row: Option<(i32,)> = crate::db::query_as(&sql)
        .bind(serde_json::to_string(lexicon_json).unwrap_or_default())
        .bind(&now)
        .bind(&now)
        .bind(id)
        .fetch_optional(db)
        .await?;
    Ok(row.map(|r| r.0))
}

/// Inserts `plugin`'s lexicon, or replaces the document of a row that
/// plugin already owns or that its uninstall kept, keeping its settings.
/// `None` when another source holds the id.
pub(crate) async fn upsert_plugin(
    db: &AnyPool,
    backend: DatabaseBackend,
    id: &str,
    lexicon_json: &Value,
    plugin: &PluginOrigin,
    reclaim: bool,
) -> Result<Option<i32>, sqlx::Error> {
    let publisher = match &plugin.publisher_did {
        Some(_) => "happyview_lexicons.kept_from_publisher = ?",
        None => "happyview_lexicons.kept_from_publisher IS NULL",
    };
    let reclaims = if reclaim {
        format!(
            "OR (happyview_lexicons.source = 'manual' AND happyview_lexicons.kept_from_plugin = EXCLUDED.plugin_id AND {publisher})"
        )
    } else {
        String::new()
    };
    let sql = adapt_sql(
        &format!(
            r#"
        INSERT INTO happyview_lexicons (id, lexicon_json, backfill, indexed, rate_limited, source, plugin_id, created_at)
        VALUES (?, ?, 1, 1, 1, 'plugin', ?, ?)
        ON CONFLICT (id) DO UPDATE SET
            lexicon_json = EXCLUDED.lexicon_json,
            source = 'plugin',
            plugin_id = EXCLUDED.plugin_id,
            plugin_dropped_at = NULL,
            kept_from_plugin = NULL,
            kept_from_publisher = NULL,
            revision = happyview_lexicons.revision + 1,
            updated_at = ?
        WHERE (happyview_lexicons.source = 'plugin' AND happyview_lexicons.plugin_id = EXCLUDED.plugin_id)
            {reclaims}
        RETURNING revision
        "#
        ),
        backend,
    );
    let now = now_rfc3339();
    let mut query = crate::db::query_as(&sql)
        .bind(id)
        .bind(serde_json::to_string(lexicon_json).unwrap_or_default())
        .bind(&plugin.plugin_id)
        .bind(&now)
        .bind(&now);
    if let (true, Some(did)) = (reclaim, &plugin.publisher_did) {
        query = query.bind(did);
    }
    let row: Option<(i32,)> = query.fetch_optional(db).await?;
    Ok(row.map(|r| r.0))
}

/// Changes the settings of `plugin_id`'s row, leaving its document. `None`
/// when `plugin_id` does not own `id`.
pub(crate) async fn update_plugin_settings(
    db: &AnyPool,
    backend: DatabaseBackend,
    id: &str,
    plugin_id: &str,
    lexicon: &LexiconWrite,
) -> Result<Option<i32>, sqlx::Error> {
    let sql = adapt_sql(
        r#"
        UPDATE happyview_lexicons SET
            backfill = ?,
            token_cost = ?,
            indexed = ?,
            rate_limited = ?,
            revision = revision + 1,
            updated_at = ?
        WHERE id = ? AND source = 'plugin' AND plugin_id = ?
        RETURNING revision
        "#,
        backend,
    );
    let row: Option<(i32,)> = crate::db::query_as(&sql)
        .bind(if lexicon.backfill { 1_i32 } else { 0_i32 })
        .bind(lexicon.token_cost)
        .bind(if lexicon.indexed { 1_i32 } else { 0_i32 })
        .bind(if lexicon.rate_limited { 1_i32 } else { 0_i32 })
        .bind(now_rfc3339())
        .bind(id)
        .bind(plugin_id)
        .fetch_optional(db)
        .await?;
    Ok(row.map(|r| r.0))
}

/// Hands a plugin's row to the operator, as a manual row with its settings
/// that remembers `plugin`. `false` when `plugin` does not own `id`.
pub(crate) async fn adopt_plugin(
    db: &AnyPool,
    backend: DatabaseBackend,
    id: &str,
    plugin: &PluginOrigin,
) -> Result<bool, sqlx::Error> {
    let sql = adapt_sql(
        "UPDATE happyview_lexicons SET source = 'manual', plugin_id = NULL, plugin_dropped_at = NULL, kept_from_plugin = ?, kept_from_publisher = ?, updated_at = ? WHERE id = ? AND source = 'plugin' AND plugin_id = ?",
        backend,
    );
    Ok(crate::db::query(&sql)
        .bind(&plugin.plugin_id)
        .bind(&plugin.publisher_did)
        .bind(now_rfc3339())
        .bind(id)
        .bind(&plugin.plugin_id)
        .execute(db)
        .await?
        .rows_affected()
        > 0)
}

/// Hands `from`'s row to `to`, with `to`'s document and the row's settings.
/// `None` when `from` does not own `id`.
pub(crate) async fn hand_plugin(
    db: &AnyPool,
    backend: DatabaseBackend,
    id: &str,
    from: &str,
    to: &str,
    lexicon_json: &Value,
) -> Result<Option<i32>, sqlx::Error> {
    let sql = adapt_sql(
        "UPDATE happyview_lexicons SET plugin_id = ?, lexicon_json = ?, plugin_dropped_at = NULL, revision = revision + 1, updated_at = ? WHERE id = ? AND source = 'plugin' AND plugin_id = ? RETURNING revision",
        backend,
    );
    let row: Option<(i32,)> = crate::db::query_as(&sql)
        .bind(to)
        .bind(serde_json::to_string(lexicon_json).unwrap_or_default())
        .bind(now_rfc3339())
        .bind(id)
        .bind(from)
        .fetch_optional(db)
        .await?;
    Ok(row.map(|r| r.0))
}

/// Gives the row for `id` to `to` in place, with `lexicon_json` and the
/// row's settings. Only a manual or network row, or one of `source` when
/// given. `None` when there is none.
pub(crate) async fn hand_row(
    db: &AnyPool,
    backend: DatabaseBackend,
    id: &str,
    source: Option<&str>,
    to: &str,
    lexicon_json: &Value,
) -> Result<Option<i32>, sqlx::Error> {
    let only = match source {
        Some(_) => "source = ?",
        None => "source IN ('manual', 'network')",
    };
    let sql = adapt_sql(
        &format!(
            "UPDATE happyview_lexicons SET source = 'plugin', plugin_id = ?, lexicon_json = ?, authority_did = NULL, pending_update = NULL, plugin_dropped_at = NULL, kept_from_plugin = NULL, kept_from_publisher = NULL, revision = revision + 1, updated_at = ? WHERE id = ? AND {only} RETURNING revision"
        ),
        backend,
    );
    let mut query = crate::db::query_as(&sql)
        .bind(to)
        .bind(serde_json::to_string(lexicon_json).unwrap_or_default())
        .bind(now_rfc3339())
        .bind(id);
    if let Some(source) = source {
        query = query.bind(source);
    }
    let row: Option<(i32,)> = query.fetch_optional(db).await?;
    Ok(row.map(|r| r.0))
}

/// Inserts `plugin`'s row for `id` with `lexicon`'s settings. `None` when a
/// row already holds `id`.
pub(crate) async fn insert_plugin(
    db: &AnyPool,
    backend: DatabaseBackend,
    id: &str,
    plugin_id: &str,
    lexicon: &LexiconWrite,
) -> Result<Option<i32>, sqlx::Error> {
    let sql = adapt_sql(
        r#"
        INSERT INTO happyview_lexicons (id, lexicon_json, backfill, token_cost, indexed, rate_limited, source, plugin_id, created_at)
        VALUES (?, ?, ?, ?, ?, ?, 'plugin', ?, ?)
        ON CONFLICT (id) DO NOTHING
        RETURNING revision
        "#,
        backend,
    );
    let row: Option<(i32,)> = crate::db::query_as(&sql)
        .bind(id)
        .bind(serde_json::to_string(&lexicon.lexicon_json).unwrap_or_default())
        .bind(if lexicon.backfill { 1_i32 } else { 0_i32 })
        .bind(lexicon.token_cost)
        .bind(if lexicon.indexed { 1_i32 } else { 0_i32 })
        .bind(if lexicon.rate_limited { 1_i32 } else { 0_i32 })
        .bind(plugin_id)
        .bind(now_rfc3339())
        .fetch_optional(db)
        .await?;
    Ok(row.map(|r| r.0))
}

/// Sets the pending update on the network row for `id`, or clears it.
/// `false` when there is no network row.
pub(crate) async fn set_pending(
    db: &AnyPool,
    backend: DatabaseBackend,
    id: &str,
    pending: Option<&str>,
) -> Result<bool, sqlx::Error> {
    let sql = adapt_sql(
        "UPDATE happyview_lexicons SET pending_update = ?, updated_at = ? WHERE id = ? AND source = 'network'",
        backend,
    );
    Ok(crate::db::query(&sql)
        .bind(pending)
        .bind(now_rfc3339())
        .bind(id)
        .execute(db)
        .await?
        .rows_affected()
        > 0)
}

pub(crate) async fn pending(
    db: &AnyPool,
    backend: DatabaseBackend,
    id: &str,
) -> Result<Option<Value>, sqlx::Error> {
    let sql = adapt_sql(
        "SELECT pending_update FROM happyview_lexicons WHERE id = ? AND source = 'network'",
        backend,
    );
    let row: Option<(Option<String>,)> = crate::db::query_as(&sql)
        .bind(id)
        .fetch_optional(db)
        .await?;
    Ok(row
        .and_then(|(p,)| p)
        .and_then(|p| serde_json::from_str(&p).ok()))
}

pub(crate) async fn delete_plugin(
    db: &AnyPool,
    backend: DatabaseBackend,
    id: &str,
    plugin_id: &str,
) -> Result<bool, sqlx::Error> {
    let sql = adapt_sql(
        "DELETE FROM happyview_lexicons WHERE id = ? AND source = 'plugin' AND plugin_id = ?",
        backend,
    );
    Ok(crate::db::query(&sql)
        .bind(id)
        .bind(plugin_id)
        .execute(db)
        .await?
        .rows_affected()
        > 0)
}

/// Marks `plugin_id`'s row for `id` as one the plugin no longer ships.
/// `false` when it does not own `id` or the row is already marked.
pub(crate) async fn mark_plugin_dropped(
    db: &AnyPool,
    backend: DatabaseBackend,
    id: &str,
    plugin_id: &str,
) -> Result<bool, sqlx::Error> {
    let sql = adapt_sql(
        "UPDATE happyview_lexicons SET plugin_dropped_at = ? WHERE id = ? AND source = 'plugin' AND plugin_id = ? AND plugin_dropped_at IS NULL",
        backend,
    );
    Ok(crate::db::query(&sql)
        .bind(now_rfc3339())
        .bind(id)
        .bind(plugin_id)
        .execute(db)
        .await?
        .rows_affected()
        > 0)
}

/// The ids `plugin_id` owns, sorted.
pub(crate) async fn owned_by_plugin(
    db: &AnyPool,
    backend: DatabaseBackend,
    plugin_id: &str,
) -> Result<Vec<String>, sqlx::Error> {
    let sql = adapt_sql(
        "SELECT id FROM happyview_lexicons WHERE source = 'plugin' AND plugin_id = ? ORDER BY id",
        backend,
    );
    let rows: Vec<(String,)> = crate::db::query_as(&sql)
        .bind(plugin_id)
        .fetch_all(db)
        .await?;
    Ok(rows.into_iter().map(|(id,)| id).collect())
}

pub(crate) async fn delete(
    db: &AnyPool,
    backend: DatabaseBackend,
    id: &str,
) -> Result<u64, sqlx::Error> {
    let sql = adapt_sql("DELETE FROM happyview_lexicons WHERE id = ?", backend);
    Ok(crate::db::query(&sql)
        .bind(id)
        .execute(db)
        .await?
        .rows_affected())
}

pub(crate) async fn delete_network(
    db: &AnyPool,
    backend: DatabaseBackend,
    id: &str,
) -> Result<u64, sqlx::Error> {
    let sql = adapt_sql(
        "DELETE FROM happyview_lexicons WHERE id = ? AND source = 'network'",
        backend,
    );
    Ok(crate::db::query(&sql)
        .bind(id)
        .execute(db)
        .await?
        .rows_affected())
}

/// Every stored id, for the boot-time sweep that runs before the catalog loads.
pub async fn ids(db: &AnyPool, backend: DatabaseBackend) -> Result<Vec<String>, sqlx::Error> {
    let sql = adapt_sql("SELECT id FROM happyview_lexicons", backend);
    let rows: Vec<(String,)> = crate::db::query_as(&sql).fetch_all(db).await?;
    Ok(rows.into_iter().map(|(id,)| id).collect())
}

/// Deletes a row whose id is blank. The `trim(id) = ''` bound is in SQL as
/// well as in the caller so a change to the caller's classifier can never
/// widen what this statement removes.
pub async fn delete_blank(
    db: &AnyPool,
    backend: DatabaseBackend,
    id: &str,
) -> Result<u64, sqlx::Error> {
    let sql = adapt_sql(
        "DELETE FROM happyview_lexicons WHERE id = ? AND trim(id) = ''",
        backend,
    );
    Ok(crate::db::query(&sql)
        .bind(id)
        .execute(db)
        .await?
        .rows_affected())
}

/// A row with whatever text `lexicon_json` is given, for tests of rows the
/// admin API could never have written.
#[cfg(test)]
pub(crate) async fn insert_raw_for_test(
    db: &AnyPool,
    backend: DatabaseBackend,
    id: &str,
    lexicon_json: &str,
) {
    let sql = adapt_sql(
        "INSERT INTO happyview_lexicons (id, lexicon_json, backfill, source, created_at, updated_at) VALUES (?, ?, 0, 'manual', ?, ?)",
        backend,
    );
    let now = now_rfc3339();
    crate::db::query(&sql)
        .bind(id)
        .bind(lexicon_json)
        .bind(&now)
        .bind(&now)
        .execute(db)
        .await
        .expect("insert a raw lexicon row");
}

/// Overwrites a row's document with text that does not parse, for tests of a
/// row that was valid when written and is not now.
#[cfg(test)]
pub(crate) async fn corrupt_for_test(db: &AnyPool, backend: DatabaseBackend, id: &str) {
    let sql = adapt_sql(
        "UPDATE happyview_lexicons SET lexicon_json = '{not json' WHERE id = ?",
        backend,
    );
    crate::db::query(&sql)
        .bind(id)
        .execute(db)
        .await
        .expect("corrupt a lexicon row");
}
