//! Hand-off rows: one per attempt to move a space to another PDS.

use zeroize::Zeroizing;

use crate::AppState;
use crate::db::{adapt_sql, now_rfc3339};
use crate::error::AppError;

/// Where an attempt has got to. Each step is done once it is recorded; resume
/// starts from the recorded step and reads the target's real state.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Step {
    /// Queued; nothing changed yet.
    Start,
    /// Published records withdrawn, the space handing off.
    Frozen,
    /// The account exists on the target.
    Account,
    /// The space exists on the target, under our managing app.
    Meta,
    /// The PLC operation is live and the space delegated.
    Switched,
    /// The account is active on the target.
    Active,
    /// Finished; the space is synced from its new host.
    Done,
}

impl Step {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Start => "start",
            Self::Frozen => "frozen",
            Self::Account => "account",
            Self::Meta => "meta",
            Self::Switched => "switched",
            Self::Active => "active",
            Self::Done => "done",
        }
    }

    pub fn parse(value: &str) -> Self {
        match value {
            "frozen" => Self::Frozen,
            "account" => Self::Account,
            "meta" => Self::Meta,
            "switched" => Self::Switched,
            "active" => Self::Active,
            "done" => Self::Done,
            _ => Self::Start,
        }
    }
}

pub const ACTIVE: &str = "active";
pub const COMPLETED: &str = "completed";
pub const FAILED: &str = "failed";
pub const CANCELLED: &str = "cancelled";
/// Being cancelled: the job stops at its next look, and a cancel that fails
/// part way is retried from here.
pub const CANCELLING: &str = "cancelling";

/// An attempt, without its secrets.
#[derive(Debug, Clone, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Handoff {
    pub id: String,
    pub space_id: String,
    pub did: String,
    pub target_pds: String,
    pub target_did: String,
    pub handle: String,
    pub step: String,
    pub state: String,
    pub plc_op_id: Option<String>,
    pub error: Option<String>,
    pub started_by: String,
    pub switched_at: Option<String>,
    pub watch_until: Option<String>,
    pub created_at: String,
    pub updated_at: String,
    /// `repoint` or `drop`: what the hand-off's operation does with the
    /// legacy `#atproto_space` and `#atproto_space_host` entries.
    pub legacy_entries: String,
}

type Row = (
    String,
    String,
    String,
    String,
    String,
    String,
    String,
    String,
    Option<String>,
    Option<String>,
    String,
    Option<String>,
    Option<String>,
    String,
    String,
    String,
);

const COLUMNS: &str = "id, space_id, did, target_pds, target_did, handle, step, state, plc_op_id, error, started_by, switched_at, watch_until, created_at, updated_at, legacy_entries";

fn from_row(r: Row) -> Handoff {
    Handoff {
        id: r.0,
        space_id: r.1,
        did: r.2,
        target_pds: r.3,
        target_did: r.4,
        handle: r.5,
        step: r.6,
        state: r.7,
        plc_op_id: r.8,
        error: r.9,
        started_by: r.10,
        switched_at: r.11,
        watch_until: r.12,
        created_at: r.13,
        updated_at: r.14,
        legacy_entries: r.15,
    }
}

fn db_err(what: &str) -> impl Fn(sqlx::Error) -> AppError + '_ {
    move |e| AppError::Internal(format!("failed to {what}: {e}"))
}

pub fn seal(state: &AppState, secret: &[u8]) -> Result<Vec<u8>, AppError> {
    let keyring = state.config.keyring().ok_or_else(|| {
        AppError::ServerMisconfigured("TOKEN_ENCRYPTION_KEY is required to hand off a space".into())
    })?;
    crate::plugin::encryption::encrypt(keyring.current(), secret)
        .map_err(|e| AppError::Internal(format!("failed to seal a hand-off secret: {e}")))
}

