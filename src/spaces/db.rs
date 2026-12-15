use crate::db::{DatabaseBackend, adapt_sql, decode_cursor, encode_cursor, now_rfc3339};
use crate::error::AppError;
use crate::spaces::types::*;

// ---------------------------------------------------------------------------
// Spaces
// ---------------------------------------------------------------------------

pub async fn create_space(
    pool: &sqlx::AnyPool,
    backend: DatabaseBackend,
    space: &Space,
) -> Result<(), AppError> {
    let now = now_rfc3339();
    let config_json = serde_json::to_string(&space.config)
        .map_err(|e| AppError::Internal(format!("failed to serialize space config: {e}")))?;
    let read_policy_json = serde_json::to_string(&space.read_policy)
        .map_err(|e| AppError::Internal(format!("failed to serialize read_policy: {e}")))?;
    let write_policy_json = serde_json::to_string(&space.write_policy)
        .map_err(|e| AppError::Internal(format!("failed to serialize write_policy: {e}")))?;
    let app_access_json = serde_json::to_string(&space.app_access)
        .map_err(|e| AppError::Internal(format!("failed to serialize app_access: {e}")))?;

    let sql = adapt_sql(
        "INSERT INTO happyview_spaces (id, did, authority_did, creator_did, type_nsid, skey, display_name, description, read_policy, write_policy, app_access, config, created_at, updated_at) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
        backend,
    );

    crate::db::query(&sql)
        .bind(&space.id)
        .bind(&space.did)
        .bind(&space.authority_did)
        .bind(&space.creator_did)
        .bind(&space.type_nsid)
        .bind(&space.skey)
        .bind(&space.display_name)
        .bind(&space.description)
        .bind(&read_policy_json)
        .bind(&write_policy_json)
        .bind(&app_access_json)
        .bind(&config_json)
        .bind(&now)
        .bind(&now)
        .execute(pool)
        .await
        .map_err(
            |e| match e.as_database_error().map(|d| d.is_unique_violation()) {
                // Two creates of one space share its DID, so the second meets the
                // address constraint.
                Some(true) => AppError::Conflict("A space with this address already exists".into()),
                _ => AppError::Internal(format!("failed to create space: {e}")),
            },
        )?;

    Ok(())
}

pub async fn get_space(
    executor: impl sqlx::Executor<'_, Database = sqlx::Any>,
    backend: DatabaseBackend,
    id: &str,
) -> Result<Option<Space>, AppError> {
    let sql = adapt_sql(
        "SELECT id, did, authority_did, creator_did, type_nsid, skey, display_name, description, read_policy, write_policy, app_access, config, revision, created_at, updated_at FROM happyview_spaces WHERE id = ?",
        backend,
    );

    let row: Option<SpaceRow> = crate::db::query_as(&sql)
        .bind(id)
        .fetch_optional(executor)
        .await
        .map_err(|e| AppError::Internal(format!("failed to get space: {e}")))?;

    row.map(parse_space_row).transpose()
}

/// A space, read under `lock` (`" FOR SHARE"`, `" FOR UPDATE"` or `""`),
/// which holds its row until the transaction ends.
pub async fn get_space_locked(
    executor: impl sqlx::Executor<'_, Database = sqlx::Any>,
    backend: DatabaseBackend,
    id: &str,
    lock: &str,
) -> Result<Option<Space>, AppError> {
    let sql = adapt_sql(
        &format!(
            "SELECT id, did, authority_did, creator_did, type_nsid, skey, display_name, description, read_policy, write_policy, app_access, config, revision, created_at, updated_at FROM happyview_spaces WHERE id = ?{lock}"
        ),
        backend,
    );
    let row: Option<SpaceRow> = crate::db::query_as(&sql)
        .bind(id)
        .fetch_optional(executor)
        .await
        .map_err(|e| AppError::Internal(format!("failed to get space: {e}")))?;
    row.map(parse_space_row).transpose()
}

pub async fn get_space_by_address(
    executor: impl sqlx::Executor<'_, Database = sqlx::Any>,
    backend: DatabaseBackend,
    did: &str,
    type_nsid: &str,
    skey: &str,
) -> Result<Option<Space>, AppError> {
    let sql = adapt_sql(
        "SELECT id, did, authority_did, creator_did, type_nsid, skey, display_name, description, read_policy, write_policy, app_access, config, revision, created_at, updated_at FROM happyview_spaces WHERE did = ? AND type_nsid = ? AND skey = ?",
        backend,
    );

    let row: Option<SpaceRow> = crate::db::query_as(&sql)
        .bind(did)
        .bind(type_nsid)
        .bind(skey)
        .fetch_optional(executor)
        .await
        .map_err(|e| AppError::Internal(format!("failed to get space: {e}")))?;

    row.map(parse_space_row).transpose()
}

/// The newest space `creator_did` created with this type and key, on any
/// DID.
pub async fn get_space_by_creator_address(
    executor: impl sqlx::Executor<'_, Database = sqlx::Any>,
    backend: DatabaseBackend,
    creator_did: &str,
    type_nsid: &str,
    skey: &str,
) -> Result<Option<Space>, AppError> {
    let sql = adapt_sql(
        "SELECT id, did, authority_did, creator_did, type_nsid, skey, display_name, description, read_policy, write_policy, app_access, config, revision, created_at, updated_at FROM happyview_spaces WHERE creator_did = ? AND type_nsid = ? AND skey = ? ORDER BY created_at DESC LIMIT 1",
        backend,
    );

    let row: Option<SpaceRow> = crate::db::query_as(&sql)
        .bind(creator_did)
        .bind(type_nsid)
        .bind(skey)
        .fetch_optional(executor)
        .await
        .map_err(|e| AppError::Internal(format!("failed to get space: {e}")))?;

    row.map(parse_space_row).transpose()
}

pub async fn list_spaces_by_owner(
    pool: &sqlx::AnyPool,
    backend: DatabaseBackend,
    creator_did: &str,
) -> Result<Vec<Space>, AppError> {
    let sql = adapt_sql(
        "SELECT id, did, authority_did, creator_did, type_nsid, skey, display_name, description, read_policy, write_policy, app_access, config, revision, created_at, updated_at FROM happyview_spaces WHERE creator_did = ? ORDER BY created_at DESC",
        backend,
    );

    let rows: Vec<SpaceRow> = crate::db::query_as(&sql)
        .bind(creator_did)
        .fetch_all(pool)
        .await
        .map_err(|e| AppError::Internal(format!("failed to list spaces: {e}")))?;

    rows.into_iter().map(parse_space_row).collect()
}

/// Every space on the instance, newest first, for the admin API.
pub async fn list_all_spaces(
    pool: &sqlx::AnyPool,
    backend: DatabaseBackend,
    limit: i64,
    offset: i64,
) -> Result<Vec<Space>, AppError> {
    let sql = adapt_sql(
        "SELECT id, did, authority_did, creator_did, type_nsid, skey, display_name, description, read_policy, write_policy, app_access, config, revision, created_at, updated_at FROM happyview_spaces ORDER BY created_at DESC, id DESC LIMIT ? OFFSET ?",
        backend,
    );

    let rows: Vec<SpaceRow> = crate::db::query_as(&sql)
        .bind(limit)
        .bind(offset)
        .fetch_all(pool)
        .await
        .map_err(|e| AppError::Internal(format!("failed to list spaces: {e}")))?;

    rows.into_iter().map(parse_space_row).collect()
}

/// Each collection in a space with its record count, by collection NSID.
pub async fn count_space_records_by_collection(
    pool: &sqlx::AnyPool,
    backend: DatabaseBackend,
    space_id: &str,
) -> Result<Vec<(String, i64)>, AppError> {
    let sql = adapt_sql(
        "SELECT collection, COUNT(*) FROM happyview_space_records WHERE space_id = ? GROUP BY collection ORDER BY collection",
        backend,
    );

    crate::db::query_as(&sql)
        .bind(space_id)
        .fetch_all(pool)
        .await
        .map_err(|e| AppError::Internal(format!("failed to count space records: {e}")))
}

/// Which of `dids` belong to a space, as a member or as the author of a record
/// in it. Bounded by `dids`, not by the size of the space.
pub async fn space_accounts_among(
    pool: &sqlx::AnyPool,
    backend: DatabaseBackend,
    space_id: &str,
    dids: &[String],
) -> Result<Vec<String>, AppError> {
    if dids.is_empty() {
        return Ok(Vec::new());
    }
    let placeholders = vec!["?"; dids.len()].join(", ");
    let sql = adapt_sql(
        &format!(
            "SELECT member_did FROM happyview_space_members WHERE space_id = ? AND member_did IN ({placeholders}) \
             UNION SELECT DISTINCT author_did FROM happyview_space_records WHERE space_id = ? AND author_did IN ({placeholders})"
        ),
        backend,
    );
    let mut q = crate::db::query_as::<(String,)>(&sql).bind(space_id);
    for did in dids {
        q = q.bind(did);
    }
    q = q.bind(space_id);
    for did in dids {
        q = q.bind(did);
    }
    let rows = q
        .fetch_all(pool)
        .await
        .map_err(|e| AppError::Internal(format!("failed to match space accounts: {e}")))?;
    Ok(rows.into_iter().map(|(did,)| did).collect())
}

pub struct SpaceView {
    pub uri: String,
    pub is_owner: bool,
    pub created_at: String,
    /// The listed account's repo in the space, if it has written there.
    pub repo_rev: Option<String>,
    pub repo_data: Option<Vec<u8>>,
    /// The space's own revision.
    pub space_rev: Option<String>,
}

/// The spaces `did` is a member of, oldest membership first.
///
/// `authority` narrows them to spaces under that DID, as `listSpaces`'s
/// `spaceDid` does.
pub async fn list_spaces_for_user(
    pool: &sqlx::AnyPool,
    backend: DatabaseBackend,
    did: &str,
    space_type: Option<&str>,
    authority: Option<&str>,
    limit: i64,
    cursor: Option<&str>,
) -> Result<(Vec<SpaceView>, Option<String>), AppError> {
    let decoded_cursor = cursor.and_then(decode_cursor);
    let mut filters = String::new();
    if space_type.is_some() {
        filters.push_str(" AND s.type_nsid = ?");
    }
    if authority.is_some() {
        filters.push_str(" AND s.did = ?");
    }
    let uri_expr = "('at://' || s.did || '/space/' || s.type_nsid || '/' || s.skey)";
    let cursor_clause = if decoded_cursor.is_some() {
        format!(" AND (sm.created_at > ? OR (sm.created_at = ? AND {uri_expr} > ?))")
    } else {
        String::new()
    };
    let sql = adapt_sql(
        &format!(
            "SELECT s.did, s.creator_did, s.type_nsid, s.skey, sm.created_at, rs.rev, rs.hash, s.revision \
             FROM happyview_space_members sm \
             JOIN happyview_spaces s ON s.id = sm.space_id \
             LEFT JOIN happyview_space_repo_state rs ON rs.space_id = s.id AND rs.author_did = sm.member_did \
             WHERE sm.member_did = ?{filters}{cursor_clause} \
             ORDER BY sm.created_at ASC, {uri_expr} ASC LIMIT ?"
        ),
        backend,
    );

    type Row = (
        String,
        String,
        String,
        String,
        String,
        Option<String>,
        Option<Vec<u8>>,
        Option<String>,
    );
    let mut query = crate::db::query_as::<Row>(&sql).bind(did);
    if let Some(space_type) = space_type {
        query = query.bind(space_type);
    }
    if let Some(authority) = authority {
        query = query.bind(authority);
    }
    if let Some((ref ts, ref uri)) = decoded_cursor {
        query = query.bind(ts.as_str()).bind(ts.as_str()).bind(uri.as_str());
    }
    query = query.bind(limit);

    let rows = query
        .fetch_all(pool)
        .await
        .map_err(|e| AppError::Internal(format!("failed to list spaces for user: {e}")))?;

    let views: Vec<SpaceView> = rows
        .into_iter()
        .map(
            |(
                space_did,
                creator_did,
                type_nsid,
                skey,
                created_at,
                repo_rev,
                repo_data,
                space_rev,
            )| {
                SpaceView {
                    uri: format!("at://{}/space/{}/{}", space_did, type_nsid, skey),
                    is_owner: creator_did == did,
                    created_at,
                    repo_rev,
                    repo_data,
                    space_rev,
                }
            },
        )
        .collect();

    let next_cursor = if views.len() as i64 == limit {
        views.last().map(|v| encode_cursor(&v.created_at, &v.uri))
    } else {
        None
    };

    Ok((views, next_cursor))
}

