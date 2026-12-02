//! Where a space is hosted: the one place `happyview_spaces.hosting` is read
//! or written.
//!
//! Kept per space, not per DID: a space on a did:plc this instance created
//! has its DID to itself, but a user DID can author many spaces, and each
//! moves on its own. A test below holds every other file to these functions.

use crate::db::{DatabaseBackend, adapt_sql, now_rfc3339};
use crate::error::AppError;
use crate::spaces::SpaceUri;
use crate::spaces::types::Space;

pub use crate::spaces::authority::Hosting;

fn read_err(e: sqlx::Error) -> AppError {
    AppError::Internal(format!("failed to read where a space is hosted: {e}"))
}

/// Where the space `space_id` is hosted, read on `conn`. A space with no row
/// (one being created, or gone) is hosted here.
pub async fn on(
    conn: &mut sqlx::AnyConnection,
    backend: DatabaseBackend,
    space_id: &str,
) -> Result<Hosting, AppError> {
    let row: Option<(String,)> = crate::db::query_as(&adapt_sql(
        "SELECT hosting FROM happyview_spaces WHERE id = ?",
        backend,
    ))
    .bind(space_id)
    .fetch_optional(&mut *conn)
    .await
    .map_err(read_err)?;
    Ok(row
        .map(|(h,)| Hosting::parse(&h))
        .unwrap_or(Hosting::Hosted))
}

/// [`on`], on the pool.
pub async fn of(
    pool: &sqlx::AnyPool,
    backend: DatabaseBackend,
    space_id: &str,
) -> Result<Hosting, AppError> {
    let row: Option<(String,)> = crate::db::query_as(&adapt_sql(
        "SELECT hosting FROM happyview_spaces WHERE id = ?",
        backend,
    ))
    .bind(space_id)
    .fetch_optional(pool)
    .await
    .map_err(read_err)?;
    Ok(row
        .map(|(h,)| Hosting::parse(&h))
        .unwrap_or(Hosting::Hosted))
}

/// Whether any space on the authority DID `did` has been handed to another
/// PDS: what a key lookup by DID asks. A DID with no space row (one being
/// created) has none.
pub async fn did_delegated(
    pool: &sqlx::AnyPool,
    backend: DatabaseBackend,
    did: &str,
) -> Result<bool, AppError> {
    let row: Option<(String,)> = crate::db::query_as(&adapt_sql(
        "SELECT id FROM happyview_spaces WHERE authority_did = ? AND hosting = 'delegated' LIMIT 1",
        backend,
    ))
    .bind(did)
    .fetch_optional(pool)
    .await
    .map_err(read_err)?;
    Ok(row.is_some())
}

/// Move the space `space_id` to `to`, only from one of `from`. Answers
/// whether it moved.
pub async fn set(
    executor: impl sqlx::Executor<'_, Database = sqlx::Any>,
    backend: DatabaseBackend,
    space_id: &str,
    to: Hosting,
    from: &[Hosting],
) -> Result<bool, AppError> {
    if from.is_empty() {
        return Ok(false);
    }
    let placeholders = vec!["?"; from.len()].join(", ");
    let sql = adapt_sql(
        &format!(
            "UPDATE happyview_spaces SET hosting = ?, updated_at = ? WHERE id = ? AND hosting IN ({placeholders})"
        ),
        backend,
    );
    let mut query = crate::db::query(&sql)
        .bind(to.as_str())
        .bind(now_rfc3339())
        .bind(space_id);
    for h in from {
        query = query.bind(h.as_str());
    }
    let done = query.execute(executor).await.map_err(|e| {
        AppError::Internal(format!("failed to record where a space is hosted: {e}"))
    })?;
    Ok(done.rows_affected() == 1)
}

/// Set every space to `to`, for tests that set the scene.
#[cfg(test)]
pub async fn set_all(pool: &sqlx::AnyPool, backend: DatabaseBackend, to: Hosting) {
    crate::db::query(&adapt_sql(
        "UPDATE happyview_spaces SET hosting = ?",
        backend,
    ))
    .bind(to.as_str())
    .execute(pool)
    .await
    .unwrap();
}

/// Every state, for a move that must happen whatever the current one.
pub const ANY: &[Hosting] = &[Hosting::Hosted, Hosting::HandingOff, Hosting::Delegated];

/// The space a URI names, as the space routes resolve it: by its address,
/// or, for an address under a creator's DID that names no space, the space
/// that DID created with that type and key. `None` when there is none.
pub async fn space_named(
    pool: &sqlx::AnyPool,
    backend: DatabaseBackend,
    uri: &SpaceUri,
) -> Result<Option<Space>, AppError> {
    if let Some(space) =
        crate::spaces::db::get_space_by_address(pool, backend, &uri.did, &uri.type_nsid, &uri.skey)
            .await?
    {
        return Ok(Some(space));
    }
    Ok(
        crate::spaces::db::list_spaces_by_owner(pool, backend, &uri.did)
            .await?
            .into_iter()
            .find(|s| s.type_nsid == uri.type_nsid && s.skey == uri.skey),
    )
}

/// A join and filter, from hand-offs `h`, to the delegated spaces: those the
/// background pass watches and syncs.
pub(crate) const DELEGATED_JOIN: &str =
    "JOIN happyview_spaces s ON s.id = h.space_id WHERE s.hosting = 'delegated'";

#[cfg(test)]
mod tests {
    /// Nothing outside this module reads or writes a space's hosting column.
    #[test]
    fn hosting_is_read_and_written_here_alone() {
        let needles = [
            "SET hosting",
            "hosting = '",
            "hosting = ?",
            "hosting IN (",
            "hosting <>",
            "SELECT hosting",
            "a.hosting",
            "s.hosting",
            ", hosting)",
            ", hosting,",
        ];
        let mut offenders = Vec::new();
        let mut stack = vec![std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("src")];
        while let Some(dir) = stack.pop() {
            for entry in std::fs::read_dir(&dir).unwrap() {
                let path = entry.unwrap().path();
                if path.is_dir() {
                    stack.push(path);
                    continue;
                }
                if path.extension().is_none_or(|e| e != "rs") || path.ends_with("spaces/hosting.rs")
                {
                    continue;
                }
                let text = std::fs::read_to_string(&path).unwrap();
                for (n, line) in text.lines().enumerate() {
                    let code = line.trim_start();
                    if code.starts_with("//") {
                        continue;
                    }
                    // SQL lives in string literals: look only inside them.
                    let quoted: String = code
                        .split('"')
                        .skip(1)
                        .step_by(2)
                        .collect::<Vec<_>>()
                        .join(" ");
                    if needles.iter().any(|needle| quoted.contains(needle)) {
                        offenders.push(format!("{}:{}: {code}", path.display(), n + 1));
                    }
                }
            }
        }
        assert!(offenders.is_empty(), "{}", offenders.join("\n"));
    }
}