pub fn unseal(state: &AppState, sealed: &[u8]) -> Result<Zeroizing<String>, AppError> {
    let keyring = state.config.keyring().ok_or_else(|| {
        AppError::ServerMisconfigured("TOKEN_ENCRYPTION_KEY is required to hand off a space".into())
    })?;
    let bytes = Zeroizing::new(
        keyring
            .decrypt(sealed)
            .map_err(|e| AppError::Internal(format!("failed to unseal a hand-off secret: {e}")))?,
    );
    String::from_utf8(bytes.to_vec())
        .map(Zeroizing::new)
        .map_err(|_| AppError::Internal("a hand-off secret isn't text".into()))
}

/// What a new attempt starts with.
pub struct NewHandoff<'a> {
    pub space_id: &'a str,
    pub did: &'a str,
    pub target_pds: &'a str,
    pub target_did: &'a str,
    pub handle: &'a str,
    pub password: &'a str,
    pub email: Option<&'a str>,
    pub invite_code: Option<&'a str>,
    pub legacy_entries: &'a str,
    pub started_by: &'a str,
}

/// Insert an active attempt. Refused as a conflict while another attempt on
/// the space is active.
pub async fn insert(state: &AppState, new: &NewHandoff<'_>) -> Result<String, AppError> {
    let id = uuid::Uuid::new_v4().to_string();
    let now = now_rfc3339();
    let password_enc = seal(state, new.password.as_bytes())?;
    let email_enc = new.email.map(|e| seal(state, e.as_bytes())).transpose()?;
    let invite_code_enc = new
        .invite_code
        .filter(|c| !c.is_empty())
        .map(|c| seal(state, c.as_bytes()))
        .transpose()?;
    crate::db::query(&adapt_sql(
        "INSERT INTO happyview_space_handoffs (id, space_id, did, target_pds, target_did, handle, password_enc, email_enc, invite_code_enc, step, state, started_by, created_at, updated_at, legacy_entries) \
         VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
        state.db_backend,
    ))
    .bind(&id)
    .bind(new.space_id)
    .bind(new.did)
    .bind(new.target_pds)
    .bind(new.target_did)
    .bind(new.handle)
    .bind(password_enc)
    .bind(email_enc)
    .bind(invite_code_enc)
    .bind(Step::Start.as_str())
    .bind(ACTIVE)
    .bind(new.started_by)
    .bind(&now)
    .bind(&now)
    .bind(new.legacy_entries)
    .execute(&state.db)
    .await
    .map_err(|e| match e.as_database_error().map(|d| d.is_unique_violation()) {
        Some(true) => AppError::Conflict("this space is already being handed off".into()),
        _ => AppError::Internal(format!("failed to record a hand-off: {e}")),
    })?;
    Ok(id)
}

pub async fn get(state: &AppState, id: &str) -> Result<Option<Handoff>, AppError> {
    let row: Option<Row> = crate::db::query_as(&adapt_sql(
        &format!("SELECT {COLUMNS} FROM happyview_space_handoffs WHERE id = ?"),
        state.db_backend,
    ))
    .bind(id)
    .fetch_optional(&state.db)
    .await
    .map_err(db_err("read a hand-off"))?;
    Ok(row.map(from_row))
}

/// The newest attempt on `space_id`.
pub async fn latest(state: &AppState, space_id: &str) -> Result<Option<Handoff>, AppError> {
    let row: Option<Row> = crate::db::query_as(&adapt_sql(
        &format!(
            "SELECT {COLUMNS} FROM happyview_space_handoffs WHERE space_id = ? ORDER BY created_at DESC LIMIT 1"
        ),
        state.db_backend,
    ))
    .bind(space_id)
    .fetch_optional(&state.db)
    .await
    .map_err(db_err("read a hand-off"))?;
    Ok(row.map(from_row))
}

/// The account's password and email, unsealed.
pub async fn secrets(
    state: &AppState,
    id: &str,
) -> Result<(Zeroizing<String>, Option<Zeroizing<String>>), AppError> {
    let (password, email): (Vec<u8>, Option<Vec<u8>>) = crate::db::query_as(&adapt_sql(
        "SELECT password_enc, email_enc FROM happyview_space_handoffs WHERE id = ?",
        state.db_backend,
    ))
    .bind(id)
    .fetch_one(&state.db)
    .await
    .map_err(db_err("read a hand-off's secrets"))?;
    Ok((
        unseal(state, &password)?,
        email.map(|e| unseal(state, &e)).transpose()?,
    ))
}

