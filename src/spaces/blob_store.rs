//! HappyView's own copies of space blobs, for the repos it holds.
//!
//! Proposal 0016 stores a space blob on the authoring repo's host. For a
//! `polyfill` repo that host is HappyView, so it has to hold the bytes: the
//! author's PDS receives the upload but no record there ever references it,
//! so the PDS keeps it only as a temporary upload and never serves it.
//!
//! The life of a copy:
//!
//! 1. `com.atproto.repo.uploadBlob` through HappyView keeps a copy, under the
//!    uploader's DID, besides forwarding the upload to their PDS as before. A
//!    blob over [`max_bytes`] isn't copied.
//! 2. A space record that references the blob, in a repo of the uploader's,
//!    holds it: every record write indexes its blob refs in
//!    `happyview_space_blob_refs`, and deleting the record, or its space,
//!    drops them.
//! 3. [`sweep`] deletes copies older than [`UNREFERENCED_TTL`] that no record
//!    holds, so an upload nothing used, and a blob whose last record went,
//!    are both removed.
//! 4. When a repo moves to its author's PDS, the migration uploads the copies
//!    its records reference, so the PDS has them for the replayed writes.
//!
//! A copy is only held by a record in a repo HappyView holds: once a repo has
//! moved to its author's PDS, which then serves its blobs, its records stop
//! holding copies and the sweep releases them.
//!
//! A blob uploaded straight to the PDS, bypassing HappyView, has no copy, and
//! can't be served for a `polyfill` repo. Nor can one uploaded before
//! HappyView kept copies.

use std::time::Duration;

use axum::body::Bytes;
use axum::http::StatusCode;

use crate::AppState;
use crate::db::{DatabaseBackend, adapt_sql, now_rfc3339};
use crate::error::AppError;

/// The variable that sets [`max_bytes`].
pub const MAX_BYTES_VAR: &str = "SPACES_BLOB_MAX_BYTES";

/// The default cap: Bluesky's image limit, `app.bsky.embed.images`'s
/// `maxSize` of 2,000,000 bytes ("May be up to 2 MB, formerly limited to 1
/// MB").
pub const DEFAULT_MAX_BYTES: u64 = 2_000_000;

/// How long a copy no record holds is kept: long enough to upload a blob and
/// then write the record that references it.
pub const UNREFERENCED_TTL: Duration = Duration::from_secs(60 * 60);

/// How often [`sweep`] runs.
pub const SWEEP_EVERY: Duration = Duration::from_secs(10 * 60);

/// How many caps' worth of copies no record holds yet one DID may have at
/// once. Bounds what uploads that are never used can store.
pub const UNREFERENCED_CAPS_PER_DID: u64 = 10;

/// The largest blob HappyView reads from a PDS: Bluesky's video upload limit,
/// 100 MB, the largest blob a stock PDS takes.
pub const REMOTE_BLOB_MAX_BYTES: usize = 100 * 1024 * 1024;

/// Instance setting recording that existing records' blob refs were indexed.
const REFS_BACKFILLED_SETTING: &str = "space_blob_refs_backfilled";

/// Instance setting holding the last record uri a running backfill finished.
const REFS_BACKFILL_CURSOR_SETTING: &str = "space_blob_refs_backfill_cursor";

/// Records per backfill page, one transaction each.
const BACKFILL_PAGE_SIZE: i64 = 500;

/// Parse [`MAX_BYTES_VAR`]. Unset or blank is the default; anything that
/// isn't a positive whole number is the default too, with a warning, rather
/// than failing boot over a tuning knob.
pub fn parse_max_bytes(raw: Option<&str>) -> u64 {
    match raw.map(str::trim) {
        None | Some("") => DEFAULT_MAX_BYTES,
        Some(v) => match v.parse::<u64>() {
            Ok(n) if n > 0 => n,
            _ => {
                tracing::warn!(
                    value = v,
                    "{MAX_BYTES_VAR} is not a positive number of bytes; using {DEFAULT_MAX_BYTES}"
                );
                DEFAULT_MAX_BYTES
            }
        },
    }
}

/// The instance's cap on a space blob HappyView keeps, in bytes.
pub fn max_bytes(state: &AppState) -> u64 {
    state.config.space_blob_max_bytes
}