pub async fn update_space(
    executor: impl sqlx::Executor<'_, Database = sqlx::Any>,
    backend: DatabaseBackend,
    space: &Space,
) -> Result<bool, AppError> {
    let now = now_rfc3339();
    let config_json = serde_json::to_string(&space.config)
        .map_err(|e| AppError::Internal(format!("failed to serialize space config: {e}")))?;
    let read_policy_json = serde_json::to_string(&space.read_policy)
        .map_err(|e| AppError::Internal(format!("failed to serialize read_policy: {e}")))?;
    let write_policy_json = serde_json::to_string(&space.write_policy)
        .map_err(|e| AppError::Internal(format!("failed to serialize write_policy: {e}")))?;
    let app_access_json = serde_json::to_string(&space.app_access)
        .map_err(|e| AppError::Internal(format!("failed to serialize app_access: {e}")))?;

    let sql = adapt_sql(
        "UPDATE happyview_spaces SET display_name = ?, description = ?, read_policy = ?, write_policy = ?, app_access = ?, config = ?, updated_at = ? WHERE id = ?",
        backend,
    );

    let result = crate::db::query(&sql)
        .bind(&space.display_name)
        .bind(&space.description)
        .bind(&read_policy_json)
        .bind(&write_policy_json)
        .bind(&app_access_json)
        .bind(&config_json)
        .bind(&now)
        .bind(&space.id)
        .execute(executor)
        .await
        .map_err(|e| AppError::Internal(format!("failed to update space: {e}")))?;

    Ok(result.rows_affected() > 0)
}

pub async fn delete_space(
    conn: &mut sqlx::AnyConnection,
    backend: DatabaseBackend,
    id: &str,
) -> Result<bool, AppError> {
    // Entries in other spaces that bring this one's members in stop doing so,
    // whatever later takes its address.
    crate::db::query(&adapt_sql(
        "UPDATE happyview_space_members SET delegation_consented = 0, delegation_target_space_id = NULL \
         WHERE delegation_target_space_id = ?",
        backend,
    ))
    .bind(id)
    .execute(&mut *conn)
    .await
    .map_err(|e| AppError::Internal(format!("failed to delete space: {e}")))?;

    let sql = adapt_sql("DELETE FROM happyview_spaces WHERE id = ?", backend);

    let result = crate::db::query(&sql)
        .bind(id)
        .execute(&mut *conn)
        .await
        .map_err(|e| AppError::Internal(format!("failed to delete space: {e}")))?;

    Ok(result.rows_affected() > 0)
}

/// Every space with a managing-app read or write rule: the managedspaces, and
/// any whose rules predate policies and pair a managing app with something
/// else. [`crate::spaces::retired`] tells the two apart.
pub async fn list_spaces_with_managing_app_rules(
    pool: &sqlx::AnyPool,
    backend: DatabaseBackend,
) -> Result<Vec<Space>, AppError> {
    let sql = adapt_sql(
        "SELECT id, did, authority_did, creator_did, type_nsid, skey, display_name, description, read_policy, write_policy, app_access, config, revision, created_at, updated_at FROM happyview_spaces \
         WHERE read_policy LIKE '%managingAppPolicy%' OR write_policy LIKE '%managingAppPolicy%' \
         ORDER BY created_at, id",
        backend,
    );
    let rows: Vec<SpaceRow> = crate::db::query_as(&sql)
        .fetch_all(pool)
        .await
        .map_err(|e| AppError::Internal(format!("failed to list spaces: {e}")))?;
    rows.into_iter().map(parse_space_row).collect()
}

type SpaceRow = (
    String,         // id
    String,         // did
    String,         // authority_did
    String,         // creator_did
    String,         // type_nsid
    String,         // skey
    Option<String>, // display_name
    Option<String>, // description
    Option<String>, // read_policy  (nullable: added by migration)
    Option<String>, // write_policy (nullable: added by migration)
    String,         // app_access
    String,         // config
    Option<String>, // revision
    String,
    String,
);

/// Read a stored policy, falling back to the most restrictive default.
///
/// An unreadable or absent policy reads as member-list rather than failing the
/// query: a corrupt row should not make a space unreadable, and it must not make
/// the space public.
fn parse_policy_column(raw: Option<&str>, space_id: &str, which: &str) -> Policy {
    match raw {
        Some(json) => serde_json::from_str(json).unwrap_or_else(|e| {
            tracing::warn!(
                space_id,
                which,
                error = %e,
                "unreadable space policy; falling back to member-list"
            );
            Policy::default()
        }),
        None => Policy::default(),
    }
}

fn parse_space_row(r: SpaceRow) -> Result<Space, AppError> {
    let read_policy = parse_policy_column(r.8.as_deref(), &r.0, "read_policy");
    let write_policy = parse_policy_column(r.9.as_deref(), &r.0, "write_policy");
    let app_access: AppAccess = serde_json::from_str(&r.10)
        .map_err(|e| AppError::Internal(format!("invalid app_access: {e}")))?;
    let config: SpaceConfig = serde_json::from_str(&r.11)
        .map_err(|e| AppError::Internal(format!("invalid space config: {e}")))?;

    Ok(Space {
        id: r.0,
        did: r.1,
        authority_did: r.2,
        creator_did: r.3,
        type_nsid: r.4,
        skey: r.5,
        display_name: r.6,
        description: r.7,
        read_policy,
        write_policy,
        app_access,
        config,
        revision: r.12,
        created_at: r.13,
        updated_at: r.14,
    })
}

// ---------------------------------------------------------------------------
// Space Members
// ---------------------------------------------------------------------------

pub async fn add_member(
    executor: impl sqlx::Executor<'_, Database = sqlx::Any>,
    backend: DatabaseBackend,
    member: &SpaceMember,
) -> Result<(), AppError> {
    upsert_member(executor, backend, member, DelegationConsent::None)
        .await
        .map_err(|e| AppError::Internal(format!("failed to add member: {e}")))
}

/// Whether a stored space-as-member entry (`is_delegation`) brings in the
/// members of the space it names.
#[derive(Debug, Clone, Copy)]
pub enum DelegationConsent<'a> {
    /// It brings in none.
    None,
    /// It brings in the members of the space with this id, whose
    /// administrator the caller has checked is adding it.
    Granted(&'a str),
    /// It keeps the stored entry's consent, if that entry already brings in
    /// members and the new access raises neither flag; otherwise it brings
    /// in none. Decided in the write itself, so a concurrent change cannot
    /// be overwritten with consent.
    Kept,
}

pub(crate) async fn upsert_member(
    executor: impl sqlx::Executor<'_, Database = sqlx::Any>,
    backend: DatabaseBackend,
    member: &SpaceMember,
    consent: DelegationConsent<'_>,
) -> Result<(), sqlx::Error> {
    // The stored entry, not raised: already consented, still an entry, and
    // no read or write it didn't already grant.
    const KEEP: &str = "happyview_space_members.delegation_consented = 1 \
         AND happyview_space_members.is_delegation = 1 AND excluded.is_delegation = 1 \
         AND excluded.can_read <= happyview_space_members.can_read \
         AND excluded.can_write <= happyview_space_members.can_write";
    let (values, on_conflict) = match consent {
        DelegationConsent::None => (
            "0, NULL".to_string(),
            "delegation_consented = 0, delegation_target_space_id = NULL".to_string(),
        ),
        DelegationConsent::Granted(_) => (
            "1, ?".to_string(),
            "delegation_consented = 1, delegation_target_space_id = excluded.delegation_target_space_id"
                .to_string(),
        ),
        DelegationConsent::Kept => (
            "0, NULL".to_string(),
            format!(
                "delegation_consented = CASE WHEN {KEEP} THEN 1 ELSE 0 END, \
                 delegation_target_space_id = CASE WHEN {KEEP} THEN happyview_space_members.delegation_target_space_id ELSE NULL END"
            ),
        ),
    };
    let sql = adapt_sql(
        // Upsert: putMember is defined as "add a member or replace their read
        // and write access", so a second call for the same DID must update
        // rather than conflict. read_self is not overwritten: it is
        // HappyView-local and never supplied over the wire, so a putMember must
        // not lift an existing own-records-only restriction.
        &format!(
            "INSERT INTO happyview_space_members (id, space_id, member_did, can_read, can_write, read_self, is_delegation, granted_by, created_at, delegation_consented, delegation_target_space_id) \
             VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, {values}) \
             ON CONFLICT (space_id, member_did) DO UPDATE SET \
                 can_read = excluded.can_read, \
                 can_write = excluded.can_write, \
                 is_delegation = excluded.is_delegation, \
                 {on_conflict}"
        ),
        backend,
    );
    let mut query = crate::db::query(&sql)
        .bind(&member.id)
        .bind(&member.space_id)
        .bind(&member.did)
        .bind(member.access.read as i32)
        .bind(member.access.write as i32)
        .bind(member.access.read_self as i32)
        .bind(member.is_delegation as i32)
        .bind(&member.granted_by)
        .bind(now_rfc3339());
    if let DelegationConsent::Granted(target) = consent {
        query = query.bind(target.to_string());
    }
    query.execute(executor).await?;
    Ok(())
}

/// Add or update a member unless the space takes none, checking under the
/// space's row lock in the insert's own transaction
/// ([`lock_space_for_members`]). Returns whether the member was stored.
///
/// Retried while the database is busy, as [`claim_invite`] is: on SQLite a
/// write racing another one would otherwise fail outright.
pub async fn insert_member_if_allowed(
    pool: &sqlx::AnyPool,
    backend: DatabaseBackend,
    member: &SpaceMember,
) -> Result<bool, AppError> {
    crate::db::retry_on_busy(|| async {
        let mut tx = crate::db::begin_write(pool, backend).await?;
        if !lock_space_for_members(&mut *tx, backend, &member.space_id).await? {
            return Ok(false);
        }
        upsert_member(&mut *tx, backend, member, DelegationConsent::None).await?;
        tx.commit().await?;
        Ok(true)
    })
    .await
    .map_err(|e| AppError::Internal(format!("failed to add member: {e}")))
}

/// [`insert_member_if_allowed`] for a space-as-member entry (`is_delegation`),
/// stored with `consent`.
pub async fn insert_delegation_if_allowed(
    pool: &sqlx::AnyPool,
    backend: DatabaseBackend,
    member: &SpaceMember,
    consent: DelegationConsent<'_>,
) -> Result<bool, AppError> {
    crate::db::retry_on_busy(|| async {
        let mut tx = crate::db::begin_write(pool, backend).await?;
        if !lock_space_for_members(&mut *tx, backend, &member.space_id).await? {
            return Ok(false);
        }
        upsert_member(&mut *tx, backend, member, consent).await?;
        tx.commit().await?;
        Ok(true)
    })
    .await
    .map_err(|e| AppError::Internal(format!("failed to add member: {e}")))
}

/// The space-as-member entries of a space that bring in a named space's
/// members: the address or id each names, and the id of the space it was
/// added for.
pub async fn consented_delegations(
    pool: &sqlx::AnyPool,
    backend: DatabaseBackend,
    space_id: &str,
) -> Result<std::collections::HashMap<String, String>, AppError> {
    let rows: Vec<(String, String)> = crate::db::query_as(&adapt_sql(
        "SELECT member_did, delegation_target_space_id FROM happyview_space_members \
         WHERE space_id = ? AND is_delegation = 1 AND delegation_consented = 1 \
         AND delegation_target_space_id IS NOT NULL",
        backend,
    ))
    .bind(space_id)
    .fetch_all(pool)
    .await
    .map_err(|e| AppError::Internal(format!("failed to list members: {e}")))?;
    Ok(rows.into_iter().collect())
}

