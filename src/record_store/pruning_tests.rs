//! HAP-860: on a record table partitioned by collection, as the network
//! store's is, a read of one collection locks only that collection's
//! partition. The store forces custom plans, so this holds past the fifth
//! run of a statement, where Postgres would otherwise plan it generically
//! and lock every partition. Ids found are kept per route, so the lookup
//! runs once.

use happyview_plugin_sdk::wire::{BacklinksQuery, RecordsCount, RecordsQuery, RecordsSearch, Sort};
use serde_json::json;
use sqlx::AnyPool;
use sqlx::pool::PoolOptions;

use super::*;

const POST: &str = "app.test.prune.post";
const LIKE: &str = "app.test.prune.like";
const OTHERS: [&str; 3] = ["app.test.prune.a", "app.test.prune.b", "app.test.prune.c"];
const DID: &str = "did:plc:prune";

/// Past the five custom plans after which Postgres weighs a generic one.
const EXECUTIONS: usize = 8;

const LOCKED: &str = "SELECT DISTINCT l.relation::regclass::text FROM pg_locks l \
     JOIN pg_inherits i ON i.inhrelid = l.relation \
     WHERE l.pid = pg_backend_pid() AND i.inhparent = 'happyview_records_v2'::regclass \
     ORDER BY 1";

/// Rebuild `happyview_records_v2` as a table partitioned by collection, with
/// a partition for each of `nsids` and a default one. Returns each NSID's
/// partition, in order.
async fn partition(pool: &AnyPool, nsids: &[&str]) -> Vec<String> {
    let mut statements = vec![
        "CREATE SEQUENCE records_partitioned_id".to_string(),
        "CREATE TABLE records_partitioned (LIKE happyview_records_v2) \
         PARTITION BY LIST (collection_id)"
            .to_string(),
        "ALTER TABLE records_partitioned \
         ALTER COLUMN id SET DEFAULT nextval('records_partitioned_id')"
            .to_string(),
        "DROP TABLE happyview_records_v2 CASCADE".to_string(),
        "ALTER TABLE records_partitioned RENAME TO happyview_records_v2".to_string(),
        "CREATE UNIQUE INDEX idx_records_v2_identity \
         ON happyview_records_v2 (did_id, collection_id, rkey)"
            .to_string(),
        "CREATE INDEX idx_records_v2_collection_indexed_at \
         ON happyview_records_v2 (collection_id, indexed_at)"
            .to_string(),
        "CREATE INDEX idx_records_v2_collection_created_at_id \
         ON happyview_records_v2 (collection_id, created_at DESC, id DESC)"
            .to_string(),
        "CREATE TABLE records_default PARTITION OF happyview_records_v2 DEFAULT".to_string(),
    ];
    let mut leaves = Vec::new();
    for nsid in nsids {
        let id: i64 = crate::db::query_scalar(
            "INSERT INTO happyview_collections (nsid) VALUES ($1) RETURNING id",
        )
        .bind(*nsid)
        .fetch_one(pool)
        .await
        .expect("intern a collection");
        let leaf = format!("records_c{id}");
        statements.push(format!(
            "CREATE TABLE {leaf} PARTITION OF happyview_records_v2 FOR VALUES IN ({id})"
        ));
        leaves.push(leaf);
    }
    for statement in statements {
        crate::db::query(&statement)
            .execute(pool)
            .await
            .unwrap_or_else(|e| panic!("{statement}: {e}"));
    }
    leaves
}

fn record(collection: &str, rkey: &str, body: serde_json::Value) -> PreparedRecord {
    PreparedRecord {
        did: DID.to_string(),
        collection: collection.to_string(),
        rkey: rkey.to_string(),
        record_json: body.to_string(),
        cid: "c".to_string(),
        rev: None,
    }
}

/// The record partitions `read` locks, run [`EXECUTIONS`] times in one
/// transaction on `pool`'s only connection.
async fn leaves_locked(pool: &AnyPool, read: impl AsyncFn()) -> Vec<String> {
    let mut conn = pool.acquire().await.expect("acquire");
    crate::db::query("BEGIN")
        .execute(&mut *conn)
        .await
        .expect("begin");
    drop(conn);
    for _ in 0..EXECUTIONS {
        read().await;
    }
    let mut conn = pool.acquire().await.expect("acquire");
    let locked = crate::db::query_scalar::<String>(LOCKED)
        .fetch_all(&mut *conn)
        .await
        .expect("read the locks");
    crate::db::query("ROLLBACK")
        .execute(&mut *conn)
        .await
        .expect("rollback");
    locked
}