/// Keep a copy of an upload, if HappyView may need one and it is within the
/// caps. Failing to keep one isn't the upload's failure: the upload has
/// already reached the PDS, so it is logged rather than answered.
///
/// No copy is kept for an uploader whose every space repo has moved to their
/// PDS, which serves their blobs. An uploader with no space repo yet may be
/// about to write their first record, in a repo that starts on HappyView, so
/// they get one.
pub async fn keep_upload(state: &AppState, did: &str, mime_type: &str, bytes: &[u8]) {
    let size = bytes.len() as u64;
    let cap = max_bytes(state);
    if size > cap {
        return;
    }
    let kept = async {
        if !may_need_copies(&state.db, state.db_backend, did).await? {
            return Ok(());
        }
        let pending = unreferenced_bytes(&state.db, state.db_backend, did).await?;
        if pending.saturating_add(size) > cap.saturating_mul(UNREFERENCED_CAPS_PER_DID) {
            tracing::warn!(
                did,
                pending,
                "not keeping a copy of an upload: this account already has the most \
                 unreferenced blob copies an account may have"
            );
            return Ok(());
        }
        put(&state.db, state.db_backend, did, mime_type, bytes)
            .await
            .map(|_| ())
    }
    .await;
    if let Err(e) = kept {
        tracing::warn!(did, error = %e, "could not keep a copy of an uploaded blob");
    }
}

/// Whether `did` has a space repo HappyView holds, or none at all yet.
async fn may_need_copies(
    pool: &sqlx::AnyPool,
    backend: DatabaseBackend,
    did: &str,
) -> Result<bool, AppError> {
    let sql = adapt_sql(
        "SELECT COUNT(*), CAST(COALESCE(SUM(CASE WHEN host_mode <> 'native' THEN 1 ELSE 0 END), 0) AS BIGINT) \
         FROM happyview_space_repo_state WHERE author_did = ?",
        backend,
    );
    let (repos, held): (i64, i64) = crate::db::query_as(&sql)
        .bind(did)
        .fetch_one(pool)
        .await
        .map_err(|e| AppError::Internal(format!("failed to read repo states: {e}")))?;
    Ok(repos == 0 || held > 0)
}

/// The bytes of `did`'s copies that no record references.
async fn unreferenced_bytes(
    pool: &sqlx::AnyPool,
    backend: DatabaseBackend,
    did: &str,
) -> Result<u64, AppError> {
    let sql = adapt_sql(
        "SELECT CAST(COALESCE(SUM(b.size), 0) AS BIGINT) FROM happyview_space_blobs b \
         WHERE b.did = ? AND NOT EXISTS ( \
           SELECT 1 FROM happyview_space_blob_refs r WHERE r.did = b.did AND r.cid = b.cid)",
        backend,
    );
    let (n,): (i64,) = crate::db::query_as(&sql)
        .bind(did)
        .fetch_one(pool)
        .await
        .map_err(|e| AppError::Internal(format!("failed to total unreferenced copies: {e}")))?;
    Ok(n.max(0) as u64)
}

/// Store `bytes` under `did` and the CID they hash to. A second copy of the
/// same content for the same DID keeps the first, and restarts its clock, so
/// a re-upload is held as long as a fresh one.
pub async fn put(
    pool: &sqlx::AnyPool,
    backend: DatabaseBackend,
    did: &str,
    mime_type: &str,
    bytes: &[u8],
) -> Result<String, AppError> {
    let cid = crate::cid_verify::raw_cid(bytes)
        .ok_or_else(|| AppError::Internal("failed to compute a blob CID".into()))?
        .to_string();
    let sql = adapt_sql(
        "INSERT INTO happyview_space_blobs (did, cid, bytes, mime_type, size, created_at) \
         VALUES (?, ?, ?, ?, ?, ?) \
         ON CONFLICT (did, cid) DO UPDATE SET created_at = EXCLUDED.created_at",
        backend,
    );
    crate::db::query(&sql)
        .bind(did)
        .bind(&cid)
        .bind(bytes)
        .bind(mime_type)
        .bind(bytes.len() as i64)
        .bind(now_rfc3339())
        .execute(pool)
        .await
        .map_err(|e| AppError::Internal(format!("failed to store a space blob: {e}")))?;
    Ok(cid)
}