/// The invite code the target asked for, unsealed, if one was given.
pub async fn invite_code(
    state: &AppState,
    id: &str,
) -> Result<Option<Zeroizing<String>>, AppError> {
    let (sealed,): (Option<Vec<u8>>,) = crate::db::query_as(&adapt_sql(
        "SELECT invite_code_enc FROM happyview_space_handoffs WHERE id = ?",
        state.db_backend,
    ))
    .bind(id)
    .fetch_one(&state.db)
    .await
    .map_err(db_err("read a hand-off's invite code"))?;
    sealed.map(|c| unseal(state, &c)).transpose()
}

/// The newest operation this instance published for `did`, if any.
pub async fn latest_published_op(state: &AppState, did: &str) -> Result<Option<String>, AppError> {
    let row: Option<(String,)> = crate::db::query_as(&adapt_sql(
        "SELECT id FROM happyview_space_plc_ops WHERE did = ? AND state = 'published' ORDER BY created_at DESC LIMIT 1",
        state.db_backend,
    ))
    .bind(did)
    .fetch_optional(&state.db)
    .await
    .map_err(db_err("read a published operation"))?;
    Ok(row.map(|(id,)| id))
}

/// Record that `id` reached `step`. Only an active attempt moves.
pub async fn set_step(state: &AppState, id: &str, step: Step) -> Result<(), AppError> {
    crate::db::query(&adapt_sql(
        "UPDATE happyview_space_handoffs SET step = ?, error = NULL, updated_at = ? WHERE id = ? AND state = ?",
        state.db_backend,
    ))
    .bind(step.as_str())
    .bind(now_rfc3339())
    .bind(id)
    .bind(ACTIVE)
    .execute(&state.db)
    .await
    .map_err(db_err("record a hand-off's step"))?;
    Ok(())
}

/// Record the last error of an active attempt, which stays active to retry.
pub async fn set_error(state: &AppState, id: &str, error: &str) -> Result<(), AppError> {
    crate::db::query(&adapt_sql(
        "UPDATE happyview_space_handoffs SET error = ?, updated_at = ? WHERE id = ? AND state = ?",
        state.db_backend,
    ))
    .bind(error)
    .bind(now_rfc3339())
    .bind(id)
    .bind(ACTIVE)
    .execute(&state.db)
    .await
    .map_err(db_err("record a hand-off's error"))?;
    Ok(())
}

/// Mark an active attempt as being cancelled. Answers whether it is now
/// (it may already have been).
pub async fn mark_cancelling(state: &AppState, id: &str) -> Result<bool, AppError> {
    let r = crate::db::query(&adapt_sql(
        "UPDATE happyview_space_handoffs SET state = ?, updated_at = ? WHERE id = ? AND state IN (?, ?)",
        state.db_backend,
    ))
    .bind(CANCELLING)
    .bind(now_rfc3339())
    .bind(id)
    .bind(ACTIVE)
    .bind(CANCELLING)
    .execute(&state.db)
    .await
    .map_err(db_err("mark a hand-off as cancelling"))?;
    Ok(r.rows_affected() == 1)
}

/// End an active (or cancelling) attempt as `outcome` (completed, failed or
/// cancelled).
pub async fn finish(
    state: &AppState,
    id: &str,
    outcome: &str,
    error: Option<&str>,
) -> Result<(), AppError> {
    crate::db::query(&adapt_sql(
        "UPDATE happyview_space_handoffs SET state = ?, error = ?, updated_at = ? WHERE id = ? AND state IN (?, ?)",
        state.db_backend,
    ))
    .bind(outcome)
    .bind(error)
    .bind(now_rfc3339())
    .bind(id)
    .bind(ACTIVE)
    .bind(CANCELLING)
    .execute(&state.db)
    .await
    .map_err(db_err("finish a hand-off"))?;
    Ok(())
}