/// Discard a space's member list, as migrating it to a policy that keeps none
/// does. Returns how many members were removed.
pub async fn remove_all_members(
    executor: impl sqlx::Executor<'_, Database = sqlx::Any>,
    backend: DatabaseBackend,
    space_id: &str,
) -> Result<u64, AppError> {
    crate::db::query(&adapt_sql(
        "DELETE FROM happyview_space_members WHERE space_id = ?",
        backend,
    ))
    .bind(space_id)
    .execute(executor)
    .await
    .map(|r| r.rows_affected())
    .map_err(|e| AppError::Internal(format!("failed to remove members: {e}")))
}

/// Whether a space may take members, read under a lock on its row that lasts
/// until the transaction ends.
///
/// Every member insert calls this first in its transaction, and a policy
/// migration's `UPDATE` takes the same row first in its own, so the two
/// serialize: an insert either commits before the migration discards the
/// member list, or sees the new policy. Postgres locks with `FOR UPDATE`;
/// on SQLite, `BEGIN IMMEDIATE` already serializes every writer.
///
/// A `managedspace` takes none: its managing app decides access, and a member
/// row would grant direct access around it. So does a space that is missing
/// or does not parse, so this fails closed.
pub async fn lock_space_for_members(
    executor: impl sqlx::Executor<'_, Database = sqlx::Any>,
    backend: DatabaseBackend,
    space_id: &str,
) -> Result<bool, sqlx::Error> {
    Ok(lock_space(executor, backend, space_id)
        .await?
        .is_some_and(|space| {
            !matches!(
                crate::spaces::policy::SpacePolicy::of(&space),
                Ok(crate::spaces::policy::SpacePolicy::Managed(_))
            )
        }))
}

/// Take a space's row for the rest of the caller's transaction, as
/// [`lock_space_for_members`] does, and return the space as it stands under
/// the lock.
pub async fn lock_space(
    executor: impl sqlx::Executor<'_, Database = sqlx::Any>,
    backend: DatabaseBackend,
    space_id: &str,
) -> Result<Option<Space>, sqlx::Error> {
    let lock = match backend {
        DatabaseBackend::Postgres => " FOR UPDATE",
        DatabaseBackend::Sqlite => "",
    };
    let sql = adapt_sql(
        &format!(
            "SELECT id, did, authority_did, creator_did, type_nsid, skey, display_name, description, read_policy, write_policy, app_access, config, revision, created_at, updated_at FROM happyview_spaces WHERE id = ?{lock}"
        ),
        backend,
    );
    let row: Option<SpaceRow> = crate::db::query_as(&sql)
        .bind(space_id)
        .fetch_optional(executor)
        .await?;
    Ok(row.and_then(|r| parse_space_row(r).ok()))
}

/// Revoke the outstanding credentials of a space's direct members, as
/// discarding its member list does. Returns the `jti`s that were
/// outstanding, for the hosts that verify them to be told.
pub async fn revoke_member_list_credentials(
    conn: &mut sqlx::AnyConnection,
    backend: DatabaseBackend,
    space_id: &str,
) -> Result<Vec<String>, AppError> {
    let members =
        "SELECT member_did FROM happyview_space_members WHERE space_id = ? AND is_delegation = 0";
    let rows: Vec<(String,)> = crate::db::query_as(&adapt_sql(
        &format!(
            "SELECT jti FROM happyview_space_credentials WHERE space_id = ? AND issued_to IN ({members}) AND revoked_at IS NULL AND jti IS NOT NULL AND expires_at > ?"
        ),
        backend,
    ))
    .bind(space_id)
    .bind(space_id)
    .bind(now_rfc3339())
    .fetch_all(&mut *conn)
    .await
    .map_err(|e| AppError::Internal(format!("failed to list outstanding credentials: {e}")))?;
    crate::db::query(&adapt_sql(
        &format!(
            "UPDATE happyview_space_credentials SET revoked_at = ? WHERE space_id = ? AND issued_to IN ({members}) AND revoked_at IS NULL"
        ),
        backend,
    ))
    .bind(now_rfc3339())
    .bind(space_id)
    .bind(space_id)
    .execute(&mut *conn)
    .await
    .map_err(|e| AppError::Internal(format!("failed to revoke space credentials: {e}")))?;
    Ok(rows.into_iter().map(|(jti,)| jti).collect())
}

/// Revoke every outstanding credential for a space except those issued to
/// `keep_did`, as discarding a member list does: the credentials issued from
/// it may have been issued through a delegation entry as well as to a direct
/// member. Returns the `jti`s that were outstanding, for the hosts that verify
/// them to be told.
pub async fn revoke_space_credentials_except(
    conn: &mut sqlx::AnyConnection,
    backend: DatabaseBackend,
    space_id: &str,
    keep_did: &str,
) -> Result<Vec<String>, AppError> {
    let rows: Vec<(String,)> = crate::db::query_as(&adapt_sql(
        "SELECT jti FROM happyview_space_credentials WHERE space_id = ? AND issued_to <> ? AND revoked_at IS NULL AND jti IS NOT NULL AND expires_at > ?",
        backend,
    ))
    .bind(space_id)
    .bind(keep_did)
    .bind(now_rfc3339())
    .fetch_all(&mut *conn)
    .await
    .map_err(|e| AppError::Internal(format!("failed to list outstanding credentials: {e}")))?;
    crate::db::query(&adapt_sql(
        "UPDATE happyview_space_credentials SET revoked_at = ? WHERE space_id = ? AND issued_to <> ? AND revoked_at IS NULL",
        backend,
    ))
    .bind(now_rfc3339())
    .bind(space_id)
    .bind(keep_did)
    .execute(&mut *conn)
    .await
    .map_err(|e| AppError::Internal(format!("failed to revoke space credentials: {e}")))?;
    Ok(rows.into_iter().map(|(jti,)| jti).collect())
}

/// Delete every invite to a space, as migrating it to a policy that keeps no
/// member list does. Returns how many were deleted.
pub async fn delete_invites(
    executor: impl sqlx::Executor<'_, Database = sqlx::Any>,
    backend: DatabaseBackend,
    space_id: &str,
) -> Result<u64, AppError> {
    crate::db::query(&adapt_sql(
        "DELETE FROM happyview_space_invites WHERE space_id = ?",
        backend,
    ))
    .bind(space_id)
    .execute(executor)
    .await
    .map(|r| r.rows_affected())
    .map_err(|e| AppError::Internal(format!("failed to delete invites: {e}")))
}

pub async fn remove_member(
    executor: impl sqlx::Executor<'_, Database = sqlx::Any>,
    backend: DatabaseBackend,
    space_id: &str,
    did: &str,
) -> Result<bool, AppError> {
    let sql = adapt_sql(
        "DELETE FROM happyview_space_members WHERE space_id = ? AND member_did = ?",
        backend,
    );

    let result = crate::db::query(&sql)
        .bind(space_id)
        .bind(did)
        .execute(executor)
        .await
        .map_err(|e| AppError::Internal(format!("failed to remove member: {e}")))?;

    Ok(result.rows_affected() > 0)
}

/// Returns true if a space credential with the given token hash has been revoked.
pub async fn is_space_credential_revoked(
    pool: &sqlx::AnyPool,
    backend: DatabaseBackend,
    token_hash: &str,
) -> Result<bool, AppError> {
    let sql = adapt_sql(
        "SELECT revoked_at FROM happyview_space_credentials WHERE token_hash = ? AND revoked_at IS NOT NULL LIMIT 1",
        backend,
    );
    let row: Option<(String,)> = crate::db::query_as(&sql)
        .bind(token_hash)
        .fetch_optional(pool)
        .await
        .map_err(|e| AppError::Internal(format!("failed to check credential revocation: {e}")))?;
    Ok(row.is_some())
}

/// Whether the credential with this `jti` in `space_id` has been revoked.
pub async fn is_space_credential_jti_revoked(
    pool: &sqlx::AnyPool,
    backend: DatabaseBackend,
    space_id: &str,
    jti: &str,
) -> Result<bool, AppError> {
    let row: Option<(String,)> = crate::db::query_as(&adapt_sql(
        "SELECT revoked_at FROM happyview_space_credentials WHERE space_id = ? AND jti = ? AND revoked_at IS NOT NULL LIMIT 1",
        backend,
    ))
    .bind(space_id)
    .bind(jti)
    .fetch_optional(pool)
    .await
    .map_err(|e| AppError::Internal(format!("failed to check credential revocation: {e}")))?;
    Ok(row.is_some())
}

/// The `jti`s of a member's credentials that are neither revoked nor expired.
pub async fn outstanding_credential_jtis(
    executor: impl sqlx::Executor<'_, Database = sqlx::Any>,
    backend: DatabaseBackend,
    space_id: &str,
    did: &str,
) -> Result<Vec<String>, AppError> {
    let rows: Vec<(String,)> = crate::db::query_as(&adapt_sql(
        "SELECT jti FROM happyview_space_credentials WHERE space_id = ? AND issued_to = ? AND revoked_at IS NULL AND jti IS NOT NULL AND expires_at > ?",
        backend,
    ))
    .bind(space_id)
    .bind(did)
    .bind(now_rfc3339())
    .fetch_all(executor)
    .await
    .map_err(|e| AppError::Internal(format!("failed to list outstanding credentials: {e}")))?;
    Ok(rows.into_iter().map(|(jti,)| jti).collect())
}

/// The accounts holding outstanding credentials for a space.
pub async fn outstanding_credential_subjects(
    executor: impl sqlx::Executor<'_, Database = sqlx::Any>,
    backend: DatabaseBackend,
    space_id: &str,
) -> Result<Vec<String>, AppError> {
    let rows: Vec<(String,)> = crate::db::query_as(&adapt_sql(
        "SELECT DISTINCT issued_to FROM happyview_space_credentials WHERE space_id = ? AND revoked_at IS NULL AND expires_at > ?",
        backend,
    ))
    .bind(space_id)
    .bind(now_rfc3339())
    .fetch_all(executor)
    .await
    .map_err(|e| AppError::Internal(format!("failed to list credential holders: {e}")))?;
    Ok(rows.into_iter().map(|(did,)| did).collect())
}

/// The members whose repos in a space are held on their own PDS, in whole
/// or in part: `native` repos, repos being moved there (`migrating`), and
/// repos a migration left a copy of there (`remote_copy_at` set).
pub async fn list_repo_authors_on_remote_hosts(
    executor: impl sqlx::Executor<'_, Database = sqlx::Any>,
    backend: DatabaseBackend,
    space_id: &str,
) -> Result<Vec<String>, AppError> {
    let rows: Vec<(String,)> = crate::db::query_as(&adapt_sql(
        "SELECT author_did FROM happyview_space_repo_state \
         WHERE space_id = ? \
           AND (host_mode IN ('native', 'migrating') OR remote_copy_at IS NOT NULL) \
         ORDER BY author_did",
        backend,
    ))
    .bind(space_id)
    .fetch_all(executor)
    .await
    .map_err(|e| AppError::Internal(format!("failed to list repos on remote hosts: {e}")))?;
    Ok(rows.into_iter().map(|(did,)| did).collect())
}

/// The `jti`s of a space's credentials that haven't expired: the revoked
/// ones, or (`revoked` false) the ones still in force.
///
/// `expires_at` is text in more than one shape, so expiry is decided by
/// comparing times, after a loose cut in SQL.
pub async fn list_unexpired_credential_jtis(
    executor: impl sqlx::Executor<'_, Database = sqlx::Any>,
    backend: DatabaseBackend,
    space_id: &str,
    revoked: bool,
) -> Result<Vec<String>, AppError> {
    // A loose cut in SQL, a day early, so a shape that sorts differently is
    // still read; the comparison as times below decides.
    let sql = if revoked {
        "SELECT jti, expires_at FROM happyview_space_credentials \
         WHERE space_id = ? AND jti IS NOT NULL AND revoked_at IS NOT NULL AND expires_at > ?"
    } else {
        "SELECT jti, expires_at FROM happyview_space_credentials \
         WHERE space_id = ? AND jti IS NOT NULL AND revoked_at IS NULL AND expires_at > ?"
    };
    let rows: Vec<(String, String)> = crate::db::query_as(&adapt_sql(sql, backend))
        .bind(space_id)
        .bind((chrono::Utc::now() - chrono::Duration::days(1)).to_rfc3339())
        .fetch_all(executor)
        .await
        .map_err(|e| AppError::Internal(format!("failed to list space credentials: {e}")))?;
    let now = chrono::Utc::now();
    // Written in more than one RFC 3339 shape, so compared as times. One
    // that doesn't parse is kept: telling a host too much is harmless.
    let mut jtis: Vec<String> = rows
        .into_iter()
        .filter(|(_, expires_at)| {
            chrono::DateTime::parse_from_rfc3339(expires_at).map_or(true, |e| e > now)
        })
        .map(|(jti, _)| jti)
        .collect();
    jtis.sort();
    jtis.dedup();
    Ok(jtis)
}