/// The copy of `cid` HappyView holds for `did`: its bytes and media type.
pub async fn get(
    pool: &sqlx::AnyPool,
    backend: DatabaseBackend,
    did: &str,
    cid: &str,
) -> Result<Option<(Bytes, String)>, AppError> {
    let sql = adapt_sql(
        "SELECT bytes, mime_type FROM happyview_space_blobs WHERE did = ? AND cid = ?",
        backend,
    );
    let row: Option<(Vec<u8>, String)> = crate::db::query_as(&sql)
        .bind(did)
        .bind(cid)
        .fetch_optional(pool)
        .await
        .map_err(|e| AppError::Internal(format!("failed to read a space blob: {e}")))?;
    Ok(row.map(|(bytes, mime)| (Bytes::from(bytes), mime)))
}

/// Record which blobs the record at `uri` references, replacing what it
/// referenced before. Called wherever a space record is written, in the same
/// transaction.
pub async fn index_refs(
    conn: &mut sqlx::AnyConnection,
    backend: DatabaseBackend,
    uri: &str,
    did: &str,
    record: &serde_json::Value,
) -> Result<(), AppError> {
    let sql = adapt_sql(
        "DELETE FROM happyview_space_blob_refs WHERE record_uri = ?",
        backend,
    );
    crate::db::query(&sql)
        .bind(uri)
        .execute(&mut *conn)
        .await
        .map_err(|e| AppError::Internal(format!("failed to clear a record's blob refs: {e}")))?;

    let insert = adapt_sql(
        "INSERT INTO happyview_space_blob_refs (record_uri, did, cid) VALUES (?, ?, ?) \
         ON CONFLICT (record_uri, cid) DO NOTHING",
        backend,
    );
    // Restarting the copy's clock in the same transaction locks its row, so
    // a sweep running alongside waits for this write and then sees the copy
    // as fresh, rather than deleting it on the strength of refs it can't see
    // yet.
    let touch = adapt_sql(
        "UPDATE happyview_space_blobs SET created_at = ? WHERE did = ? AND cid = ?",
        backend,
    );
    let now = now_rfc3339();
    for cid in crate::record_refs::extract_blob_cids(record) {
        crate::db::query(&insert)
            .bind(uri)
            .bind(did)
            .bind(&cid)
            .execute(&mut *conn)
            .await
            .map_err(|e| AppError::Internal(format!("failed to index a blob ref: {e}")))?;
        crate::db::query(&touch)
            .bind(&now)
            .bind(did)
            .bind(&cid)
            .execute(&mut *conn)
            .await
            .map_err(|e| AppError::Internal(format!("failed to touch a blob copy: {e}")))?;
    }
    Ok(())
}