pub async fn set_plc_op(state: &AppState, id: &str, op_id: &str) -> Result<(), AppError> {
    crate::db::query(&adapt_sql(
        "UPDATE happyview_space_handoffs SET plc_op_id = ?, updated_at = ? WHERE id = ?",
        state.db_backend,
    ))
    .bind(op_id)
    .bind(now_rfc3339())
    .bind(id)
    .execute(&state.db)
    .await
    .map_err(db_err("record a hand-off's operation"))?;
    Ok(())
}

/// The sealed sync credential and its key, as the syncer reader needs them.
pub struct SyncCredential {
    pub credential: Zeroizing<String>,
    pub key: p256::ecdsa::SigningKey,
    pub expires_at: Option<String>,
}

pub async fn store_sync_credential(
    state: &AppState,
    id: &str,
    credential: &str,
    key: &p256::ecdsa::SigningKey,
    expires_at: Option<&str>,
) -> Result<(), AppError> {
    let key_bytes = Zeroizing::new(key.to_bytes().to_vec());
    crate::db::query(&adapt_sql(
        "UPDATE happyview_space_handoffs SET sync_credential_enc = ?, sync_key_enc = ?, sync_expires_at = ?, sync_checked_at = ?, updated_at = ? WHERE id = ?",
        state.db_backend,
    ))
    .bind(seal(state, credential.as_bytes())?)
    .bind(seal(state, &key_bytes)?)
    .bind(expires_at)
    .bind(now_rfc3339())
    .bind(now_rfc3339())
    .bind(id)
    .execute(&state.db)
    .await
    .map_err(db_err("store a sync credential"))?;
    Ok(())
}

/// The sync credential of the completed hand-off of `space_id`, if it holds
/// one.
pub async fn sync_credential(
    state: &AppState,
    space_id: &str,
) -> Result<Option<SyncCredential>, AppError> {
    type Sealed = (Option<Vec<u8>>, Option<Vec<u8>>, Option<String>);
    let row: Option<Sealed> = crate::db::query_as(&adapt_sql(
        "SELECT sync_credential_enc, sync_key_enc, sync_expires_at FROM happyview_space_handoffs \
             WHERE space_id = ? AND state IN (?, ?) ORDER BY created_at DESC LIMIT 1",
        state.db_backend,
    ))
    .bind(space_id)
    .bind(COMPLETED)
    .bind(ACTIVE)
    .fetch_optional(&state.db)
    .await
    .map_err(db_err("read a sync credential"))?;
    let Some((Some(credential), Some(key), expires_at)) = row else {
        return Ok(None);
    };
    let credential = unseal(state, &credential)?;
    let keyring = state
        .config
        .keyring()
        .ok_or_else(|| AppError::ServerMisconfigured("TOKEN_ENCRYPTION_KEY is required".into()))?;
    let key_bytes = Zeroizing::new(
        keyring
            .decrypt(&key)
            .map_err(|e| AppError::Internal(format!("failed to unseal a sync key: {e}")))?,
    );
    let key = p256::ecdsa::SigningKey::from_slice(&key_bytes)
        .map_err(|e| AppError::Internal(format!("invalid sync key: {e}")))?;
    Ok(Some(SyncCredential {
        credential,
        key,
        expires_at,
    }))
}

/// Mark the switch: when the space became delegated, and how long the watcher
/// watches its DID closely.
pub async fn set_switched(
    state: &AppState,
    conn: &mut sqlx::AnyConnection,
    id: &str,
) -> Result<(), AppError> {
    let now = chrono::Utc::now();
    crate::db::query(&adapt_sql(
        "UPDATE happyview_space_handoffs SET step = ?, switched_at = ?, watch_until = ?, updated_at = ? WHERE id = ?",
        state.db_backend,
    ))
    .bind(Step::Switched.as_str())
    .bind(now.to_rfc3339())
    .bind((now + chrono::Duration::hours(72)).to_rfc3339())
    .bind(now.to_rfc3339())
    .bind(id)
    .execute(&mut *conn)
    .await
    .map_err(db_err("record a hand-off's switch"))?;
    Ok(())
}