/// Mark this space's credentials with any of `jtis` revoked, as an authority's
/// `notifyCredentialRevoked` asks. Idempotent: a credential already revoked
/// keeps its first revocation time. Returns how many were newly revoked.
pub async fn revoke_space_credentials_by_jti(
    pool: &sqlx::AnyPool,
    backend: DatabaseBackend,
    space_id: &str,
    jtis: &[String],
) -> Result<u64, AppError> {
    let now = now_rfc3339();
    let mut revoked = 0;
    for jti in jtis {
        let result = crate::db::query(&adapt_sql(
            "UPDATE happyview_space_credentials SET revoked_at = ? WHERE space_id = ? AND jti = ? AND revoked_at IS NULL",
            backend,
        ))
        .bind(&now)
        .bind(space_id)
        .bind(jti)
        .execute(pool)
        .await
        .map_err(|e| AppError::Internal(format!("failed to revoke space credentials: {e}")))?;
        revoked += result.rows_affected();
    }
    Ok(revoked)
}

/// Delete credential records that expired before `cutoff`. A credential is
/// refused once it expires, so its record, and any revocation on it, matters
/// only until then.
pub async fn purge_expired_credentials(
    pool: &sqlx::AnyPool,
    backend: DatabaseBackend,
    cutoff: &str,
) -> Result<u64, AppError> {
    crate::db::query(&adapt_sql(
        "DELETE FROM happyview_space_credentials WHERE expires_at < ?",
        backend,
    ))
    .bind(cutoff)
    .execute(pool)
    .await
    .map(|r| r.rows_affected())
    .map_err(|e| AppError::Internal(format!("failed to purge expired space credentials: {e}")))
}

/// Revoke all active space credentials issued to `did` within `space_id`.
/// Returns the number of credentials revoked.
pub async fn revoke_space_credentials_for_member(
    executor: impl sqlx::Executor<'_, Database = sqlx::Any>,
    backend: DatabaseBackend,
    space_id: &str,
    did: &str,
) -> Result<u64, AppError> {
    let sql = adapt_sql(
        "UPDATE happyview_space_credentials SET revoked_at = ? WHERE space_id = ? AND issued_to = ? AND revoked_at IS NULL",
        backend,
    );
    let result = crate::db::query(&sql)
        .bind(now_rfc3339())
        .bind(space_id)
        .bind(did)
        .execute(executor)
        .await
        .map_err(|e| AppError::Internal(format!("failed to revoke space credentials: {e}")))?;
    Ok(result.rows_affected())
}

pub async fn get_member(
    pool: &sqlx::AnyPool,
    backend: DatabaseBackend,
    space_id: &str,
    did: &str,
) -> Result<Option<SpaceMember>, AppError> {
    let sql = adapt_sql(
        "SELECT id, space_id, member_did, can_read, can_write, read_self, is_delegation, granted_by, created_at FROM happyview_space_members WHERE space_id = ? AND member_did = ?",
        backend,
    );

    let row: Option<MemberRow> = crate::db::query_as(&sql)
        .bind(space_id)
        .bind(did)
        .fetch_optional(pool)
        .await
        .map_err(|e| AppError::Internal(format!("failed to get member: {e}")))?;

    row.map(parse_member_row).transpose()
}

pub async fn list_direct_members(
    executor: impl sqlx::Executor<'_, Database = sqlx::Any>,
    backend: DatabaseBackend,
    space_id: &str,
) -> Result<Vec<SpaceMember>, AppError> {
    let sql = adapt_sql(
        "SELECT id, space_id, member_did, can_read, can_write, read_self, is_delegation, granted_by, created_at FROM happyview_space_members WHERE space_id = ? ORDER BY created_at ASC",
        backend,
    );

    let rows: Vec<MemberRow> = crate::db::query_as(&sql)
        .bind(space_id)
        .fetch_all(executor)
        .await
        .map_err(|e| AppError::Internal(format!("failed to list members: {e}")))?;

    rows.into_iter().map(parse_member_row).collect()
}

/// A page of a space's direct members, by DID, after `after`. Rows naming
/// another space (`is_delegation`) are not members by DID and are left out.
pub async fn list_member_page(
    pool: &sqlx::AnyPool,
    backend: DatabaseBackend,
    space_id: &str,
    after: Option<&str>,
    limit: i64,
) -> Result<Vec<SpaceMember>, AppError> {
    let after_clause = if after.is_some() {
        " AND member_did > ?"
    } else {
        ""
    };
    let sql = adapt_sql(
        &format!(
            "SELECT id, space_id, member_did, can_read, can_write, read_self, is_delegation, granted_by, created_at FROM happyview_space_members WHERE space_id = ? AND is_delegation = 0{after_clause} ORDER BY member_did ASC LIMIT ?"
        ),
        backend,
    );
    let mut query = crate::db::query_as::<MemberRow>(&sql).bind(space_id);
    if let Some(after) = after {
        query = query.bind(after);
    }
    let rows: Vec<MemberRow> = query
        .bind(limit)
        .fetch_all(pool)
        .await
        .map_err(|e| AppError::Internal(format!("failed to list members: {e}")))?;
    rows.into_iter().map(parse_member_row).collect()
}

/// Remove a member by DID in the caller's transaction, returning whether one
/// was there. Rows naming another space are not touched.
pub async fn remove_direct_member(
    executor: impl sqlx::Executor<'_, Database = sqlx::Any>,
    backend: DatabaseBackend,
    space_id: &str,
    did: &str,
) -> Result<bool, sqlx::Error> {
    crate::db::query(&adapt_sql(
        "DELETE FROM happyview_space_members WHERE space_id = ? AND member_did = ? AND is_delegation = 0",
        backend,
    ))
    .bind(space_id)
    .bind(did)
    .execute(executor)
    .await
    .map(|r| r.rows_affected() > 0)
}

/// Drop a repo from a space's writer set, returning whether it was in it.
pub async fn remove_writer(
    executor: impl sqlx::Executor<'_, Database = sqlx::Any>,
    backend: DatabaseBackend,
    space_id: &str,
    did: &str,
) -> Result<bool, sqlx::Error> {
    crate::db::query(&adapt_sql(
        "DELETE FROM happyview_space_writers WHERE space_id = ? AND repo_did = ?",
        backend,
    ))
    .bind(space_id)
    .bind(did)
    .execute(executor)
    .await
    .map(|r| r.rows_affected() > 0)
}

/// A space's direct members' access, by DID, in the caller's transaction.
/// Rows naming another space (`is_delegation`) are left out. With `only`,
/// just those DIDs.
pub async fn direct_member_access(
    executor: impl sqlx::Executor<'_, Database = sqlx::Any>,
    backend: DatabaseBackend,
    space_id: &str,
    only: Option<&[String]>,
) -> Result<Vec<(String, MemberAccess)>, AppError> {
    let filter = match only {
        Some([]) => return Ok(Vec::new()),
        Some(dids) => format!(" AND member_did IN ({})", vec!["?"; dids.len()].join(", ")),
        None => String::new(),
    };
    let sql = adapt_sql(
        &format!(
            "SELECT id, space_id, member_did, can_read, can_write, read_self, is_delegation, granted_by, created_at FROM happyview_space_members WHERE space_id = ? AND is_delegation = 0{filter} ORDER BY member_did ASC"
        ),
        backend,
    );
    let mut query = crate::db::query_as::<MemberRow>(&sql).bind(space_id);
    for did in only.unwrap_or_default() {
        query = query.bind(did);
    }
    let rows = query
        .fetch_all(executor)
        .await
        .map_err(|e| AppError::Internal(format!("failed to list members: {e}")))?;
    rows.into_iter()
        .map(|r| parse_member_row(r).map(|m| (m.did, m.access)))
        .collect()
}
/// One repo's records in one collection of a space, in the caller's
/// transaction. With `rkeys`, just those records.
pub async fn repo_collection_records(
    executor: impl sqlx::Executor<'_, Database = sqlx::Any>,
    backend: DatabaseBackend,
    space_id: &str,
    author_did: &str,
    collection: &str,
    rkeys: Option<&[String]>,
) -> Result<Vec<SpaceRecord>, AppError> {
    let filter = match rkeys {
        Some([]) => return Ok(Vec::new()),
        Some(keys) => format!(" AND rkey IN ({})", vec!["?"; keys.len()].join(", ")),
        None => String::new(),
    };
    let sql = adapt_sql(
        &format!(
            "SELECT uri, space_id, author_did, collection, rkey, record, cid, indexed_at FROM happyview_space_records WHERE space_id = ? AND author_did = ? AND collection = ?{filter} ORDER BY rkey ASC"
        ),
        backend,
    );
    let mut query = crate::db::query_as::<RecordRow>(&sql)
        .bind(space_id)
        .bind(author_did)
        .bind(collection);
    for rkey in rkeys.unwrap_or_default() {
        query = query.bind(rkey);
    }
    let rows = query
        .fetch_all(executor)
        .await
        .map_err(|e| AppError::Internal(format!("failed to list space records: {e}")))?;
    rows.into_iter().map(parse_record_row).collect()
}

/// A space nested in another: its members are members of the nesting space,
/// with at most `read` and `write`.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct NestedRef {
    #[serde(rename = "space")]
    pub target_space_uri: String,
    pub read: bool,
    pub write: bool,
    pub added_by: Option<String>,
    pub created_at: String,
}

/// Nest `target_space_uri`, the address of the space `target_space_id`, in a
/// space, or replace the access an existing reference grants.
pub async fn upsert_nested(
    executor: impl sqlx::Executor<'_, Database = sqlx::Any>,
    backend: DatabaseBackend,
    space_id: &str,
    target_space_id: &str,
    reference: &NestedRef,
) -> Result<(), AppError> {
    crate::db::query(&adapt_sql(
        "INSERT INTO happyview_space_nested (id, space_id, target_space_uri, target_space_id, can_read, can_write, added_by, created_at) VALUES (?, ?, ?, ?, ?, ?, ?, ?) \
         ON CONFLICT (space_id, target_space_uri) DO UPDATE SET target_space_id = excluded.target_space_id, can_read = excluded.can_read, can_write = excluded.can_write, added_by = excluded.added_by",
        backend,
    ))
    .bind(uuid::Uuid::new_v4().to_string())
    .bind(space_id)
    .bind(&reference.target_space_uri)
    .bind(target_space_id)
    .bind(i32::from(reference.read))
    .bind(i32::from(reference.write))
    .bind(&reference.added_by)
    .bind(&reference.created_at)
    .execute(executor)
    .await
    .map_err(|e| AppError::Internal(format!("failed to nest space: {e}")))?;
    Ok(())
}

/// Remove a nested space, returning whether it was there.
pub async fn delete_nested(
    executor: impl sqlx::Executor<'_, Database = sqlx::Any>,
    backend: DatabaseBackend,
    space_id: &str,
    target_space_uri: &str,
) -> Result<bool, AppError> {
    crate::db::query(&adapt_sql(
        "DELETE FROM happyview_space_nested WHERE space_id = ? AND target_space_uri = ?",
        backend,
    ))
    .bind(space_id)
    .bind(target_space_uri)
    .execute(executor)
    .await
    .map(|r| r.rows_affected() > 0)
    .map_err(|e| AppError::Internal(format!("failed to remove nested space: {e}")))
}

/// A nested reference's row id and creation time, if the space has one to
/// `target_space_uri`.
pub async fn nested_row(
    executor: impl sqlx::Executor<'_, Database = sqlx::Any>,
    backend: DatabaseBackend,
    space_id: &str,
    target_space_uri: &str,
) -> Result<Option<(String, String)>, AppError> {
    crate::db::query_as(&adapt_sql(
        "SELECT id, created_at FROM happyview_space_nested WHERE space_id = ? AND target_space_uri = ?",
        backend,
    ))
    .bind(space_id)
    .bind(target_space_uri)
    .fetch_optional(executor)
    .await
    .map_err(|e| AppError::Internal(format!("failed to read nested space: {e}")))
}