/// Index the blob refs of records written before refs were kept, at most
/// once per instance. Keyset-paged on the record uri, one transaction per
/// page with a resume cursor, so an interrupted run picks up where it
/// stopped. Answers how many records it indexed, or `None` when it had
/// already run.
pub async fn backfill_refs_once(
    pool: &sqlx::AnyPool,
    backend: DatabaseBackend,
) -> Result<Option<u64>, AppError> {
    let setting = |e: sqlx::Error| AppError::Internal(format!("backfill bookkeeping failed: {e}"));
    if crate::record_refs::get_setting(pool, backend, REFS_BACKFILLED_SETTING)
        .await
        .map_err(setting)?
        .is_some()
    {
        return Ok(None);
    }
    let mut cursor = crate::record_refs::get_setting(pool, backend, REFS_BACKFILL_CURSOR_SETTING)
        .await
        .map_err(setting)?
        .unwrap_or_default();
    let page_sql = adapt_sql(
        "SELECT uri, author_did, record FROM happyview_space_records WHERE uri > ? ORDER BY uri LIMIT ?",
        backend,
    );
    let insert = adapt_sql(
        "INSERT INTO happyview_space_blob_refs (record_uri, did, cid) VALUES (?, ?, ?) \
         ON CONFLICT (record_uri, cid) DO NOTHING",
        backend,
    );
    let mut records = 0u64;
    loop {
        let rows: Vec<(String, String, String)> = crate::db::query_as(&page_sql)
            .bind(&cursor)
            .bind(BACKFILL_PAGE_SIZE)
            .fetch_all(pool)
            .await
            .map_err(|e| AppError::Internal(format!("failed to read space records: {e}")))?;
        let Some(last) = rows.last().map(|r| r.0.clone()) else {
            break;
        };
        let mut tx = crate::db::begin_write(pool, backend)
            .await
            .map_err(|e| AppError::Internal(format!("failed to begin transaction: {e}")))?;
        for (uri, did, record) in &rows {
            let Ok(value) = serde_json::from_str::<serde_json::Value>(record) else {
                continue;
            };
            for cid in crate::record_refs::extract_blob_cids(&value) {
                crate::db::query(&insert)
                    .bind(uri)
                    .bind(did)
                    .bind(&cid)
                    .execute(&mut *tx)
                    .await
                    .map_err(|e| AppError::Internal(format!("failed to index a blob ref: {e}")))?;
            }
        }
        crate::record_refs::put_setting(&mut tx, backend, REFS_BACKFILL_CURSOR_SETTING, &last)
            .await
            .map_err(setting)?;
        tx.commit()
            .await
            .map_err(|e| AppError::Internal(format!("failed to commit a backfill page: {e}")))?;
        records += rows.len() as u64;
        cursor = last;
    }
    let mut conn = pool
        .acquire()
        .await
        .map_err(|e| AppError::Internal(format!("failed to acquire connection: {e}")))?;
    crate::record_refs::put_setting(&mut conn, backend, REFS_BACKFILLED_SETTING, &now_rfc3339())
        .await
        .map_err(setting)?;
    crate::db::query(&adapt_sql(
        "DELETE FROM happyview_instance_settings WHERE key = ?",
        backend,
    ))
    .bind(REFS_BACKFILL_CURSOR_SETTING)
    .execute(&mut *conn)
    .await
    .map_err(setting)?;
    Ok(Some(records))
}

/// Delete the copies no record holds that are older than `ttl`. Answers how
/// many went.
pub async fn sweep(
    pool: &sqlx::AnyPool,
    backend: DatabaseBackend,
    ttl: Duration,
) -> Result<u64, AppError> {
    let cutoff = (chrono::Utc::now()
        - chrono::Duration::from_std(ttl).unwrap_or(chrono::Duration::hours(1)))
    .to_rfc3339();
    // Only a record in a repo HappyView holds keeps a copy: once a repo is
    // native, its PDS serves the blob, and the copy is released.
    let sql = adapt_sql(
        "DELETE FROM happyview_space_blobs WHERE created_at < ? AND NOT EXISTS ( \
           SELECT 1 FROM happyview_space_blob_refs r \
           JOIN happyview_space_records rec ON rec.uri = r.record_uri \
           LEFT JOIN happyview_space_repo_state st \
             ON st.space_id = rec.space_id AND st.author_did = rec.author_did \
           WHERE r.did = happyview_space_blobs.did AND r.cid = happyview_space_blobs.cid \
             AND COALESCE(st.host_mode, 'polyfill') <> 'native')",
        backend,
    );
    let done = crate::db::query(&sql)
        .bind(cutoff)
        .execute(pool)
        .await
        .map_err(|e| AppError::Internal(format!("failed to sweep space blobs: {e}")))?;
    Ok(done.rows_affected())
}

/// Run [`sweep`] every [`SWEEP_EVERY`] for the life of the process.
pub async fn sweep_forever(pool: sqlx::AnyPool, backend: DatabaseBackend) {
    let mut tick = tokio::time::interval(SWEEP_EVERY);
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        tick.tick().await;
        match sweep(&pool, backend, UNREFERENCED_TTL).await {
            Ok(0) => {}
            Ok(n) => tracing::info!(removed = n, "swept unreferenced space blobs"),
            Err(e) => tracing::warn!(error = %e, "space blob sweep failed"),
        }
    }
}