#[tokio::test]
async fn a_read_of_one_collection_locks_only_its_partition() {
    for db in crate::test_support::isolated_pools().await {
        if db.backend != DatabaseBackend::Postgres {
            db.finish().await;
            continue;
        }
        let nsids: Vec<&str> = [POST, LIKE].into_iter().chain(OTHERS).collect();
        let leaves = partition(&db.pool, &nsids).await;
        let (post_leaf, like_leaf) = (vec![leaves[0].clone()], vec![leaves[1].clone()]);

        let post = |i: usize| format!("at://{DID}/{POST}/p{i}");
        let mut records: Vec<PreparedRecord> = (0..3)
            .map(|i| record(POST, &format!("p{i}"), json!({ "title": format!("t{i}") })))
            .collect();
        records
            .extend((0..3).map(|i| record(LIKE, &format!("l{i}"), json!({ "subject": post(i) }))));
        records.extend(OTHERS.map(|nsid| record(nsid, "o", json!({ "title": "t0" }))));
        RecordStore::new(db.pool.clone(), DatabaseBackend::Postgres)
            .write_network(&db.pool, &records)
            .await
            .expect("seed");

        let pool = PoolOptions::<sqlx::Any>::new()
            .max_connections(1)
            .after_connect(|conn, _| {
                Box::pin(async move {
                    crate::db::query("SET plan_cache_mode = force_custom_plan")
                        .execute(conn)
                        .await
                        .map(|_| ())
                })
            })
            .connect_with((*db.pool.connect_options()).clone())
            .await
            .expect("connect");
        let backend = DatabaseBackend::Postgres;
        let store = RecordStore::new(pool.clone(), backend);
        let route = store.read_route(Some(POST));
        let title = query::record_text_field_sql("title").expect("a field");
        let uri = post(1);

        let checks: Vec<(&str, &Vec<String>, Vec<String>)> = vec![
            (
                "count_collection",
                &post_leaf,
                leaves_locked(&pool, async || {
                    assert_eq!(store.count_collection(POST).await.unwrap(), 3);
                })
                .await,
            ),
            (
                "get",
                &post_leaf,
                leaves_locked(&pool, async || {
                    assert!(store.get(&uri).await.unwrap().is_some());
                })
                .await,
            ),
            (
                "stored_cid",
                &post_leaf,
                leaves_locked(&pool, async || {
                    assert!(store.stored_cid(&uri).await.unwrap().is_some());
                })
                .await,
            ),
            (
                "stored_version_on",
                &post_leaf,
                leaves_locked(&pool, async || {
                    assert!(
                        RecordStore::stored_version_on(&route, &uri)
                            .await
                            .unwrap()
                            .is_some()
                    );
                })
                .await,
            ),
            (
                "list_recent",
                &post_leaf,
                leaves_locked(&pool, async || {
                    assert_eq!(
                        store
                            .list_recent(POST, Some(DID), 10, 0)
                            .await
                            .unwrap()
                            .len(),
                        3
                    );
                })
                .await,
            ),
            (
                "list_filtered",
                &post_leaf,
                leaves_locked(&pool, async || {
                    let filter = RecordListFilter {
                        field: Some(("title".into(), json!("t1"))),
                        ..RecordListFilter::default()
                    };
                    assert_eq!(
                        store
                            .list_filtered(POST, &filter, 10, 0)
                            .await
                            .unwrap()
                            .len(),
                        1
                    );
                })
                .await,
            ),
            (
                "lookup_by_text_field",
                &post_leaf,
                leaves_locked(&pool, async || {
                    assert!(
                        store
                            .lookup_by_text_field(POST, &title, "t2")
                            .await
                            .unwrap()
                            .is_some()
                    );
                })
                .await,
            ),
            (
                "records_query",
                &post_leaf,
                leaves_locked(&pool, async || {
                    let spec = RecordsQuery {
                        collection: POST.into(),
                        did: Some(DID.into()),
                        filter: None,
                        sort: None,
                        limit: Some(10),
                        cursor: None,
                    };
                    let page =
                        query::records_query(&pool, backend, &CollectionIds::default(), spec)
                            .await
                            .unwrap();
                    assert_eq!(page.records.len(), 3);
                })
                .await,
            ),
            (
                "records_query sorted",
                &post_leaf,
                leaves_locked(&pool, async || {
                    let spec = RecordsQuery {
                        collection: POST.into(),
                        did: None,
                        filter: None,
                        sort: Some(Sort {
                            field: "title".into(),
                            direction: "desc".into(),
                        }),
                        limit: Some(10),
                        cursor: None,
                    };
                    let page =
                        query::records_query(&pool, backend, &CollectionIds::default(), spec)
                            .await
                            .unwrap();
                    assert_eq!(page.records.len(), 3);
                })
                .await,
            ),
            (
                "records_count",
                &post_leaf,
                leaves_locked(&pool, async || {
                    let spec = RecordsCount {
                        collection: POST.into(),
                        did: None,
                        filter: None,
                    };
                    assert_eq!(
                        query::records_count(&pool, backend, &CollectionIds::default(), spec)
                            .await
                            .unwrap(),
                        3
                    );
                })
                .await,
            ),
            (
                "records_search",
                &post_leaf,
                leaves_locked(&pool, async || {
                    let spec = RecordsSearch {
                        collection: POST.into(),
                        field: "title".into(),
                        query: "t".into(),
                        limit: None,
                    };
                    let found =
                        query::records_search(&pool, backend, &CollectionIds::default(), spec)
                            .await
                            .unwrap();
                    assert_eq!(found.len(), 3);
                })
                .await,
            ),
            (
                "records_get",
                &post_leaf,
                leaves_locked(&pool, async || {
                    assert!(
                        query::records_get(&pool, backend, &CollectionIds::default(), &uri)
                            .await
                            .unwrap()
                            .is_some()
                    );
                })
                .await,
            ),
            (
                "backlinks_query",
                &like_leaf,
                leaves_locked(&pool, async || {
                    let spec = BacklinksQuery {
                        uri: uri.clone(),
                        collection: LIKE.into(),
                        did: None,
                        limit: Some(10),
                        cursor: None,
                    };
                    let page =
                        query::backlinks_query(&pool, backend, &CollectionIds::default(), spec)
                            .await
                            .unwrap();
                    assert_eq!(page.records.len(), 1);
                })
                .await,
            ),
        ];
        for (read, expected, locked) in checks {
            assert_eq!(&locked, expected, "{read}");
        }
        pool.close().await;
        db.finish().await;
    }
}