/// Remove a space's delegation entries (`is_delegation`) stored under any of
/// `names`, returning how many there were.
pub async fn delete_delegation_entries(
    executor: impl sqlx::Executor<'_, Database = sqlx::Any>,
    backend: DatabaseBackend,
    space_id: &str,
    names: &[String],
) -> Result<u64, AppError> {
    if names.is_empty() {
        return Ok(0);
    }
    let sql = adapt_sql(
        &format!(
            "DELETE FROM happyview_space_members WHERE space_id = ? AND is_delegation = 1 AND member_did IN ({})",
            vec!["?"; names.len()].join(", ")
        ),
        backend,
    );
    let mut query = crate::db::query(&sql).bind(space_id);
    for name in names {
        query = query.bind(name);
    }
    query
        .execute(executor)
        .await
        .map(|r| r.rows_affected())
        .map_err(|e| AppError::Internal(format!("failed to remove members: {e}")))
}

/// Remove every space nested in a space, as discarding its member list does.
pub async fn delete_all_nested(
    executor: impl sqlx::Executor<'_, Database = sqlx::Any>,
    backend: DatabaseBackend,
    space_id: &str,
) -> Result<(), AppError> {
    crate::db::query(&adapt_sql(
        "DELETE FROM happyview_space_nested WHERE space_id = ?",
        backend,
    ))
    .bind(space_id)
    .execute(executor)
    .await
    .map(drop)
    .map_err(|e| AppError::Internal(format!("failed to remove nested spaces: {e}")))
}

/// Remove every reference that nests a space, by its id or its address, as
/// deleting the space does.
pub async fn delete_nested_naming(
    executor: impl sqlx::Executor<'_, Database = sqlx::Any>,
    backend: DatabaseBackend,
    target_space_id: &str,
    target_space_uri: &str,
) -> Result<(), AppError> {
    crate::db::query(&adapt_sql(
        "DELETE FROM happyview_space_nested WHERE target_space_id = ? OR target_space_uri = ?",
        backend,
    ))
    .bind(target_space_id)
    .bind(target_space_uri)
    .execute(executor)
    .await
    .map(drop)
    .map_err(|e| AppError::Internal(format!("failed to remove nested spaces: {e}")))
}

/// The spaces nested in a space, by address.
pub async fn list_nested(
    executor: impl sqlx::Executor<'_, Database = sqlx::Any>,
    backend: DatabaseBackend,
    space_id: &str,
) -> Result<Vec<NestedRef>, AppError> {
    let rows: Vec<(String, i32, i32, Option<String>, String)> = crate::db::query_as(&adapt_sql(
        "SELECT target_space_uri, can_read, can_write, added_by, created_at FROM happyview_space_nested WHERE space_id = ? ORDER BY target_space_uri ASC",
        backend,
    ))
    .bind(space_id)
    .fetch_all(executor)
    .await
    .map_err(|e| AppError::Internal(format!("failed to list nested spaces: {e}")))?;
    Ok(rows
        .into_iter()
        .map(
            |(target_space_uri, read, write, added_by, created_at)| NestedRef {
                target_space_uri,
                read: read != 0,
                write: write != 0,
                added_by,
                created_at,
            },
        )
        .collect())
}

pub async fn list_spaces_for_member(
    pool: &sqlx::AnyPool,
    backend: DatabaseBackend,
    did: &str,
) -> Result<Vec<SpaceMember>, AppError> {
    let sql = adapt_sql(
        "SELECT id, space_id, member_did, can_read, can_write, read_self, is_delegation, granted_by, created_at FROM happyview_space_members WHERE member_did = ? ORDER BY created_at ASC",
        backend,
    );

    let rows: Vec<MemberRow> = crate::db::query_as(&sql)
        .bind(did)
        .fetch_all(pool)
        .await
        .map_err(|e| AppError::Internal(format!("failed to list spaces for member: {e}")))?;

    rows.into_iter().map(parse_member_row).collect()
}

type MemberRow = (
    String,         // id
    String,         // space_id
    String,         // member_did
    i32,            // can_read
    i32,            // can_write
    i32,            // read_self
    i32,            // is_delegation
    Option<String>, // granted_by
    String,         // created_at
);

fn parse_member_row(r: MemberRow) -> Result<SpaceMember, AppError> {
    Ok(SpaceMember {
        id: r.0,
        space_id: r.1,
        did: r.2,
        access: MemberAccess {
            read: r.3 != 0,
            write: r.4 != 0,
            read_self: r.5 != 0,
        },
        is_delegation: r.6 != 0,
        granted_by: r.7,
        created_at: r.8,
    })
}

// ---------------------------------------------------------------------------
// Space Records
// ---------------------------------------------------------------------------

pub async fn upsert_space_record(
    conn: &mut sqlx::AnyConnection,
    backend: DatabaseBackend,
    record: &SpaceRecord,
) -> Result<(), AppError> {
    let now = now_rfc3339();
    let record_json = serde_json::to_string(&record.record)
        .map_err(|e| AppError::Internal(format!("failed to serialize record: {e}")))?;

    let sql = match backend {
        DatabaseBackend::Sqlite => {
            "INSERT OR REPLACE INTO happyview_space_records (uri, space_id, author_did, collection, rkey, record, cid, indexed_at) VALUES (?, ?, ?, ?, ?, ?, ?, ?)".to_string()
        }
        DatabaseBackend::Postgres => adapt_sql(
            "INSERT INTO happyview_space_records (uri, space_id, author_did, collection, rkey, record, cid, indexed_at) VALUES (?, ?, ?, ?, ?, ?, ?, ?) ON CONFLICT (uri) DO UPDATE SET record = EXCLUDED.record, cid = EXCLUDED.cid, indexed_at = EXCLUDED.indexed_at",
            backend,
        ),
    };

    crate::db::query(&sql)
        .bind(&record.uri)
        .bind(&record.space_id)
        .bind(&record.author_did)
        .bind(&record.collection)
        .bind(&record.rkey)
        .bind(&record_json)
        .bind(&record.cid)
        .bind(&now)
        .execute(&mut *conn)
        .await
        .map_err(|e| AppError::Internal(format!("failed to upsert space record: {e}")))?;

    crate::spaces::blob_store::index_refs(
        conn,
        backend,
        &record.uri,
        &record.author_did,
        &record.record,
    )
    .await
}

pub async fn get_space_record(
    executor: impl sqlx::Executor<'_, Database = sqlx::Any>,
    backend: DatabaseBackend,
    uri: &str,
) -> Result<Option<SpaceRecord>, AppError> {
    let sql = adapt_sql(
        "SELECT uri, space_id, author_did, collection, rkey, record, cid, indexed_at FROM happyview_space_records WHERE uri = ?",
        backend,
    );

    let row: Option<RecordRow> = crate::db::query_as(&sql)
        .bind(uri)
        .fetch_optional(executor)
        .await
        .map_err(|e| AppError::Internal(format!("failed to get space record: {e}")))?;

    row.map(parse_record_row).transpose()
}