/// Stop watching a space's DID, as an undelegate does before it signs.
pub async fn stop_watching(state: &AppState, space_id: &str) -> Result<(), AppError> {
    crate::db::query(&adapt_sql(
        "UPDATE happyview_space_handoffs SET watch_until = NULL, updated_at = ? WHERE space_id = ?",
        state.db_backend,
    ))
    .bind(now_rfc3339())
    .bind(space_id)
    .execute(&state.db)
    .await
    .map_err(db_err("stop watching a space"))?;
    Ok(())
}

/// The hand-offs whose space has switched and is still delegated: the
/// newest per space.
pub async fn switched(state: &AppState) -> Result<Vec<Handoff>, AppError> {
    let rows: Vec<Row> = crate::db::query_as(&adapt_sql(
        &format!(
            "SELECT {} FROM happyview_space_handoffs h {} \
             AND h.switched_at IS NOT NULL AND h.state IN (?, ?) \
             ORDER BY h.created_at",
            COLUMNS
                .split(", ")
                .map(|c| format!("h.{c}"))
                .collect::<Vec<_>>()
                .join(", "),
            crate::spaces::hosting::DELEGATED_JOIN
        ),
        state.db_backend,
    ))
    .bind(ACTIVE)
    .bind(COMPLETED)
    .fetch_all(&state.db)
    .await
    .map_err(db_err("list switched hand-offs"))?;
    let mut newest: std::collections::HashMap<String, Handoff> = Default::default();
    for h in rows.into_iter().map(from_row) {
        newest.insert(h.space_id.clone(), h);
    }
    Ok(newest.into_values().collect())
}

/// Where the syncer got to in the space's writer set, and when it last
/// looked.
pub async fn sync_cursor(
    state: &AppState,
    id: &str,
) -> Result<(Option<String>, Option<String>), AppError> {
    crate::db::query_as(&adapt_sql(
        "SELECT sync_space_rev, sync_checked_at FROM happyview_space_handoffs WHERE id = ?",
        state.db_backend,
    ))
    .bind(id)
    .fetch_one(&state.db)
    .await
    .map_err(db_err("read a sync cursor"))
}

pub async fn set_sync_cursor(
    state: &AppState,
    id: &str,
    space_rev: Option<&str>,
) -> Result<(), AppError> {
    crate::db::query(&adapt_sql(
        "UPDATE happyview_space_handoffs SET sync_space_rev = COALESCE(?, sync_space_rev), sync_checked_at = ? WHERE id = ?",
        state.db_backend,
    ))
    .bind(space_rev)
    .bind(now_rfc3339())
    .bind(id)
    .execute(&state.db)
    .await
    .map_err(db_err("store a sync cursor"))?;
    Ok(())
}

/// When the watcher last looked at the space's DID, and the head it saw.
pub async fn watched(
    state: &AppState,
    id: &str,
) -> Result<(Option<String>, Option<String>), AppError> {
    crate::db::query_as(&adapt_sql(
        "SELECT watched_at, watched_head FROM happyview_space_handoffs WHERE id = ?",
        state.db_backend,
    ))
    .bind(id)
    .fetch_one(&state.db)
    .await
    .map_err(db_err("read a watch"))
}

pub async fn set_watched(state: &AppState, id: &str, head: &str) -> Result<(), AppError> {
    crate::db::query(&adapt_sql(
        "UPDATE happyview_space_handoffs SET watched_at = ?, watched_head = ? WHERE id = ?",
        state.db_backend,
    ))
    .bind(now_rfc3339())
    .bind(head)
    .bind(id)
    .execute(&state.db)
    .await
    .map_err(db_err("record a watch"))?;
    Ok(())
}