/// Every blob ref in a record, with the size it declares.
fn blob_ref_sizes(value: &serde_json::Value, out: &mut Vec<(String, Option<u64>)>) {
    use serde_json::Value;
    match value {
        Value::Object(obj) => {
            if obj.get("$type").and_then(Value::as_str) == Some("blob")
                && let Some(link) = obj
                    .get("ref")
                    .and_then(|r| r.get("$link"))
                    .and_then(Value::as_str)
            {
                out.push((link.to_string(), obj.get("size").and_then(Value::as_u64)));
            }
            for v in obj.values() {
                blob_ref_sizes(v, out);
            }
        }
        Value::Array(items) => {
            for v in items {
                blob_ref_sizes(v, out);
            }
        }
        _ => {}
    }
}

/// Refuse a record HappyView would hold that references a blob over the cap,
/// since HappyView keeps no copy of one and could never serve it. A ref that
/// declares no size is judged by the copy HappyView holds, if any. A blob
/// with no copy is let through, since a client may upload it straight to the
/// PDS, but logged, since HappyView can't serve it.
pub async fn check_blobs(
    state: &AppState,
    did: &str,
    record: &serde_json::Value,
) -> Result<(), AppError> {
    let cap = max_bytes(state);
    let mut refs = Vec::new();
    blob_ref_sizes(record, &mut refs);
    for (cid, declared) in refs {
        let held = held_size(&state.db, state.db_backend, did, &cid).await?;
        if let Some(size) = declared.or(held)
            && size > cap
        {
            return Err(too_large(&cid, size, cap));
        }
        if held.is_none() {
            tracing::warn!(
                did,
                cid,
                "a space record references a blob HappyView holds no copy of; it can't be served"
            );
        }
    }
    Ok(())
}

/// The size of the copy of `cid` HappyView holds for `did`.
async fn held_size(
    pool: &sqlx::AnyPool,
    backend: DatabaseBackend,
    did: &str,
    cid: &str,
) -> Result<Option<u64>, AppError> {
    let sql = adapt_sql(
        "SELECT size FROM happyview_space_blobs WHERE did = ? AND cid = ?",
        backend,
    );
    let row: Option<(i64,)> = crate::db::query_as(&sql)
        .bind(did)
        .bind(cid)
        .fetch_optional(pool)
        .await
        .map_err(|e| AppError::Internal(format!("failed to read a blob copy: {e}")))?;
    Ok(row.map(|(n,)| n.max(0) as u64))
}

fn too_large(cid: &str, size: u64, cap: u64) -> AppError {
    AppError::XrpcError {
        status: StatusCode::BAD_REQUEST,
        code: "BlobTooLarge",
        message: format!(
            "blob {cid} is {size} bytes; this instance keeps space blobs of at most {cap} bytes"
        ),
    }
}

/// The CIDs of the blobs a repo's records reference, for a migration to
/// upload the copies of, one at a time, before replaying the records.
pub fn referenced_cids(records: &[crate::spaces::types::SpaceRecord]) -> Vec<String> {
    let mut cids: Vec<String> = records
        .iter()
        .flat_map(|r| crate::record_refs::extract_blob_cids(&r.record))
        .collect();
    cids.sort();
    cids.dedup();
    cids
}