/// Which repo a by-parts lookup reads.
pub enum RecordRepo<'a> {
    /// Exactly this author's record.
    Author(&'a str),
    /// Any author's, preferring this DID's own, then the lowest author DID, so
    /// one collection and rkey written by several authors always answers the
    /// same record.
    Prefer(&'a str),
}

pub async fn get_space_record_by_parts(
    pool: &sqlx::AnyPool,
    backend: DatabaseBackend,
    space_id: &str,
    repo: RecordRepo<'_>,
    collection: &str,
    rkey: &str,
) -> Result<Option<SpaceRecord>, AppError> {
    const COLUMNS: &str = "SELECT uri, space_id, author_did, collection, rkey, record, cid, indexed_at FROM happyview_space_records WHERE space_id = ? AND collection = ? AND rkey = ?";
    let (sql, did) = match repo {
        RecordRepo::Author(did) => (format!("{COLUMNS} AND author_did = ? LIMIT 1"), did),
        RecordRepo::Prefer(did) => (
            format!(
                "{COLUMNS} ORDER BY CASE WHEN author_did = ? THEN 0 ELSE 1 END, author_did LIMIT 1"
            ),
            did,
        ),
    };
    let sql = adapt_sql(&sql, backend);

    let row: Option<RecordRow> = crate::db::query_as(&sql)
        .bind(space_id)
        .bind(collection)
        .bind(rkey)
        .bind(did)
        .fetch_optional(pool)
        .await
        .map_err(|e| AppError::Internal(format!("failed to get space record: {e}")))?;

    row.map(parse_record_row).transpose()
}

#[allow(clippy::too_many_arguments)]
pub async fn list_space_records(
    pool: &sqlx::AnyPool,
    backend: DatabaseBackend,
    space_id: &str,
    repo: Option<&str>,
    collection: Option<&str>,
    limit: i64,
    cursor: Option<&str>,
    reverse: bool,
) -> Result<(Vec<SpaceRecord>, Option<String>), AppError> {
    let decoded_cursor = cursor.and_then(decode_cursor);

    let mut conditions = vec!["space_id = ?".to_string()];
    if repo.is_some() {
        conditions.push("author_did = ?".to_string());
    }
    if collection.is_some() {
        conditions.push("collection = ?".to_string());
    }
    let (cursor_cmp, order) = if reverse { ("<", "DESC") } else { (">", "ASC") };
    if decoded_cursor.is_some() {
        conditions.push(format!(
            "(indexed_at {cursor_cmp} ? OR (indexed_at = ? AND uri {cursor_cmp} ?))"
        ));
    }

    let where_clause = conditions.join(" AND ");
    let raw = format!(
        "SELECT uri, space_id, author_did, collection, rkey, record, cid, indexed_at FROM happyview_space_records WHERE {} ORDER BY indexed_at {}, uri {} LIMIT ?",
        where_clause, order, order
    );
    let sql = adapt_sql(&raw, backend);

    let mut query = crate::db::query_as::<RecordRow>(&sql).bind(space_id);
    if let Some(r) = repo {
        query = query.bind(r);
    }
    if let Some(c) = collection {
        query = query.bind(c);
    }
    if let Some((ref ts, ref uri)) = decoded_cursor {
        query = query.bind(ts.as_str()).bind(ts.as_str()).bind(uri.as_str());
    }
    query = query.bind(limit);

    let rows = query
        .fetch_all(pool)
        .await
        .map_err(|e| AppError::Internal(format!("failed to list space records: {e}")))?;

    let records: Vec<SpaceRecord> = rows
        .into_iter()
        .map(parse_record_row)
        .collect::<Result<_, _>>()?;

    let next_cursor = if records.len() as i64 == limit {
        records.last().map(|r| encode_cursor(&r.indexed_at, &r.uri))
    } else {
        None
    };

    Ok((records, next_cursor))
}

/// One author's records across every space, newest first.
#[allow(clippy::too_many_arguments)]
pub async fn list_author_space_records(
    pool: &sqlx::AnyPool,
    backend: DatabaseBackend,
    author_did: &str,
    space_id: Option<&str>,
    collection: Option<&str>,
    limit: i64,
    cursor: Option<&str>,
) -> Result<(Vec<SpaceRecord>, Option<String>), AppError> {
    let decoded_cursor = cursor.and_then(decode_cursor);
    let mut conditions = vec!["author_did = ?".to_string()];
    if space_id.is_some() {
        conditions.push("space_id = ?".to_string());
    }
    if collection.is_some() {
        conditions.push("collection = ?".to_string());
    }
    if decoded_cursor.is_some() {
        conditions.push("(indexed_at < ? OR (indexed_at = ? AND uri < ?))".to_string());
    }
    let sql = adapt_sql(
        &format!(
            "SELECT uri, space_id, author_did, collection, rkey, record, cid, indexed_at FROM happyview_space_records WHERE {} ORDER BY indexed_at DESC, uri DESC LIMIT ?",
            conditions.join(" AND ")
        ),
        backend,
    );
    let mut query = crate::db::query_as::<RecordRow>(&sql).bind(author_did);
    if let Some(s) = space_id {
        query = query.bind(s);
    }
    if let Some(c) = collection {
        query = query.bind(c);
    }
    if let Some((ref ts, ref uri)) = decoded_cursor {
        query = query.bind(ts.as_str()).bind(ts.as_str()).bind(uri.as_str());
    }
    let rows = query
        .bind(limit)
        .fetch_all(pool)
        .await
        .map_err(|e| AppError::Internal(format!("failed to list author space records: {e}")))?;
    let records: Vec<SpaceRecord> = rows
        .into_iter()
        .map(parse_record_row)
        .collect::<Result<_, _>>()?;
    let next_cursor = (records.len() as i64 == limit)
        .then(|| records.last().map(|r| encode_cursor(&r.indexed_at, &r.uri)))
        .flatten();
    Ok((records, next_cursor))
}

/// Spaces an account belongs to or has written in, with how many records it
/// has in each.
pub async fn list_author_spaces(
    pool: &sqlx::AnyPool,
    backend: DatabaseBackend,
    did: &str,
) -> Result<Vec<(Space, i64)>, AppError> {
    let sql = adapt_sql(
        "SELECT id, did, authority_did, creator_did, type_nsid, skey, display_name, description, read_policy, write_policy, app_access, config, revision, created_at, updated_at FROM happyview_spaces WHERE id IN (SELECT space_id FROM happyview_space_members WHERE member_did = ? UNION SELECT space_id FROM happyview_space_records WHERE author_did = ?) ORDER BY created_at DESC, id DESC",
        backend,
    );
    let rows: Vec<SpaceRow> = crate::db::query_as(&sql)
        .bind(did)
        .bind(did)
        .fetch_all(pool)
        .await
        .map_err(|e| AppError::Internal(format!("failed to list account spaces: {e}")))?;

    let count_sql = adapt_sql(
        "SELECT space_id, COUNT(*) FROM happyview_space_records WHERE author_did = ? GROUP BY space_id",
        backend,
    );
    let counts: std::collections::HashMap<String, i64> =
        crate::db::query_as::<(String, i64)>(&count_sql)
            .bind(did)
            .fetch_all(pool)
            .await
            .map_err(|e| AppError::Internal(format!("failed to count account records: {e}")))?
            .into_iter()
            .collect();

    rows.into_iter()
        .map(|r| {
            let space = parse_space_row(r)?;
            let count = counts.get(&space.id).copied().unwrap_or(0);
            Ok((space, count))
        })
        .collect()
}

pub async fn list_all_space_records(
    executor: impl sqlx::Executor<'_, Database = sqlx::Any>,
    backend: DatabaseBackend,
    space_id: &str,
    author_did: &str,
) -> Result<Vec<SpaceRecord>, AppError> {
    let sql = adapt_sql(
        "SELECT uri, space_id, author_did, collection, rkey, record, cid, indexed_at FROM happyview_space_records WHERE space_id = ? AND author_did = ? ORDER BY collection, rkey",
        backend,
    );

    let rows: Vec<RecordRow> = crate::db::query_as(&sql)
        .bind(space_id)
        .bind(author_did)
        .fetch_all(executor)
        .await
        .map_err(|e| AppError::Internal(format!("failed to list all space records: {e}")))?;

    rows.into_iter().map(parse_record_row).collect()
}

pub async fn insert_space_record(
    conn: &mut sqlx::AnyConnection,
    backend: DatabaseBackend,
    record: &SpaceRecord,
) -> Result<(), AppError> {
    let now = now_rfc3339();
    let record_json = serde_json::to_string(&record.record)
        .map_err(|e| AppError::Internal(format!("failed to serialize record: {e}")))?;

    let sql = adapt_sql(
        "INSERT INTO happyview_space_records (uri, space_id, author_did, collection, rkey, record, cid, indexed_at) VALUES (?, ?, ?, ?, ?, ?, ?, ?)",
        backend,
    );

    crate::db::query(&sql)
        .bind(&record.uri)
        .bind(&record.space_id)
        .bind(&record.author_did)
        .bind(&record.collection)
        .bind(&record.rkey)
        .bind(&record_json)
        .bind(&record.cid)
        .bind(&now)
        .execute(&mut *conn)
        .await
        .map_err(|e| {
            let msg = e.to_string();
            if msg.contains("UNIQUE") || msg.contains("duplicate") || msg.contains("unique") {
                AppError::Conflict("Record already exists".into())
            } else {
                AppError::Internal(format!("failed to create space record: {e}"))
            }
        })?;

    crate::spaces::blob_store::index_refs(
        conn,
        backend,
        &record.uri,
        &record.author_did,
        &record.record,
    )
    .await
}

pub async fn upsert_space_record_with_swap(
    conn: &mut sqlx::AnyConnection,
    backend: DatabaseBackend,
    record: &SpaceRecord,
    swap_cid: &str,
) -> Result<(), AppError> {
    let now = now_rfc3339();
    let record_json = serde_json::to_string(&record.record)
        .map_err(|e| AppError::Internal(format!("failed to serialize record: {e}")))?;

    let sql = adapt_sql(
        "UPDATE happyview_space_records SET record = ?, cid = ?, indexed_at = ? WHERE uri = ? AND cid = ?",
        backend,
    );

    let result = crate::db::query(&sql)
        .bind(&record_json)
        .bind(&record.cid)
        .bind(&now)
        .bind(&record.uri)
        .bind(swap_cid)
        .execute(&mut *conn)
        .await
        .map_err(|e| AppError::Internal(format!("failed to update space record: {e}")))?;

    if result.rows_affected() == 0 {
        let existing = get_space_record(&mut *conn, backend, &record.uri).await?;
        if existing.is_some() {
            return Err(AppError::Conflict("Record CID mismatch".into()));
        }
        return Err(AppError::NotFound("Record not found".into()));
    }

    crate::spaces::blob_store::index_refs(
        conn,
        backend,
        &record.uri,
        &record.author_did,
        &record.record,
    )
    .await
}

/// One repo's records as `(uri, collection, rkey, cid)`, read on `conn` so a
/// write transaction sees the records it holds the space's lock over.
pub async fn list_space_record_keys(
    conn: &mut sqlx::AnyConnection,
    backend: DatabaseBackend,
    space_id: &str,
    author_did: &str,
) -> Result<Vec<(String, String, String, String)>, AppError> {
    let sql = adapt_sql(
        "SELECT uri, collection, rkey, cid FROM happyview_space_records WHERE space_id = ? AND author_did = ? ORDER BY collection, rkey",
        backend,
    );
    crate::db::query_as(&sql)
        .bind(space_id)
        .bind(author_did)
        .fetch_all(&mut *conn)
        .await
        .map_err(|e| AppError::Internal(format!("failed to list space records: {e}")))
}

/// Delete every record `author_did` holds in a space except those in `keep`,
/// in one statement.
pub async fn delete_space_records_except(
    conn: &mut sqlx::AnyConnection,
    backend: DatabaseBackend,
    space_id: &str,
    author_did: &str,
    keep: &[&str],
) -> Result<u64, AppError> {
    let mut sql =
        "DELETE FROM happyview_space_records WHERE space_id = ? AND author_did = ?".to_string();
    if !keep.is_empty() {
        sql.push_str(&format!(
            " AND collection NOT IN ({})",
            vec!["?"; keep.len()].join(", ")
        ));
    }
    let sql = adapt_sql(&sql, backend);
    let mut query = crate::db::query(&sql).bind(space_id).bind(author_did);
    for collection in keep {
        query = query.bind(*collection);
    }
    query
        .execute(&mut *conn)
        .await
        .map(|r| r.rows_affected())
        .map_err(|e| AppError::Internal(format!("failed to clear space records: {e}")))
}

pub async fn delete_space_record(
    executor: impl sqlx::Executor<'_, Database = sqlx::Any>,
    backend: DatabaseBackend,
    uri: &str,
) -> Result<bool, AppError> {
    let sql = adapt_sql("DELETE FROM happyview_space_records WHERE uri = ?", backend);

    let result = crate::db::query(&sql)
        .bind(uri)
        .execute(executor)
        .await
        .map_err(|e| AppError::Internal(format!("failed to delete space record: {e}")))?;

    Ok(result.rows_affected() > 0)
}

pub async fn delete_space_record_with_swap(
    conn: &mut sqlx::AnyConnection,
    backend: DatabaseBackend,
    uri: &str,
    swap_cid: &str,
) -> Result<bool, AppError> {
    let sql = adapt_sql(
        "DELETE FROM happyview_space_records WHERE uri = ? AND cid = ?",
        backend,
    );

    let result = crate::db::query(&sql)
        .bind(uri)
        .bind(swap_cid)
        .execute(&mut *conn)
        .await
        .map_err(|e| AppError::Internal(format!("failed to delete space record: {e}")))?;

    if result.rows_affected() == 0 {
        let existing = get_space_record(&mut *conn, backend, uri).await?;
        if existing.is_some() {
            return Err(AppError::Conflict("Record CID mismatch".into()));
        }
        return Err(AppError::NotFound("Record not found".into()));
    }

    Ok(true)
}

pub async fn update_space_revision(
    executor: impl sqlx::Executor<'_, Database = sqlx::Any>,
    backend: DatabaseBackend,
    space_id: &str,
    revision: &str,
) -> Result<(), AppError> {
    let now = now_rfc3339();
    let sql = adapt_sql(
        "UPDATE happyview_spaces SET revision = ?, updated_at = ? WHERE id = ?",
        backend,
    );

    crate::db::query(&sql)
        .bind(revision)
        .bind(&now)
        .bind(space_id)
        .execute(executor)
        .await
        .map_err(|e| AppError::Internal(format!("failed to update space revision: {e}")))?;

    Ok(())
}

// ---------------------------------------------------------------------------
// Repo State
// ---------------------------------------------------------------------------

pub async fn get_or_create_repo_state(
    conn: &mut sqlx::AnyConnection,
    backend: DatabaseBackend,
    space_id: &str,
    author_did: &str,
) -> Result<RepoState, AppError> {
    if let Some(state) = read_repo_state(conn, backend, space_id, author_did).await? {
        return Ok(state);
    }
    // Only a space this instance hosts can gain a repo hosted here. One handed
    // (or being handed) to another PDS gets its new writers' rows through
    // `get_or_create_native_repo_state`.
    if !space_hosted_here(&mut *conn, backend, space_id).await? {
        return Err(crate::spaces::authority::space_delegated());
    }
    insert_repo_state(conn, backend, space_id, author_did, "polyfill").await
}

/// [`get_or_create_repo_state`] for the index of a space this instance
/// doesn't host: a missing row is created `native`, since the repo lives on
/// its author's PDS. An existing row is returned unchanged, whatever its mode.
pub async fn get_or_create_native_repo_state(
    conn: &mut sqlx::AnyConnection,
    backend: DatabaseBackend,
    space_id: &str,
    author_did: &str,
) -> Result<RepoState, AppError> {
    if let Some(state) = read_repo_state(conn, backend, space_id, author_did).await? {
        return Ok(state);
    }
    insert_repo_state(conn, backend, space_id, author_did, "native").await
}

/// Whether this instance hosts the space `space_id`: it does unless the space
/// is on a DID it created and has handed, or is handing, to another PDS.
pub(crate) async fn space_hosted_here(
    conn: &mut sqlx::AnyConnection,
    backend: DatabaseBackend,
    space_id: &str,
) -> Result<bool, AppError> {
    Ok(crate::spaces::hosting::on(conn, backend, space_id).await?
        == crate::spaces::hosting::Hosting::Hosted)
}

async fn insert_repo_state(
    conn: &mut sqlx::AnyConnection,
    backend: DatabaseBackend,
    space_id: &str,
    author_did: &str,
    host_mode: &str,
) -> Result<RepoState, AppError> {
    // Callers outside a transaction can race to create the same author's
    // state, so the insert yields to whichever lands first and the row is
    // read back rather than assumed.
    let insert_sql = adapt_sql(
        "INSERT INTO happyview_space_repo_state (id, space_id, author_did, lthash_state, rev, hash, ikm, sig, mac, host_mode, sync_cursor, updated_at) VALUES (?, ?, ?, ?, NULL, NULL, NULL, NULL, NULL, ?, NULL, ?) ON CONFLICT (space_id, author_did) DO NOTHING",
        backend,
    );
    crate::db::query(&insert_sql)
        .bind(uuid::Uuid::new_v4().to_string())
        .bind(space_id)
        .bind(author_did)
        .bind(vec![0u8; 2048])
        .bind(host_mode)
        .bind(now_rfc3339())
        .execute(&mut *conn)
        .await
        .map_err(|e| AppError::Internal(format!("failed to create repo state: {e}")))?;

    read_repo_state(conn, backend, space_id, author_did)
        .await?
        .ok_or_else(|| AppError::Internal("repo state missing after insert".into()))
}

/// Whether this instance holds `did`'s repo in the space `space_id`: in
/// `polyfill` mode, or `migrating` to the author's PDS.
pub async fn holds_repo_in(
    pool: &sqlx::AnyPool,
    backend: DatabaseBackend,
    space_id: &str,
    did: &str,
) -> Result<bool, AppError> {
    let row: Option<(String,)> = crate::db::query_as(&adapt_sql(
        "SELECT author_did FROM happyview_space_repo_state WHERE space_id = ? AND author_did = ? AND host_mode IN (?, ?)",
        backend,
    ))
    .bind(space_id)
    .bind(did)
    .bind(crate::spaces::host_mode::HostMode::Polyfill.as_str())
    .bind(crate::spaces::host_mode::HostMode::Migrating.as_str())
    .fetch_optional(pool)
    .await
    .map_err(|e| AppError::Internal(format!("failed to look up a held repo: {e}")))?;
    Ok(row.is_some())
}

/// An author's repo state, or `None` when they have never written here.
/// Unlike [`get_or_create_repo_state`] it writes nothing, so it is safe
/// outside a space write transaction.
pub async fn read_repo_state(
    conn: &mut sqlx::AnyConnection,
    backend: DatabaseBackend,
    space_id: &str,
    author_did: &str,
) -> Result<Option<RepoState>, AppError> {
    let sql = adapt_sql(
        "SELECT id, space_id, author_did, lthash_state, rev, hash, ikm, sig, mac, host_mode, sync_cursor, updated_at FROM happyview_space_repo_state WHERE space_id = ? AND author_did = ?",
        backend,
    );
    let row: Option<RepoStateRow> = crate::db::query_as(&sql)
        .bind(space_id)
        .bind(author_did)
        .fetch_optional(&mut *conn)
        .await
        .map_err(|e| AppError::Internal(format!("failed to get repo state: {e}")))?;
    row.map(parse_repo_state_row).transpose()
}

pub async fn update_repo_state(
    executor: impl sqlx::Executor<'_, Database = sqlx::Any>,
    backend: DatabaseBackend,
    state: &RepoState,
) -> Result<(), AppError> {
    let now = now_rfc3339();
    let sql = adapt_sql(
        "UPDATE happyview_space_repo_state SET lthash_state = ?, rev = ?, hash = ?, ikm = ?, sig = ?, mac = ?, host_mode = ?, sync_cursor = ?, updated_at = ? WHERE id = ?",
        backend,
    );

    crate::db::query(&sql)
        .bind(&state.lthash_state)
        .bind(&state.rev)
        .bind(&state.hash)
        .bind(&state.ikm)
        .bind(&state.sig)
        .bind(&state.mac)
        .bind(state.host_mode.as_str())
        .bind(&state.sync_cursor)
        .bind(&now)
        .bind(&state.id)
        .execute(executor)
        .await
        .map_err(|e| AppError::Internal(format!("failed to update repo state: {e}")))?;

    Ok(())
}

type RepoStateRow = (
    String,          // id
    String,          // space_id
    String,          // author_did
    Vec<u8>,         // lthash_state
    Option<String>,  // rev
    Option<Vec<u8>>, // hash
    Option<Vec<u8>>, // ikm
    Option<Vec<u8>>, // sig
    Option<Vec<u8>>, // mac
    String,          // host_mode
    Option<String>,  // sync_cursor
    String,          // updated_at
);

fn parse_repo_state_row(r: RepoStateRow) -> Result<RepoState, AppError> {
    Ok(RepoState {
        id: r.0,
        space_id: r.1,
        author_did: r.2,
        lthash_state: r.3,
        rev: r.4,
        hash: r.5,
        ikm: r.6,
        sig: r.7,
        mac: r.8,
        host_mode: crate::spaces::host_mode::HostMode::parse_or_default(&r.9),
        sync_cursor: r.10,
        updated_at: r.11,
    })
}

// ---------------------------------------------------------------------------
// Notification Registrations
// ---------------------------------------------------------------------------

/// Remove every registration a service holds for a space.
///
/// Idempotent: the lexicon says unregisterNotify "succeeds whether or not a
/// matching registration existed", so the row count is informational rather
/// than a not-found signal.
pub async fn delete_notify_registrations_for_service(
    pool: &sqlx::AnyPool,
    backend: DatabaseBackend,
    space_id: &str,
    service: &str,
) -> Result<u64, AppError> {
    let sql = adapt_sql(
        "DELETE FROM happyview_space_notify_registrations WHERE space_id = ? AND service = ?",
        backend,
    );
    let result = crate::db::query(&sql)
        .bind(space_id)
        .bind(service)
        .execute(pool)
        .await
        .map_err(|e| AppError::Internal(format!("failed to delete notify registrations: {e}")))?;
    Ok(result.rows_affected())
}

/// Every `(space_id, author_did)` this DID owns that still lives on HappyView.
pub async fn list_polyfill_repos_for_author(
    pool: &sqlx::AnyPool,
    backend: DatabaseBackend,
    author_did: &str,
) -> Result<Vec<(String, String)>, AppError> {
    let sql = adapt_sql(
        "SELECT space_id, author_did FROM happyview_space_repo_state \
         WHERE author_did = ? AND host_mode = 'polyfill'",
        backend,
    );
    crate::db::query_as(&sql)
        .bind(author_did)
        .fetch_all(pool)
        .await
        .map_err(|e| AppError::Internal(format!("failed to list polyfill repos: {e}")))
}

/// Store a registration, replacing the service's earlier one for this space.
pub async fn register_notify(
    pool: &sqlx::AnyPool,
    backend: DatabaseBackend,
    reg: &NotifyRegistration,
) -> Result<(), AppError> {
    let now = now_rfc3339();
    let sql = adapt_sql(
        "INSERT INTO happyview_space_notify_registrations (id, space_id, service, endpoint, registered_by, expires_at, created_at, delivery) VALUES (?, ?, ?, ?, ?, ?, ?, ?) \
         ON CONFLICT (space_id, service) DO UPDATE SET id = excluded.id, endpoint = excluded.endpoint, registered_by = excluded.registered_by, expires_at = excluded.expires_at, created_at = excluded.created_at, delivery = excluded.delivery",
        backend,
    );

    crate::db::query(&sql)
        .bind(&reg.id)
        .bind(&reg.space_id)
        .bind(&reg.service)
        .bind(&reg.endpoint)
        .bind(&reg.registered_by)
        .bind(&reg.expires_at)
        .bind(&now)
        .bind(reg.delivery.as_str())
        .execute(pool)
        .await
        .map_err(|e| AppError::Internal(format!("failed to register notify: {e}")))?;

    Ok(())
}

/// The registrations for a space that have not expired.
pub async fn list_notify_registrations(
    pool: &sqlx::AnyPool,
    backend: DatabaseBackend,
    space_id: &str,
) -> Result<Vec<NotifyRegistration>, AppError> {
    let sql = adapt_sql(
        "SELECT id, space_id, service, endpoint, registered_by, expires_at, created_at, delivery FROM happyview_space_notify_registrations WHERE space_id = ? AND expires_at > ? ORDER BY created_at ASC",
        backend,
    );

    let rows = crate::db::query_as::<NotifyRow>(&sql)
        .bind(space_id)
        .bind(now_rfc3339())
        .fetch_all(pool)
        .await
        .map_err(|e| AppError::Internal(format!("failed to list notify registrations: {e}")))?;

    Ok(rows.into_iter().map(parse_notify_row).collect())
}

pub async fn delete_notify_registration(
    pool: &sqlx::AnyPool,
    backend: DatabaseBackend,
    id: &str,
) -> Result<bool, AppError> {
    let sql = adapt_sql(
        "DELETE FROM happyview_space_notify_registrations WHERE id = ?",
        backend,
    );

    let result = crate::db::query(&sql)
        .bind(id)
        .execute(pool)
        .await
        .map_err(|e| AppError::Internal(format!("failed to delete notify registration: {e}")))?;

    Ok(result.rows_affected() > 0)
}

type NotifyRow = (
    String,
    String,
    String,
    String,
    String,
    String,
    String,
    String,
);

fn parse_notify_row(r: NotifyRow) -> NotifyRegistration {
    NotifyRegistration {
        id: r.0,
        space_id: r.1,
        service: r.2,
        endpoint: r.3,
        registered_by: r.4,
        expires_at: r.5,
        created_at: r.6,
        delivery: NotifyDelivery::parse(&r.7),
    }
}

type RecordRow = (
    String,
    String,
    String,
    String,
    String,
    String,
    String,
    String,
);

fn parse_record_row(r: RecordRow) -> Result<SpaceRecord, AppError> {
    let record: serde_json::Value = serde_json::from_str(&r.5)
        .map_err(|e| AppError::Internal(format!("invalid record JSON: {e}")))?;

    Ok(SpaceRecord {
        uri: r.0,
        space_id: r.1,
        author_did: r.2,
        collection: r.3,
        rkey: r.4,
        record,
        cid: r.6,
        indexed_at: r.7,
    })
}

/// A LIKE pattern matching a record that references `blob_cid` as a `$link`.
/// LIKE metacharacters in the caller-supplied CID are escaped, so `%` and `_`
/// match literally and can't be used to match another author's record.
fn blob_link_pattern(blob_cid: &str) -> String {
    format!("%\"$link\":\"{}\"%", crate::db::escape_like(blob_cid))
}

/// Find the author DID of any record in the space that contains a blob ref
/// with the given CID. The CID appears in serialised record JSON as the
/// `$link` value inside an ATProto blob ref object.
pub async fn find_blob_author_did(
    pool: &sqlx::AnyPool,
    backend: DatabaseBackend,
    space_id: &str,
    blob_cid: &str,
) -> Result<Option<String>, AppError> {
    let sql = adapt_sql(
        "SELECT author_did FROM happyview_space_records WHERE space_id = ? AND record LIKE ? ESCAPE '\\' LIMIT 1",
        backend,
    );
    let row = crate::db::query_as::<(String,)>(&sql)
        .bind(space_id)
        .bind(blob_link_pattern(blob_cid))
        .fetch_optional(pool)
        .await
        .map_err(|e| AppError::Internal(format!("failed to find blob author: {e}")))?;
    Ok(row.map(|(did,)| did))
}

/// Every author whose record in the space references `blob_cid`.
pub async fn find_blob_authors(
    pool: &sqlx::AnyPool,
    backend: DatabaseBackend,
    space_id: &str,
    blob_cid: &str,
) -> Result<Vec<String>, AppError> {
    let sql = adapt_sql(
        "SELECT DISTINCT author_did FROM happyview_space_records WHERE space_id = ? AND record LIKE ? ESCAPE '\\'",
        backend,
    );
    let rows: Vec<(String,)> = crate::db::query_as(&sql)
        .bind(space_id)
        .bind(blob_link_pattern(blob_cid))
        .fetch_all(pool)
        .await
        .map_err(|e| AppError::Internal(format!("failed to find blob authors: {e}")))?;
    Ok(rows.into_iter().map(|(did,)| did).collect())
}

// ---------------------------------------------------------------------------
// Space Repos
// ---------------------------------------------------------------------------

// ---------------------------------------------------------------------------
// Delegation token uses
// ---------------------------------------------------------------------------

/// Record a single-use token as used, returning `false` if it already was.
/// Delegation tokens are keyed by the issuing DID and client attestations by
/// the `client_id`, so the two cannot collide.
pub async fn consume_delegation_token(
    pool: &sqlx::AnyPool,
    backend: DatabaseBackend,
    issuer: &str,
    jti: &str,
    exp: u64,
) -> Result<bool, AppError> {
    let now = now_rfc3339();
    crate::db::query(&adapt_sql(
        "DELETE FROM happyview_space_delegation_uses WHERE expires_at < ?",
        backend,
    ))
    .bind(&now)
    .execute(pool)
    .await
    .map_err(|e| AppError::Internal(format!("failed to prune delegation token uses: {e}")))?;

    let expires_at = chrono::DateTime::from_timestamp(exp as i64, 0)
        .map(|dt| dt.to_rfc3339())
        .unwrap_or(now);
    let result = crate::db::query(&adapt_sql(
        "INSERT INTO happyview_space_delegation_uses (issuer, jti, expires_at) VALUES (?, ?, ?) ON CONFLICT (issuer, jti) DO NOTHING",
        backend,
    ))
    .bind(issuer)
    .bind(jti)
    .bind(&expires_at)
    .execute(pool)
    .await
    .map_err(|e| AppError::Internal(format!("failed to record delegation token use: {e}")))?;
    Ok(result.rows_affected() == 1)
}

// ---------------------------------------------------------------------------
// Space Invites
// ---------------------------------------------------------------------------

pub async fn create_invite(
    pool: &sqlx::AnyPool,
    backend: DatabaseBackend,
    invite: &SpaceInvite,
) -> Result<(), AppError> {
    let now = now_rfc3339();
    let sql = adapt_sql(
        "INSERT INTO happyview_space_invites (id, space_id, token_hash, created_by, can_read, can_write, read_self, max_uses, uses, expires_at, revoked, created_at) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
        backend,
    );

    crate::db::query(&sql)
        .bind(&invite.id)
        .bind(&invite.space_id)
        .bind(&invite.token_hash)
        .bind(&invite.created_by)
        .bind(invite.access.read as i32)
        .bind(invite.access.write as i32)
        .bind(invite.access.read_self as i32)
        .bind(invite.max_uses)
        .bind(invite.uses)
        .bind(&invite.expires_at)
        .bind(invite.revoked as i32)
        .bind(&now)
        .execute(pool)
        .await
        .map_err(|e| AppError::Internal(format!("failed to create invite: {e}")))?;

    Ok(())
}

pub async fn get_invite_by_token_hash(
    pool: &sqlx::AnyPool,
    backend: DatabaseBackend,
    token_hash: &str,
) -> Result<Option<SpaceInvite>, AppError> {
    let sql = adapt_sql(
        "SELECT id, space_id, token_hash, created_by, can_read, can_write, read_self, max_uses, uses, expires_at, revoked, created_at FROM happyview_space_invites WHERE token_hash = ?",
        backend,
    );

    let row: Option<InviteRow> = crate::db::query_as(&sql)
        .bind(token_hash)
        .fetch_optional(pool)
        .await
        .map_err(|e| AppError::Internal(format!("failed to get invite: {e}")))?;

    row.map(parse_invite_row).transpose()
}

/// What [`claim_invite`] came to.
#[derive(Debug, PartialEq, Eq)]
pub enum InviteClaim {
    Joined,
    /// Revoked, or every use already taken.
    Unavailable,
    AlreadyMember,
    /// The space takes no members (see [`lock_space_for_members`]).
    NoMembers,
}

/// Takes one use of an invite and adds its member, or does neither.
///
/// The use is taken by an `UPDATE` whose `WHERE` re-checks the limit, so two
/// accepts racing for an invite's last use cannot both get it: on Postgres the
/// second waits on the row lock and re-reads `uses`, and on SQLite
/// `BEGIN IMMEDIATE` serializes them. A member who is already in the space
/// gives the use back by rolling the transaction back.
pub async fn claim_invite(
    pool: &sqlx::AnyPool,
    backend: DatabaseBackend,
    invite_id: &str,
    member: &SpaceMember,
) -> Result<InviteClaim, AppError> {
    let take_use = adapt_sql(
        "UPDATE happyview_space_invites SET uses = uses + 1 \
         WHERE id = ? AND revoked = 0 AND (max_uses IS NULL OR uses < max_uses)",
        backend,
    );
    let insert_member = adapt_sql(
        "INSERT INTO happyview_space_members (id, space_id, member_did, can_read, can_write, read_self, is_delegation, granted_by, created_at) \
         VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?) \
         ON CONFLICT (space_id, member_did) DO NOTHING",
        backend,
    );
    crate::db::retry_on_busy(|| async {
        let mut tx = crate::db::begin_write(pool, backend).await?;
        // The space's row first, as a migration takes it, so the two cannot
        // deadlock.
        if !lock_space_for_members(&mut *tx, backend, &member.space_id).await? {
            return Ok(InviteClaim::NoMembers);
        }
        let taken = crate::db::query(&take_use)
            .bind(invite_id)
            .execute(&mut *tx)
            .await?;
        if taken.rows_affected() == 0 {
            return Ok(InviteClaim::Unavailable);
        }
        let inserted = crate::db::query(&insert_member)
            .bind(&member.id)
            .bind(&member.space_id)
            .bind(&member.did)
            .bind(member.access.read as i32)
            .bind(member.access.write as i32)
            .bind(member.access.read_self as i32)
            .bind(member.is_delegation as i32)
            .bind(&member.granted_by)
            .bind(&member.created_at)
            .execute(&mut *tx)
            .await?;
        if inserted.rows_affected() == 0 {
            return Ok(InviteClaim::AlreadyMember);
        }
        tx.commit().await?;
        Ok(InviteClaim::Joined)
    })
    .await
    .map_err(|e| AppError::Internal(format!("failed to accept invite: {e}")))
}

/// Revoke one of `space_id`'s invites. An id belonging to another space
/// matches nothing, so it reads as not found.
pub async fn revoke_invite(
    pool: &sqlx::AnyPool,
    backend: DatabaseBackend,
    space_id: &str,
    invite_id: &str,
) -> Result<bool, AppError> {
    let sql = adapt_sql(
        "UPDATE happyview_space_invites SET revoked = 1 WHERE id = ? AND space_id = ?",
        backend,
    );

    let result = crate::db::query(&sql)
        .bind(invite_id)
        .bind(space_id)
        .execute(pool)
        .await
        .map_err(|e| AppError::Internal(format!("failed to revoke invite: {e}")))?;

    Ok(result.rows_affected() > 0)
}

pub async fn list_invites(
    pool: &sqlx::AnyPool,
    backend: DatabaseBackend,
    space_id: &str,
) -> Result<Vec<SpaceInvite>, AppError> {
    let sql = adapt_sql(
        "SELECT id, space_id, token_hash, created_by, can_read, can_write, read_self, max_uses, uses, expires_at, revoked, created_at FROM happyview_space_invites WHERE space_id = ? ORDER BY created_at DESC",
        backend,
    );

    let rows: Vec<InviteRow> = crate::db::query_as(&sql)
        .bind(space_id)
        .fetch_all(pool)
        .await
        .map_err(|e| AppError::Internal(format!("failed to list invites: {e}")))?;

    rows.into_iter().map(parse_invite_row).collect()
}

type InviteRow = (
    String,
    String,
    String,
    String,
    i32,
    i32,
    i32,
    Option<i64>,
    i64,
    Option<String>,
    i32,
    String,
);

fn parse_invite_row(r: InviteRow) -> Result<SpaceInvite, AppError> {
    Ok(SpaceInvite {
        id: r.0,
        space_id: r.1,
        token_hash: r.2,
        created_by: r.3,
        access: MemberAccess {
            read: r.4 != 0,
            write: r.5 != 0,
            read_self: r.6 != 0,
        },
        max_uses: r.7,
        uses: r.8,
        expires_at: r.9,
        revoked: r.10 != 0,
        created_at: r.11,
    })
}

#[cfg(test)]
mod remote_host_tests {
    use super::*;
    use crate::spaces::host_mode::HostMode;

    /// Native and migrating repos are held on their author's PDS, and so,
    /// in part, is a polyfill one a migration left a copy of; another
    /// polyfill one isn't.
    #[tokio::test]
    async fn repos_on_remote_hosts_are_native_migrating_and_marked_ones() {
        for (pool, backend) in crate::test_support::test_pools().await {
            let n = uuid::Uuid::new_v4().simple().to_string();
            let space = Space {
                id: format!("sp-{n}"),
                did: format!("did:plc:{}", &n[..24]),
                authority_did: format!("did:plc:{}", &n[..24]),
                creator_did: format!("did:plc:{}", &n[..24]),
                type_nsid: "com.example.forum".into(),
                skey: n.clone(),
                display_name: None,
                description: None,
                read_policy: crate::spaces::types::Policy::MemberList,
                write_policy: crate::spaces::types::Policy::MemberList,
                app_access: crate::spaces::types::AppAccess::Open,
                config: Default::default(),
                revision: None,
                created_at: now_rfc3339(),
                updated_at: now_rfc3339(),
            };
            create_space(&pool, backend, &space).await.unwrap();
            let mut conn = pool.acquire().await.unwrap();
            for (author, mode) in [
                ("did:plc:anative", HostMode::Native),
                ("did:plc:bmigrating", HostMode::Migrating),
                ("did:plc:cpolyfill", HostMode::Polyfill),
                ("did:plc:dpolyfillcopy", HostMode::Polyfill),
            ] {
                let mut repo = get_or_create_repo_state(&mut conn, backend, &space.id, author)
                    .await
                    .unwrap();
                repo.host_mode = mode;
                update_repo_state(&mut *conn, backend, &repo).await.unwrap();
            }
            // A polyfill repo a migration left a copy of on its PDS.
            crate::db::query(&adapt_sql(
                "UPDATE happyview_space_repo_state SET remote_copy_at = ? \
                  WHERE space_id = ? AND author_did = ?",
                backend,
            ))
            .bind(now_rfc3339())
            .bind(&space.id)
            .bind("did:plc:dpolyfillcopy")
            .execute(&mut *conn)
            .await
            .unwrap();
            drop(conn);

            assert_eq!(
                list_repo_authors_on_remote_hosts(&pool, backend, &space.id)
                    .await
                    .unwrap(),
                vec![
                    "did:plc:anative",
                    "did:plc:bmigrating",
                    "did:plc:dpolyfillcopy"
                ],
                "{backend:?}"
            );
        }
    }
}

#[cfg(test)]
mod credential_jti_tests {
    use super::*;

    /// Revoked and in-force credentials are listed apart, and expired ones
    /// not at all.
    #[tokio::test]
    async fn unexpired_jtis_are_listed_by_whether_they_are_revoked() {
        for (pool, backend) in crate::test_support::test_pools().await {
            let n = uuid::Uuid::new_v4().simple().to_string();
            let space = Space {
                id: format!("sp-{n}"),
                did: format!("did:plc:{}", &n[..24]),
                authority_did: format!("did:plc:{}", &n[..24]),
                creator_did: format!("did:plc:{}", &n[..24]),
                type_nsid: "com.example.forum".into(),
                skey: n.clone(),
                display_name: None,
                description: None,
                read_policy: crate::spaces::types::Policy::MemberList,
                write_policy: crate::spaces::types::Policy::MemberList,
                app_access: crate::spaces::types::AppAccess::Open,
                config: Default::default(),
                revision: None,
                created_at: now_rfc3339(),
                updated_at: now_rfc3339(),
            };
            create_space(&pool, backend, &space).await.unwrap();
            let later = (chrono::Utc::now() + chrono::Duration::minutes(10)).to_rfc3339();
            let earlier = "2020-01-01T00:00:00+00:00".to_string();
            for (jti, expires_at, revoked) in [
                ("live", &later, false),
                ("revoked", &later, true),
                ("expired", &earlier, false),
                ("expired-revoked", &earlier, true),
            ] {
                crate::db::query(&adapt_sql(
                    "INSERT INTO happyview_space_credentials (id, space_id, issued_to, token_hash, jti, expires_at, created_at, revoked_at) VALUES (?, ?, 'did:plc:m', 'h', ?, ?, ?, ?)",
                    backend,
                ))
                .bind(format!("{n}-{jti}"))
                .bind(&space.id)
                .bind(jti)
                .bind(expires_at)
                .bind(now_rfc3339())
                .bind(revoked.then(now_rfc3339))
                .execute(&pool)
                .await
                .unwrap();
            }

            let list = |revoked| list_unexpired_credential_jtis(&pool, backend, &space.id, revoked);
            assert_eq!(list(false).await.unwrap(), vec!["live"], "{backend:?}");
            assert_eq!(list(true).await.unwrap(), vec!["revoked"], "{backend:?}");
        }
    }
}