/// The operation the hand-off submitted, as signed.
pub async fn submitted_operation(
    state: &AppState,
    op_id: &str,
) -> Result<Option<serde_json::Value>, AppError> {
    let row: Option<(String,)> = crate::db::query_as(&adapt_sql(
        "SELECT signed_op FROM happyview_space_plc_ops WHERE id = ?",
        state.db_backend,
    ))
    .bind(op_id)
    .fetch_optional(&state.db)
    .await
    .map_err(db_err("read a submitted operation"))?;
    Ok(row.and_then(|(op,)| serde_json::from_str(&op).ok()))
}

/// A space on a did:plc this instance created, moved with its DID.
pub const KIND_SPACE_DID: &str = "space_did";
/// A space on its creator's own DID, moved onto that creator's PDS.
pub const KIND_USER_AUTHORITY: &str = "user_authority";

/// Whether hand-off `id` moves a space on its creator's own DID; `None`
/// once the hand-off is gone, as it is when its space is deleted.
pub async fn is_user_move(state: &AppState, id: &str) -> Result<Option<bool>, AppError> {
    let row: Option<(String,)> = crate::db::query_as(&adapt_sql(
        "SELECT kind FROM happyview_space_handoffs WHERE id = ?",
        state.db_backend,
    ))
    .bind(id)
    .fetch_optional(&state.db)
    .await
    .map_err(db_err("read a hand-off's kind"))?;
    Ok(row.map(|(kind,)| kind == KIND_USER_AUTHORITY))
}

/// A hand-off as the admin status route shows it: the attempt, its kind,
/// and, for a creator's move, how far its import has got.
#[derive(Debug, Clone, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct HandoffView {
    #[serde(flatten)]
    pub handoff: Handoff,
    pub kind: String,
    #[serde(rename = "move")]
    pub user_move: Option<MoveProgress>,
}

#[derive(Debug, Clone, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MoveProgress {
    pub import_started_at: Option<String>,
    pub imported_at: Option<String>,
    /// Held for an admin: a repo was already at the move's address.
    pub held_at: Option<String>,
}

pub async fn view(state: &AppState, handoff: Handoff) -> Result<HandoffView, AppError> {
    let m = user_move(state, &handoff.id).await?;
    let user_move = (m.kind == KIND_USER_AUTHORITY).then_some(MoveProgress {
        import_started_at: m.import_started_at,
        imported_at: m.imported_at,
        held_at: m.held_at,
    });
    Ok(HandoffView {
        handoff,
        kind: m.kind,
        user_move,
    })
}

/// What a `user_authority` hand-off keeps beyond the common row.
#[derive(Debug, Clone)]
pub struct UserMove {
    pub kind: String,
    pub import_started_at: Option<String>,
    pub imported_at: Option<String>,
    pub held_at: Option<String>,
    pub api_client_id: Option<String>,
    pub dpop_key_id: Option<String>,
    /// The writers the import named, once it was sent.
    pub writers_sent: Option<std::collections::BTreeSet<String>>,
    /// The recorded writers couldn't be read: no copy is shown to be ours.
    pub writers_sent_unreadable: bool,
}

pub async fn user_move(state: &AppState, id: &str) -> Result<UserMove, AppError> {
    type Row = (
        String,
        Option<String>,
        Option<String>,
        Option<String>,
        Option<String>,
        Option<String>,
        Option<String>,
    );
    let (kind, import_started_at, imported_at, held_at, api_client_id, dpop_key_id, writers_sent): Row =
        crate::db::query_as(&adapt_sql(
            "SELECT kind, import_started_at, imported_at, held_at, api_client_id, dpop_key_id, writers_sent FROM happyview_space_handoffs WHERE id = ?",
            state.db_backend,
        ))
        .bind(id)
        .fetch_one(&state.db)
        .await
        .map_err(db_err("read a hand-off's kind"))?;
    let sent = writers_sent.as_deref().and_then(|w| {
        serde_json::from_str(w)
            .inspect_err(|e| tracing::warn!(handoff = %id, error = %e, "a move's recorded writers are unreadable"))
            .ok()
    });
    Ok(UserMove {
        kind,
        import_started_at,
        imported_at,
        held_at,
        api_client_id,
        dpop_key_id,
        writers_sent_unreadable: writers_sent.is_some() && sent.is_none(),
        writers_sent: sent,
    })
}