/// A read looks a collection's id up once per route; a collection not yet
/// interned is looked up again on the next read.
#[tokio::test]
async fn a_found_collection_id_is_kept_and_a_missing_one_is_not() {
    for db in crate::test_support::isolated_pools().await {
        if db.backend != DatabaseBackend::Postgres {
            db.finish().await;
            continue;
        }
        let store = RecordStore::new(db.pool.clone(), db.backend);
        let ids = CollectionIds::default();
        let count = async |collection: &str| {
            let spec = RecordsCount {
                collection: collection.to_string(),
                filter: None,
                did: None,
            };
            query::records_count(&db.pool, db.backend, &ids, spec)
                .await
                .unwrap()
        };
        store
            .write_network(&db.pool, &[record(POST, "p0", json!({}))])
            .await
            .expect("seed");
        assert_eq!(store.count_collection(POST).await.unwrap(), 1);
        assert_eq!(store.count_collection(LIKE).await.unwrap(), 0);
        assert_eq!(count(POST).await, 1);
        assert_eq!(count(LIKE).await, 0);
        crate::db::query("UPDATE happyview_collections SET nsid = $1 WHERE nsid = $2")
            .bind(OTHERS[0])
            .bind(POST)
            .execute(&db.pool)
            .await
            .expect("rename");
        assert_eq!(store.count_collection(POST).await.unwrap(), 1);
        assert_eq!(count(POST).await, 1);
        store
            .write_network(&db.pool, &[record(LIKE, "l0", json!({}))])
            .await
            .expect("seed");
        assert_eq!(store.count_collection(LIKE).await.unwrap(), 1);
        assert_eq!(count(LIKE).await, 1);
        db.finish().await;
    }
}
