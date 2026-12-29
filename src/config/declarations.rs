//! What the configuration declares that has to exist as rows before any
//! worker or request reads the tables involved. Every step here is
//! idempotent and runs on every boot; failures are logged, not fatal,
//! because an unreachable network or a database hiccup at boot should not
//! keep the rest of the instance down.

use sqlx::AnyPool;
use tracing::{error, info};

use super::Config;
use super::project::ProjectConfig;
use crate::admin::auth::{SuperadminSeed, ensure_configured_superadmin};
use crate::catalog::LexiconCatalog;
use crate::db::DatabaseBackend;

pub async fn apply_at_boot(
    config: &Config,
    db: &AnyPool,
    backend: DatabaseBackend,
    http: &reqwest::Client,
    lexicons: &LexiconCatalog,
) {
    let project = config.project.as_deref();
    apply_with(config, db, backend, lexicons, |nsid| async move {
        let (backfill, indexed) = declared_settings(project, &nsid);
        crate::admin::network_lexicons::track_network_lexicon(
            http,
            &config.plc_url,
            db,
            backend,
            lexicons,
            &nsid,
            backfill,
            indexed,
            &[],
        )
        .await
    })
    .await;
}

/// `apply_at_boot` with the per-NSID network-lexicon tracker injected, since
/// the real one resolves over DNS.
async fn apply_with<T, Fut>(
    config: &Config,
    db: &AnyPool,
    backend: DatabaseBackend,
    lexicons: &LexiconCatalog,
    track: T,
) where
    T: Fn(String) -> Fut,
    Fut: std::future::Future<
            Output = Result<
                crate::admin::network_lexicons::TrackedNetworkLexicon,
                crate::error::AppError,
            >,
        >,
{
    if let Some(did) = config.superadmin_did.as_deref() {
        match ensure_configured_superadmin(db, backend, did).await {
            Ok(SuperadminSeed::Created) => info!(did, "created the configured superadmin"),
            Ok(SuperadminSeed::Promoted) => info!(did, "promoted the configured superadmin"),
            Ok(SuperadminSeed::Unchanged) => {}
            Err(e) => error!(
                did,
                "could not seed the configured superadmin: {e}; no one can be bootstrapped as admin until seeding succeeds, restart to retry"
            ),
        }
    }

    let Some(project) = config.project.as_deref() else {
        return;
    };
    declare_with(project, db, backend, lexicons, track).await;
}

/// The project's `[labels]` and `[network_lexicons]` as rows, for a project
/// that arrives after boot: a deployed one. Same steps, same idempotence.
pub async fn apply_project_declarations(
    project: &ProjectConfig,
    plc_url: &str,
    db: &AnyPool,
    backend: DatabaseBackend,
    http: &reqwest::Client,
    lexicons: &LexiconCatalog,
) {
    declare_with(project, db, backend, lexicons, |nsid| async move {
        let (backfill, indexed) = declared_settings(Some(project), &nsid);
        crate::admin::network_lexicons::track_network_lexicon(
            http,
            plc_url,
            db,
            backend,
            lexicons,
            &nsid,
            backfill,
            indexed,
            &[],
        )
        .await
    })
    .await;
}

/// The `backfill` and `indexed` settings `[lexicons."<nsid>"]` gives a
/// declared network lexicon, which apply when it is first tracked.
fn declared_settings(project: Option<&ProjectConfig>, nsid: &str) -> (bool, Option<bool>) {
    let found = project.and_then(|p| p.network_lexicon_override(nsid));
    (
        found.and_then(|o| o.backfill).unwrap_or(false),
        found.and_then(|o| o.indexed),
    )
}

