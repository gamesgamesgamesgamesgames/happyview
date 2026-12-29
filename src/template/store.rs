//! Installed template packages, by sha256, so an upgrade or uninstall has
//! the base it compares the deployed project with.

use sqlx::AnyPool;

use crate::db::{DatabaseBackend, adapt_sql, now_rfc3339};

pub async fn put(
    db: &AnyPool,
    backend: DatabaseBackend,
    sha256: &str,
    package: &[u8],
) -> Result<(), sqlx::Error> {
    crate::db::query(&adapt_sql(
        "INSERT INTO happyview_template_packages (sha256, package, stored_at)
         VALUES (?, ?, ?) ON CONFLICT (sha256) DO NOTHING",
        backend,
    ))
    .bind(sha256)
    .bind(package)
    .bind(now_rfc3339())
    .execute(db)
    .await?;
    Ok(())
}

pub async fn get(
    db: &AnyPool,
    backend: DatabaseBackend,
    sha256: &str,
) -> Result<Option<Vec<u8>>, sqlx::Error> {
    let row: Option<(Vec<u8>,)> = crate::db::query_as(&adapt_sql(
        "SELECT package FROM happyview_template_packages WHERE sha256 = ?",
        backend,
    ))
    .bind(sha256)
    .fetch_optional(db)
    .await?;
    Ok(row.map(|(p,)| p))
}

/// Drop every package but those in `keep`.
pub async fn prune(
    db: &AnyPool,
    backend: DatabaseBackend,
    keep: &[String],
) -> Result<(), sqlx::Error> {
    let rows: Vec<(String,)> = crate::db::query_as(&adapt_sql(
        "SELECT sha256 FROM happyview_template_packages",
        backend,
    ))
    .fetch_all(db)
    .await?;
    for (sha256,) in rows.into_iter().filter(|(s,)| !keep.contains(s)) {
        crate::db::query(&adapt_sql(
            "DELETE FROM happyview_template_packages WHERE sha256 = ?",
            backend,
        ))
        .bind(sha256)
        .execute(db)
        .await?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::migrated_memory_pool;

    #[tokio::test]
    async fn packages_round_trip_and_prune() {
        let db = migrated_memory_pool().await;
        let b = DatabaseBackend::Sqlite;
        put(&db, b, "aaa", b"one").await.unwrap();
        put(&db, b, "aaa", b"one again").await.unwrap();
        put(&db, b, "bbb", b"two").await.unwrap();
        assert_eq!(
            get(&db, b, "aaa").await.unwrap().as_deref(),
            Some(&b"one"[..])
        );
        prune(&db, b, &["bbb".to_string()]).await.unwrap();
        assert_eq!(get(&db, b, "aaa").await.unwrap(), None);
        assert_eq!(
            get(&db, b, "bbb").await.unwrap().as_deref(),
            Some(&b"two"[..])
        );
    }
}