/// What the copies add up to, for the storage HappyView reports.
pub async fn totals(pool: &sqlx::AnyPool, backend: DatabaseBackend) -> Option<(i64, i64)> {
    let sql = adapt_sql(
        "SELECT COUNT(*), CAST(COALESCE(SUM(size), 0) AS BIGINT) FROM happyview_space_blobs",
        backend,
    );
    crate::db::query_as::<(i64, i64)>(&sql)
        .fetch_one(pool)
        .await
        .map_err(|e| tracing::debug!(error = %e, "could not total space blobs"))
        .ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::spaces::types::{AppAccess, Policy, Space, SpaceConfig, SpaceRecord};
    use crate::test_support::migrated_memory_pool;

    const BACKEND: DatabaseBackend = DatabaseBackend::Sqlite;
    const DID: &str = "did:plc:blobstoreauthor";

    async fn seed_space(pool: &sqlx::AnyPool) -> Space {
        let space = Space {
            id: "sp-blobs".into(),
            did: DID.into(),
            authority_did: DID.into(),
            creator_did: DID.into(),
            type_nsid: "com.example.forum".into(),
            skey: "main".into(),
            display_name: None,
            description: None,
            read_policy: Policy::MemberList,
            write_policy: Policy::MemberList,
            app_access: AppAccess::Open,
            config: SpaceConfig::default(),
            revision: None,
            created_at: now_rfc3339(),
            updated_at: now_rfc3339(),
        };
        crate::spaces::db::create_space(pool, BACKEND, &space)
            .await
            .expect("seed space");
        space
    }

    fn record_with_blob(space: &Space, rkey: &str, cid: &str) -> SpaceRecord {
        let value = serde_json::json!({
            "$type": "com.example.post",
            "image": { "$type": "blob", "ref": { "$link": cid }, "mimeType": "image/png", "size": 3 },
        });
        SpaceRecord {
            uri: format!(
                "at://{}/space/{}/{}/{DID}/com.example.post/{rkey}",
                space.did, space.type_nsid, space.skey
            ),
            space_id: space.id.clone(),
            author_did: DID.into(),
            collection: "com.example.post".into(),
            rkey: rkey.into(),
            cid: crate::spaces::service::content_cid(&value).unwrap(),
            record: value,
            indexed_at: now_rfc3339(),
        }
    }

    async fn age(pool: &sqlx::AnyPool, cid: &str) {
        crate::db::query(&adapt_sql(
            "UPDATE happyview_space_blobs SET created_at = ? WHERE cid = ?",
            BACKEND,
        ))
        .bind((chrono::Utc::now() - chrono::Duration::hours(2)).to_rfc3339())
        .bind(cid)
        .execute(pool)
        .await
        .unwrap();
    }

    #[tokio::test]
    async fn a_copy_round_trips_under_its_cid_and_uploader() {
        let pool = migrated_memory_pool().await;
        let cid = put(&pool, BACKEND, DID, "image/png", b"png").await.unwrap();
        assert_eq!(cid, crate::cid_verify::raw_cid(b"png").unwrap().to_string());
        let (bytes, mime) = get(&pool, BACKEND, DID, &cid).await.unwrap().unwrap();
        assert_eq!(&bytes[..], b"png");
        assert_eq!(mime, "image/png");
        // A copy belongs to its uploader's repos only.
        assert!(
            get(&pool, BACKEND, "did:plc:other", &cid)
                .await
                .unwrap()
                .is_none()
        );
    }

    #[tokio::test]
    async fn the_sweep_keeps_fresh_and_held_copies_and_drops_the_rest() {
        let pool = migrated_memory_pool().await;
        let space = seed_space(&pool).await;
        let held = put(&pool, BACKEND, DID, "image/png", b"held")
            .await
            .unwrap();
        let unused = put(&pool, BACKEND, DID, "image/png", b"unused")
            .await
            .unwrap();
        let fresh = put(&pool, BACKEND, DID, "image/png", b"fresh")
            .await
            .unwrap();
        crate::spaces::db::insert_space_record(
            &mut pool.acquire().await.unwrap(),
            BACKEND,
            &record_with_blob(&space, "a", &held),
        )
        .await
        .unwrap();
        age(&pool, &held).await;
        age(&pool, &unused).await;

        assert_eq!(sweep(&pool, BACKEND, UNREFERENCED_TTL).await.unwrap(), 1);
        assert!(get(&pool, BACKEND, DID, &held).await.unwrap().is_some());
        assert!(get(&pool, BACKEND, DID, &unused).await.unwrap().is_none());
        assert!(get(&pool, BACKEND, DID, &fresh).await.unwrap().is_some());
    }

    #[tokio::test]
    async fn deleting_the_last_record_releases_its_blob() {
        let pool = migrated_memory_pool().await;
        let space = seed_space(&pool).await;
        let cid = put(&pool, BACKEND, DID, "image/png", b"once")
            .await
            .unwrap();
        let record = record_with_blob(&space, "a", &cid);
        crate::spaces::db::insert_space_record(
            &mut pool.acquire().await.unwrap(),
            BACKEND,
            &record,
        )
        .await
        .unwrap();
        age(&pool, &cid).await;
        assert_eq!(sweep(&pool, BACKEND, UNREFERENCED_TTL).await.unwrap(), 0);

        crate::spaces::db::delete_space_record(&pool, BACKEND, &record.uri)
            .await
            .unwrap();
        assert_eq!(sweep(&pool, BACKEND, UNREFERENCED_TTL).await.unwrap(), 1);
        assert!(get(&pool, BACKEND, DID, &cid).await.unwrap().is_none());
    }

    #[tokio::test]
    async fn rewriting_a_record_without_the_blob_releases_it() {
        let pool = migrated_memory_pool().await;
        let space = seed_space(&pool).await;
        let cid = put(&pool, BACKEND, DID, "image/png", b"swapped")
            .await
            .unwrap();
        let mut record = record_with_blob(&space, "a", &cid);
        crate::spaces::db::upsert_space_record(
            &mut pool.acquire().await.unwrap(),
            BACKEND,
            &record,
        )
        .await
        .unwrap();
        record.record = serde_json::json!({ "$type": "com.example.post", "text": "no image" });
        crate::spaces::db::upsert_space_record(
            &mut pool.acquire().await.unwrap(),
            BACKEND,
            &record,
        )
        .await
        .unwrap();
        age(&pool, &cid).await;
        assert_eq!(sweep(&pool, BACKEND, UNREFERENCED_TTL).await.unwrap(), 1);
    }

    #[tokio::test]
    async fn deleting_the_space_releases_its_blobs() {
        let pool = migrated_memory_pool().await;
        let space = seed_space(&pool).await;
        let cid = put(&pool, BACKEND, DID, "image/png", b"spaced")
            .await
            .unwrap();
        crate::spaces::db::insert_space_record(
            &mut pool.acquire().await.unwrap(),
            BACKEND,
            &record_with_blob(&space, "a", &cid),
        )
        .await
        .unwrap();
        crate::db::query(&adapt_sql(
            "DELETE FROM happyview_spaces WHERE id = ?",
            BACKEND,
        ))
        .bind(&space.id)
        .execute(&pool)
        .await
        .unwrap();
        age(&pool, &cid).await;
        assert_eq!(sweep(&pool, BACKEND, UNREFERENCED_TTL).await.unwrap(), 1);
    }

    #[test]
    fn the_cap_defaults_to_blueskys_image_limit() {
        assert_eq!(parse_max_bytes(None), 2_000_000);
        assert_eq!(parse_max_bytes(Some("")), 2_000_000);
        assert_eq!(parse_max_bytes(Some(" 5000 ")), 5000);
        assert_eq!(parse_max_bytes(Some("0")), 2_000_000);
        assert_eq!(parse_max_bytes(Some("lots")), 2_000_000);
    }

    #[tokio::test]
    async fn a_record_over_the_cap_is_refused_as_blob_too_large() {
        let state = crate::test_support::test_state_with_pool(migrated_memory_pool().await);
        let ok = serde_json::json!({ "img": { "$type": "blob", "ref": { "$link": "bafkreia" }, "size": 2_000_000 } });
        check_blobs(&state, DID, &ok)
            .await
            .expect("at the cap is allowed");
        let big = serde_json::json!({ "img": { "$type": "blob", "ref": { "$link": "bafkreib" }, "size": 2_000_001 } });
        let AppError::XrpcError { status, code, .. } =
            check_blobs(&state, DID, &big).await.unwrap_err()
        else {
            panic!("not an XRPC error");
        };
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert_eq!(code, "BlobTooLarge");
    }

    /// A ref with no `size` is judged by the copy HappyView holds.
    #[tokio::test]
    async fn a_ref_without_a_size_is_judged_by_the_copy() {
        let mut state = crate::test_support::test_state_with_pool(migrated_memory_pool().await);
        state.config.space_blob_max_bytes = 4;
        let cid = put(&state.db, BACKEND, DID, "image/png", b"12345")
            .await
            .unwrap();
        let unsized_ref =
            serde_json::json!({ "img": { "$type": "blob", "ref": { "$link": cid } } });
        let err = check_blobs(&state, DID, &unsized_ref).await.unwrap_err();
        assert!(
            matches!(
                err,
                AppError::XrpcError {
                    code: "BlobTooLarge",
                    ..
                }
            ),
            "{err:?}"
        );
    }

    async fn set_mode(
        pool: &sqlx::AnyPool,
        space: &Space,
        mode: crate::spaces::host_mode::HostMode,
    ) {
        let mut conn = pool.acquire().await.unwrap();
        let mut st =
            crate::spaces::db::get_or_create_repo_state(&mut conn, BACKEND, &space.id, DID)
                .await
                .unwrap();
        st.host_mode = mode;
        crate::spaces::db::update_repo_state(&mut *conn, BACKEND, &st)
            .await
            .unwrap();
    }

    /// Once a repo has moved to its author's PDS, which serves its blobs, its
    /// records no longer hold copies.
    #[tokio::test]
    async fn a_native_repos_records_hold_no_copies() {
        let pool = migrated_memory_pool().await;
        let space = seed_space(&pool).await;
        let cid = put(&pool, BACKEND, DID, "image/png", b"moved")
            .await
            .unwrap();
        crate::spaces::db::insert_space_record(
            &mut pool.acquire().await.unwrap(),
            BACKEND,
            &record_with_blob(&space, "a", &cid),
        )
        .await
        .unwrap();
        age(&pool, &cid).await;
        set_mode(&pool, &space, crate::spaces::host_mode::HostMode::Migrating).await;
        assert_eq!(
            sweep(&pool, BACKEND, UNREFERENCED_TTL).await.unwrap(),
            0,
            "still held mid-migration"
        );
        set_mode(&pool, &space, crate::spaces::host_mode::HostMode::Native).await;
        assert_eq!(
            sweep(&pool, BACKEND, UNREFERENCED_TTL).await.unwrap(),
            1,
            "released after the handoff"
        );
    }

    /// Records written before refs were kept get them, once.
    #[tokio::test]
    async fn existing_records_refs_are_backfilled_once() {
        let pool = migrated_memory_pool().await;
        let space = seed_space(&pool).await;
        let cid = put(&pool, BACKEND, DID, "image/png", b"old").await.unwrap();
        let record = record_with_blob(&space, "a", &cid);
        crate::spaces::db::insert_space_record(
            &mut pool.acquire().await.unwrap(),
            BACKEND,
            &record,
        )
        .await
        .unwrap();
        // As a record written before this release: no refs.
        crate::db::query("DELETE FROM happyview_space_blob_refs")
            .execute(&pool)
            .await
            .unwrap();
        age(&pool, &cid).await;

        assert_eq!(backfill_refs_once(&pool, BACKEND).await.unwrap(), Some(1));
        assert_eq!(sweep(&pool, BACKEND, UNREFERENCED_TTL).await.unwrap(), 0);
        assert_eq!(
            backfill_refs_once(&pool, BACKEND).await.unwrap(),
            None,
            "runs once"
        );
    }

    async fn copies(pool: &sqlx::AnyPool) -> i64 {
        crate::db::query_as::<(i64,)>("SELECT COUNT(*) FROM happyview_space_blobs")
            .fetch_one(pool)
            .await
            .unwrap()
            .0
    }

    /// No copy for an uploader whose every space repo is on their PDS; one for
    /// an uploader with no space repo yet.
    #[tokio::test]
    async fn only_uploaders_who_may_need_a_copy_get_one() {
        let state = crate::test_support::test_state_with_pool(migrated_memory_pool().await);
        keep_upload(&state, DID, "image/png", b"first").await;
        assert_eq!(copies(&state.db).await, 1, "no repo yet");

        let space = seed_space(&state.db).await;
        set_mode(
            &state.db,
            &space,
            crate::spaces::host_mode::HostMode::Native,
        )
        .await;
        keep_upload(&state, DID, "image/png", b"second").await;
        assert_eq!(copies(&state.db).await, 1, "every repo native");
    }

    /// One account's unused uploads are bounded.
    #[tokio::test]
    async fn an_accounts_unreferenced_copies_are_capped() {
        let mut state = crate::test_support::test_state_with_pool(migrated_memory_pool().await);
        state.config.space_blob_max_bytes = 4;
        for i in 0..(UNREFERENCED_CAPS_PER_DID + 2) {
            keep_upload(&state, DID, "image/png", format!("b{i:03}").as_bytes()).await;
        }
        // Each is 4 bytes, so the cap is UNREFERENCED_CAPS_PER_DID of them.
        assert_eq!(copies(&state.db).await, UNREFERENCED_CAPS_PER_DID as i64);
    }
}