async fn declare_with<T, Fut>(
    project: &ProjectConfig,
    db: &AnyPool,
    backend: DatabaseBackend,
    lexicons: &LexiconCatalog,
    track: T,
) where
    T: Fn(String) -> Fut,
    Fut: std::future::Future<
            Output = Result<
                crate::admin::network_lexicons::TrackedNetworkLexicon,
                crate::error::AppError,
            >,
        >,
{
    match crate::labeler::ensure_declared_subscriptions(db, backend, &project.labels.subscribe)
        .await
    {
        Ok(0) => {}
        Ok(added) => info!(added, "subscribed to labelers declared in happyview.toml"),
        Err(e) => error!("could not subscribe to the labelers declared in happyview.toml: {e}"),
    }

    match crate::jobs::schedule::sync_project(db, backend, &project.jobs).await {
        Ok(synced) => {
            if !(synced.created.is_empty()
                && synced.updated.is_empty()
                && synced.deleted.is_empty())
            {
                info!(
                    created = ?synced.created,
                    updated = ?synced.updated,
                    deleted = ?synced.deleted,
                    "synced the job schedules declared in happyview.toml"
                );
            }
            for id in synced.taken {
                error!(
                    id,
                    "happyview.toml declares job schedule {id}, but a schedule made through the admin API already has that id; rename one of them"
                );
            }
        }
        Err(e) => error!("could not sync the job schedules declared in happyview.toml: {e}"),
    }

    match crate::xrpc_cache::policy::sync_project(db, backend, lexicons, &project.caches).await {
        Ok(synced) => {
            if !(synced.created.is_empty()
                && synced.updated.is_empty()
                && synced.deleted.is_empty())
            {
                info!(
                    created = ?synced.created,
                    updated = ?synced.updated,
                    deleted = ?synced.deleted,
                    "synced the XRPC caches declared in happyview.toml"
                );
            }
            for nsid in synced.taken {
                error!(
                    nsid,
                    "happyview.toml caches {nsid}, but the admin API already does; delete that cache or this entry"
                );
            }
            for (nsid, why) in synced.refused {
                error!(
                    nsid,
                    "happyview.toml caches {nsid}, which can't be cached: {why}"
                );
            }
        }
        Err(e) => error!("could not sync the XRPC caches declared in happyview.toml: {e}"),
    }

    if let Err(e) = crate::admin::network_lexicons::track_declared(
        lexicons,
        db,
        backend,
        &project.network_lexicons.include,
        track,
    )
    .await
    {
        error!("could not read lexicons to apply happyview.toml's [network_lexicons]: {e}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::DatabaseBackend;
    use crate::test_support::migrated_memory_pool;

    fn config_with(superadmin: Option<&str>) -> Config {
        let mut config = crate::test_support::test_config(DatabaseBackend::Sqlite);
        config.superadmin_did = superadmin.map(str::to_string);
        config
    }

    #[tokio::test]
    async fn boot_subscribes_the_declared_labelers() {
        let db = migrated_memory_pool().await;
        let mut config = config_with(None);
        config.project = Some(std::sync::Arc::new(
            crate::config::project::parse_project_config(
                "[labels]\nsubscribe = [\"did:plc:declared\"]\n",
                std::path::Path::new("happyview.toml"),
            )
            .unwrap(),
        ));
        apply_at_boot(
            &config,
            &db,
            DatabaseBackend::Sqlite,
            &reqwest::Client::new(),
            &crate::catalog::LexiconCatalog::detached(),
        )
        .await;
        let row: Option<(String,)> =
            crate::db::query_as("SELECT did FROM happyview_labeler_subscriptions WHERE did = ?")
                .bind("did:plc:declared")
                .fetch_optional(&db)
                .await
                .unwrap();
        assert!(row.is_some());
    }

    #[tokio::test]
    async fn boot_seeds_the_configured_superadmin() {
        let db = migrated_memory_pool().await;
        let config = config_with(Some("did:plc:boss"));
        apply_at_boot(
            &config,
            &db,
            DatabaseBackend::Sqlite,
            &reqwest::Client::new(),
            &crate::catalog::LexiconCatalog::detached(),
        )
        .await;
        let row: Option<(i32,)> =
            crate::db::query_as("SELECT is_super FROM happyview_users WHERE did = ?")
                .bind("did:plc:boss")
                .fetch_optional(&db)
                .await
                .unwrap();
        assert_eq!(row, Some((1,)));
    }

    #[test]
    fn a_declared_network_lexicon_takes_its_settings_from_the_project() {
        let project = crate::config::project::parse_project_config(
            "[network_lexicons]\ninclude = [\"at.example.a\"]\n[lexicons.\"at.example.a\"]\nbackfill = true\nindexed = false\n",
            std::path::Path::new("happyview.toml"),
        )
        .unwrap();
        assert_eq!(
            declared_settings(Some(&project), "at.example.a"),
            (true, Some(false))
        );
        assert_eq!(
            declared_settings(Some(&project), "at.example.b"),
            (false, None)
        );
        assert_eq!(declared_settings(None, "at.example.a"), (false, None));
    }

    #[tokio::test]
    async fn boot_hands_the_declared_network_lexicons_to_the_tracker() {
        let db = migrated_memory_pool().await;
        let mut config = config_with(None);
        config.project = Some(std::sync::Arc::new(
            crate::config::project::parse_project_config(
                "[network_lexicons]\ninclude = [\"at.example.declared\"]\n",
                std::path::Path::new("happyview.toml"),
            )
            .unwrap(),
        ));
        let seen = std::sync::Mutex::new(Vec::new());
        apply_with(
            &config,
            &db,
            DatabaseBackend::Sqlite,
            &crate::catalog::LexiconCatalog::detached(),
            |nsid| {
                seen.lock().unwrap().push(nsid);
                async {
                    Ok(crate::admin::network_lexicons::TrackedNetworkLexicon {
                        authority_did: "did:plc:x".into(),
                        revision: 1,
                        is_record: true,
                        indexed: true,
                    })
                }
            },
        )
        .await;
        assert_eq!(
            *seen.lock().unwrap(),
            vec!["at.example.declared".to_string()]
        );
    }
}
