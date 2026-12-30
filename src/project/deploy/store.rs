//! Where a deployed bundle is kept between boots.
//!
//! Every row is a whole bundle. `hpy happyview deploy` stores one with
//! origin `hpy`; a dashboard edit to a project resource stores one with
//! origin `dashboard`, and a template install one with origin `template`.
//! The newest `hpy` row is the base: what the project's
//! own files last were on this instance, which a drift check compares with.

use std::collections::BTreeMap;

use sqlx::AnyPool;

use crate::db::{DatabaseBackend, adapt_sql, now_rfc3339};

use super::drift::Edit;

/// How many deployed bundles are kept, besides the base. Only the newest is
/// ever served; the rest are there to recover by hand, and each can be
/// 50 MiB.
const KEEP: i64 = 3;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Origin {
    Hpy,
    Dashboard,
    /// A template install, upgrade, or removal.
    Template,
}

impl Origin {
    pub fn as_str(self) -> &'static str {
        match self {
            Origin::Hpy => "hpy",
            Origin::Dashboard => "dashboard",
            Origin::Template => "template",
        }
    }

    /// Anything else is `hpy`, which is the column's default and what every
    /// row stored before the column existed was.
    fn from_column(value: &str) -> Self {
        match value {
            "dashboard" => Origin::Dashboard,
            "template" => Origin::Template,
            _ => Origin::Hpy,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Deployment {
    pub id: i64,
    pub sha256: String,
    pub deployed_at: String,
    pub deployed_by: String,
    pub origin: Origin,
    /// On a dashboard row, every resource edited since the base. Empty on an
    /// `hpy` row.
    pub edited: Vec<Edit>,
    /// On an `hpy` row, the interpreter and library versions installed when
    /// it was deployed, by plugin id. `None` on a dashboard row, and on one
    /// stored before this was recorded.
    pub plugins: Option<BTreeMap<String, String>>,
}

/// What `save` stores.
pub struct NewDeployment<'a> {
    pub sha256: &'a str,
    pub bundle: &'a [u8],
    pub deployed_by: &'a str,
    pub origin: Origin,
    pub edited: &'a [Edit],
    pub plugins: Option<&'a BTreeMap<String, String>>,
    /// The row this one replaces, `None` when nothing is deployed.
    pub parent: Option<i64>,
}

#[derive(Debug, thiserror::Error)]
pub enum SaveError {
    /// Another writer stored a successor to `parent` first.
    #[error("the deployed project changed while this one was being stored")]
    Raced,
    #[error(transparent)]
    Db(#[from] sqlx::Error),
}

const COLUMNS: &str = "id, sha256, deployed_at, deployed_by, origin, edited, plugins";

type Row = (
    i64,
    String,
    String,
    String,
    String,
    Option<String>,
    Option<String>,
);

fn from_row((id, sha256, deployed_at, deployed_by, origin, edited, plugins): Row) -> Deployment {
    Deployment {
        id,
        sha256,
        deployed_at,
        deployed_by,
        origin: Origin::from_column(&origin),
        edited: edited
            .and_then(|e| serde_json::from_str(&e).ok())
            .unwrap_or_default(),
        plugins: plugins.and_then(|p| serde_json::from_str(&p).ok()),
    }
}

/// Record a bundle as the deployed project and answer when it was deployed.
///
/// Refused with `Raced` unless `parent` is still the newest row, which is
/// how a writer that read an older current row is kept from landing over a
/// newer one, in this process or another. Two writers naming the same parent
/// are also kept apart by `parent_id` being unique: the second one's insert
/// waits for the first and then fails. A first deploy names parent `0`, so
/// two of those are kept apart the same way.
pub async fn save(
    db: &AnyPool,
    backend: DatabaseBackend,
    new: NewDeployment<'_>,
) -> Result<String, SaveError> {
    let deployed_at = now_rfc3339();
    let edited = (!new.edited.is_empty())
        .then(|| serde_json::to_string(new.edited).expect("edits serialize"));
    let plugins = new
        .plugins
        .map(|p| serde_json::to_string(p).expect("plugin versions serialize"));
    let parent = new.parent.unwrap_or(0);
    let unique = |e: &sqlx::Error| {
        e.as_database_error()
            .is_some_and(|d| d.is_unique_violation())
    };

    let mut tx = db.begin().await?;
    let inserted: Result<(i64,), sqlx::Error> = crate::db::query_as(&adapt_sql(
        "INSERT INTO happyview_project_deployments
         (sha256, bundle, deployed_at, deployed_by, origin, edited, plugins, parent_id)
         VALUES (?, ?, ?, ?, ?, ?, ?, ?)
         RETURNING id",
        backend,
    ))
    .bind(new.sha256)
    .bind(new.bundle)
    .bind(&deployed_at)
    .bind(new.deployed_by)
    .bind(new.origin.as_str())
    .bind(edited)
    .bind(plugins)
    .bind(parent)
    .fetch_one(&mut *tx)
    .await;
    let id = match inserted {
        Ok((id,)) => id,
        Err(e) if unique(&e) => return Err(SaveError::Raced),
        Err(e) => return Err(e.into()),
    };
    // The newest row below this one is the parent, or nothing came between.
    let (before,): (i64,) = crate::db::query_as(&adapt_sql(
        "SELECT COALESCE(MAX(id), 0) FROM happyview_project_deployments WHERE id < ?",
        backend,
    ))
    .bind(id)
    .fetch_one(&mut *tx)
    .await?;
    if before != parent {
        tx.rollback().await?;
        return Err(SaveError::Raced);
    }
    // The base is kept whatever its age: without it a drift check has
    // nothing to compare with, and sync nothing to merge from.
    crate::db::query(&adapt_sql(
        "DELETE FROM happyview_project_deployments
         WHERE id NOT IN
             (SELECT id FROM happyview_project_deployments ORDER BY id DESC LIMIT ?)
         AND id <> COALESCE(
             (SELECT MAX(id) FROM happyview_project_deployments WHERE origin = 'hpy'), 0)",
        backend,
    ))
    .bind(KEEP)
    .execute(&mut *tx)
    .await?;
    match tx.commit().await {
        Ok(()) => Ok(deployed_at),
        Err(e) if unique(&e) => Err(SaveError::Raced),
        Err(e) => Err(e.into()),
    }
}

/// Record the plugins installed at a redeploy of the bytes already stored.
pub async fn set_plugins(
    db: &AnyPool,
    backend: DatabaseBackend,
    id: i64,
    plugins: &BTreeMap<String, String>,
) -> Result<(), sqlx::Error> {
    crate::db::query(&adapt_sql(
        "UPDATE happyview_project_deployments SET plugins = ? WHERE id = ?",
        backend,
    ))
    .bind(serde_json::to_string(plugins).expect("plugin versions serialize"))
    .bind(id)
    .execute(db)
    .await?;
    Ok(())
}

/// The project being served, if one was ever deployed.
pub async fn current(
    db: &AnyPool,
    backend: DatabaseBackend,
) -> Result<Option<Deployment>, sqlx::Error> {
    let row: Option<Row> = crate::db::query_as(&adapt_sql(
        &format!("SELECT {COLUMNS} FROM happyview_project_deployments ORDER BY id DESC LIMIT 1"),
        backend,
    ))
    .fetch_optional(db)
    .await?;
    Ok(row.map(from_row))
}

/// The newest row `hpy happyview deploy` stored.
pub async fn base(
    db: &AnyPool,
    backend: DatabaseBackend,
) -> Result<Option<Deployment>, sqlx::Error> {
    let row: Option<Row> = crate::db::query_as(&adapt_sql(
        &format!(
            "SELECT {COLUMNS} FROM happyview_project_deployments
             WHERE origin = 'hpy' ORDER BY id DESC LIMIT 1"
        ),
        backend,
    ))
    .fetch_optional(db)
    .await?;
    Ok(row.map(from_row))
}

/// The current deployment with its archive, for a boot to unpack.
pub async fn current_bundle(
    db: &AnyPool,
    backend: DatabaseBackend,
) -> Result<Option<(Deployment, Vec<u8>)>, sqlx::Error> {
    let Some(current) = current(db, backend).await? else {
        return Ok(None);
    };
    let archive = archive(db, backend, current.id).await?;
    Ok(archive.map(|a| (current, a)))
}

/// The archive of a kept row.
pub async fn archive(
    db: &AnyPool,
    backend: DatabaseBackend,
    id: i64,
) -> Result<Option<Vec<u8>>, sqlx::Error> {
    let row: Option<(Vec<u8>,)> = crate::db::query_as(&adapt_sql(
        "SELECT bundle FROM happyview_project_deployments WHERE id = ?",
        backend,
    ))
    .bind(id)
    .fetch_optional(db)
    .await?;
    Ok(row.map(|(b,)| b))
}

/// The archive of the newest kept row with this hash.
pub async fn archive_by_sha(
    db: &AnyPool,
    backend: DatabaseBackend,
    sha256: &str,
) -> Result<Option<Vec<u8>>, sqlx::Error> {
    let row: Option<(Vec<u8>,)> = crate::db::query_as(&adapt_sql(
        "SELECT bundle FROM happyview_project_deployments
         WHERE sha256 = ? ORDER BY id DESC LIMIT 1",
        backend,
    ))
    .bind(sha256)
    .fetch_optional(db)
    .await?;
    Ok(row.map(|(b,)| b))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::migrated_memory_pool;

    const SQLITE: DatabaseBackend = DatabaseBackend::Sqlite;

    fn hpy<'a>(sha256: &'a str, bundle: &'a [u8], parent: Option<i64>) -> NewDeployment<'a> {
        NewDeployment {
            sha256,
            bundle,
            deployed_by: "did:plc:one",
            origin: Origin::Hpy,
            edited: &[],
            plugins: None,
            parent,
        }
    }

    fn dashboard<'a>(sha256: &'a str, edited: &'a [Edit], parent: i64) -> NewDeployment<'a> {
        NewDeployment {
            sha256,
            bundle: b"edited",
            deployed_by: "did:plc:two",
            origin: Origin::Dashboard,
            edited,
            plugins: None,
            parent: Some(parent),
        }
    }

    async fn ids(db: &AnyPool) -> Vec<i64> {
        let rows: Vec<(i64,)> =
            crate::db::query_as("SELECT id FROM happyview_project_deployments ORDER BY id")
                .fetch_all(db)
                .await
                .unwrap();
        rows.into_iter().map(|(id,)| id).collect()
    }

    #[tokio::test]
    async fn nothing_is_current_until_something_is_deployed() {
        let db = migrated_memory_pool().await;
        assert_eq!(current(&db, SQLITE).await.unwrap(), None);
        assert_eq!(base(&db, SQLITE).await.unwrap(), None);
        assert!(current_bundle(&db, SQLITE).await.unwrap().is_none());
    }

    #[tokio::test]
    async fn the_newest_deployment_is_current() {
        let db = migrated_memory_pool().await;
        save(&db, SQLITE, hpy("aaa", b"first", None)).await.unwrap();
        let at = save(&db, SQLITE, hpy("bbb", b"second", Some(1)))
            .await
            .unwrap();

        let (deployment, bundle) = current_bundle(&db, SQLITE).await.unwrap().unwrap();
        assert_eq!(deployment.sha256, "bbb");
        assert_eq!(deployment.deployed_at, at);
        assert_eq!(deployment.deployed_by, "did:plc:one");
        assert_eq!(deployment.origin, Origin::Hpy);
        assert_eq!(bundle, b"second");
        assert_eq!(current(&db, SQLITE).await.unwrap(), Some(deployment));
    }

    #[tokio::test]
    async fn only_the_newest_few_are_kept() {
        let db = migrated_memory_pool().await;
        let mut parent = None;
        for i in 0..(KEEP + 2) {
            save(&db, SQLITE, hpy(&i.to_string(), b"x", parent))
                .await
                .unwrap();
            parent = current(&db, SQLITE).await.unwrap().map(|d| d.id);
        }
        assert_eq!(ids(&db).await.len() as i64, KEEP);
        assert_eq!(
            current(&db, SQLITE).await.unwrap().unwrap().sha256,
            (KEEP + 1).to_string()
        );
    }

    #[tokio::test]
    async fn the_base_outlives_any_number_of_dashboard_edits() {
        let db = migrated_memory_pool().await;
        save(&db, SQLITE, hpy("base", b"base", None)).await.unwrap();
        let mut parent = 1;
        for i in 0..(KEEP + 3) {
            save(&db, SQLITE, dashboard(&format!("edit{i}"), &[], parent))
                .await
                .unwrap();
            parent = current(&db, SQLITE).await.unwrap().unwrap().id;
        }
        let kept = ids(&db).await;
        assert_eq!(kept.len() as i64, KEEP + 1, "{kept:?}");
        assert_eq!(kept[0], 1);
        let base = base(&db, SQLITE).await.unwrap().unwrap();
        assert_eq!(base.sha256, "base");
        assert_eq!(
            archive_by_sha(&db, SQLITE, "base").await.unwrap().unwrap(),
            b"base"
        );
        assert_eq!(
            current(&db, SQLITE).await.unwrap().unwrap().origin,
            Origin::Dashboard
        );
    }

    #[tokio::test]
    async fn a_second_successor_to_the_same_row_is_refused() {
        let db = migrated_memory_pool().await;
        save(&db, SQLITE, hpy("base", b"base", None)).await.unwrap();
        save(&db, SQLITE, dashboard("one", &[], 1)).await.unwrap();
        let second = save(&db, SQLITE, dashboard("two", &[], 1)).await;
        assert!(matches!(second, Err(SaveError::Raced)), "{second:?}");
        assert_eq!(current(&db, SQLITE).await.unwrap().unwrap().sha256, "one");
    }

    #[tokio::test]
    async fn a_writer_that_read_a_pruned_row_is_refused() {
        // Another process stored a run of edits after this writer read row 2;
        // rows 2 and 3 are pruned by then, so the unique parent alone would
        // let it land over every one of them.
        let db = migrated_memory_pool().await;
        save(&db, SQLITE, hpy("base", b"base", None)).await.unwrap();
        let mut parent = 1;
        for i in 0..(KEEP + 2) {
            save(&db, SQLITE, dashboard(&format!("edit{i}"), &[], parent))
                .await
                .unwrap();
            parent = current(&db, SQLITE).await.unwrap().unwrap().id;
        }
        assert!(!ids(&db).await.contains(&3), "{:?}", ids(&db).await);
        let stale = save(&db, SQLITE, dashboard("stale", &[], 2)).await;
        assert!(matches!(stale, Err(SaveError::Raced)), "{stale:?}");
        assert_ne!(current(&db, SQLITE).await.unwrap().unwrap().sha256, "stale");
    }

    #[tokio::test]
    async fn two_first_deploys_cannot_both_land() {
        let db = migrated_memory_pool().await;
        save(&db, SQLITE, hpy("one", b"one", None)).await.unwrap();
        let second = save(&db, SQLITE, hpy("two", b"two", None)).await;
        assert!(matches!(second, Err(SaveError::Raced)), "{second:?}");
    }

    #[tokio::test]
    async fn edits_and_plugins_round_trip() {
        let db = migrated_memory_pool().await;
        let plugins = BTreeMap::from([("lua".to_string(), "1.2.0".to_string())]);
        save(
            &db,
            SQLITE,
            NewDeployment {
                plugins: Some(&plugins),
                ..hpy("base", b"base", None)
            },
        )
        .await
        .unwrap();
        assert_eq!(
            base(&db, SQLITE).await.unwrap().unwrap().plugins,
            Some(plugins)
        );

        let edited = vec![Edit {
            kind: super::super::drift::Kind::Lexicon,
            id: "com.example.thing".into(),
            path: "src/lexicons/com/example/thing.json".into(),
            key: vec![],
            at: "2026-11-29T00:00:00Z".into(),
            by: "did:plc:two".into(),
        }];
        save(&db, SQLITE, dashboard("one", &edited, 1))
            .await
            .unwrap();
        assert_eq!(current(&db, SQLITE).await.unwrap().unwrap().edited, edited);
    }
}