/// What a `user_authority` hand-off starts with.
pub struct NewUserMove<'a> {
    pub space_id: &'a str,
    pub did: &'a str,
    pub target_pds: &'a str,
    pub target_did: &'a str,
    pub api_client_id: &'a str,
    pub dpop_key_id: &'a str,
}

/// Insert an active `user_authority` hand-off. It holds no secrets of its
/// own: the move runs with the creator's app session.
pub async fn insert_user_move(state: &AppState, new: &NewUserMove<'_>) -> Result<String, AppError> {
    let id = uuid::Uuid::new_v4().to_string();
    let now = now_rfc3339();
    crate::db::query(&adapt_sql(
        "INSERT INTO happyview_space_handoffs (id, space_id, did, target_pds, target_did, handle, legacy_entries, password_enc, step, state, started_by, created_at, updated_at, kind, api_client_id, dpop_key_id) \
         VALUES (?, ?, ?, ?, ?, '', 'drop', ?, ?, ?, ?, ?, ?, ?, ?, ?)",
        state.db_backend,
    ))
    .bind(&id)
    .bind(new.space_id)
    .bind(new.did)
    .bind(new.target_pds)
    .bind(new.target_did)
    .bind(Vec::<u8>::new())
    .bind(Step::Start.as_str())
    .bind(ACTIVE)
    .bind(new.did)
    .bind(&now)
    .bind(&now)
    .bind(KIND_USER_AUTHORITY)
    .bind(new.api_client_id)
    .bind(new.dpop_key_id)
    .execute(&state.db)
    .await
    .map_err(|e| match e.as_database_error().map(|d| d.is_unique_violation()) {
        Some(true) => AppError::Conflict("this space is already being moved".into()),
        _ => AppError::Internal(format!("failed to record a move: {e}")),
    })?;
    Ok(id)
}

/// Record that the import is about to be sent (`started`) or has been
/// answered.
pub async fn mark_import(state: &AppState, id: &str, answered: bool) -> Result<(), AppError> {
    let column = if answered {
        "imported_at"
    } else {
        "import_started_at"
    };
    crate::db::query(&adapt_sql(
        &format!("UPDATE happyview_space_handoffs SET {column} = COALESCE({column}, ?), updated_at = ? WHERE id = ?"),
        state.db_backend,
    ))
    .bind(now_rfc3339())
    .bind(now_rfc3339())
    .bind(id)
    .execute(&state.db)
    .await
    .map_err(db_err("record an import"))?;
    Ok(())
}

/// Record the writers an import names, before it is sent.
pub async fn set_writers_sent(
    state: &AppState,
    id: &str,
    writers: &std::collections::BTreeSet<String>,
) -> Result<(), AppError> {
    let json = serde_json::to_string(writers)
        .map_err(|e| AppError::Internal(format!("failed to record an import's writers: {e}")))?;
    crate::db::query(&adapt_sql(
        "UPDATE happyview_space_handoffs SET writers_sent = ?, updated_at = ? WHERE id = ?",
        state.db_backend,
    ))
    .bind(json)
    .bind(now_rfc3339())
    .bind(id)
    .execute(&state.db)
    .await
    .map_err(db_err("record an import's writers"))?;
    Ok(())
}

/// Hold a move for an admin (`held`), or let it go on.
pub async fn set_held(
    state: &AppState,
    id: &str,
    held: bool,
    why: Option<&str>,
) -> Result<(), AppError> {
    crate::db::query(&adapt_sql(
        "UPDATE happyview_space_handoffs SET held_at = ?, error = COALESCE(?, error), updated_at = ? WHERE id = ?",
        state.db_backend,
    ))
    .bind(held.then(now_rfc3339))
    .bind(why)
    .bind(now_rfc3339())
    .bind(id)
    .execute(&state.db)
    .await
    .map_err(db_err("hold a move"))?;
    Ok(())
}
