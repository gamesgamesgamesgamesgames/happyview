use atrium_api::types::string::Did;
use atrium_common::store::Store;
use atrium_oauth::store::session::{Session, SessionStore};
use atrium_oauth::store::state::{InternalStateData, StateStore};
use sqlx::AnyPool;
use std::fmt;

use crate::db::{DatabaseBackend, adapt_sql};
use crate::plugin::encryption::{EncryptionError, Keyring, open, seal};

#[derive(Debug)]
pub enum StoreError {
    Sqlx(sqlx::Error),
    Json(serde_json::Error),
    Seal(EncryptionError),
}

impl fmt::Display for StoreError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            StoreError::Sqlx(e) => write!(f, "database error: {e}"),
            StoreError::Json(e) => write!(f, "json error: {e}"),
            StoreError::Seal(e) => write!(f, "encryption error: {e}"),
        }
    }
}

impl std::error::Error for StoreError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            StoreError::Sqlx(e) => Some(e),
            StoreError::Json(e) => Some(e),
            StoreError::Seal(e) => Some(e),
        }
    }
}

impl From<sqlx::Error> for StoreError {
    fn from(e: sqlx::Error) -> Self {
        StoreError::Sqlx(e)
    }
}

impl From<serde_json::Error> for StoreError {
    fn from(e: serde_json::Error) -> Self {
        StoreError::Json(e)
    }
}

// --- DbSessionStore ---

pub const SESSIONS_TABLE: &str = "happyview_oauth_sessions";

/// A stored session's JSON, for callers that read a field without restoring the
/// session. `None` when there's no row, or it won't open under this key, which
/// a caller treats the same way: nothing known, and the user signs in again.
pub async fn stored_session_json(
    pool: &AnyPool,
    backend: DatabaseBackend,
    table: &str,
    did: &str,
    keys: Option<&Keyring>,
) -> Result<Option<String>, sqlx::Error> {
    let row: Option<(String, i64)> = crate::db::query_as(&adapt_sql(
        &format!("SELECT session_data, CAST(encrypted AS BIGINT) FROM {table} WHERE did = ?"),
        backend,
    ))
    .bind(did)
    .fetch_optional(pool)
    .await?;
    Ok(row.and_then(|(data, encrypted)| open(keys, &data, encrypted != 0)))
}

/// Encrypt every plaintext session. Safe on every boot and from several
/// instances: a row is only updated if it's still plaintext with the value that
/// was read, so a refresh in between wins. A row that fails stays readable and
/// is retried at the next boot. Returns how many rows were sealed.
pub async fn seal_stored_sessions(
    pool: &AnyPool,
    backend: DatabaseBackend,
    key: &[u8; 32],
) -> Result<usize, sqlx::Error> {
    let mut sealed_rows = 0;
    for table in [
        SESSIONS_TABLE,
        crate::linked_repos::client::LINKED_SESSIONS_TABLE,
    ] {
        let rows: Vec<(String, String)> = crate::db::query_as(&adapt_sql(
            &format!("SELECT did, session_data FROM {table} WHERE encrypted = 0"),
            backend,
        ))
        .fetch_all(pool)
        .await?;
        let update = adapt_sql(
            &format!(
                "UPDATE {table} SET session_data = ?, encrypted = 1 \
                 WHERE did = ? AND encrypted = 0 AND session_data = ?"
            ),
            backend,
        );
        for (did, data) in rows {
            let Ok(sealed) = seal(Some(&Keyring::from(*key)), &data) else {
                continue;
            };
            let result = crate::db::query(&update)
                .bind(&sealed.value)
                .bind(&did)
                .bind(&data)
                .execute(pool)
                .await?;
            sealed_rows += result.rows_affected() as usize;
        }
    }
    Ok(sealed_rows)
}

#[derive(Clone)]
pub struct DbSessionStore {
    pool: AnyPool,
    backend: DatabaseBackend,
    table: &'static str,
    signing_kid: Option<String>,
    encryption_key: Option<Keyring>,
}

impl DbSessionStore {
    pub fn new(pool: AnyPool, backend: DatabaseBackend, keys: Option<Keyring>) -> Self {
        Self::new_with_table(pool, backend, SESSIONS_TABLE, keys)
    }

    /// `keys` is required rather than set by a builder method, so a store can't
    /// be built that silently writes plaintext.
    pub fn new_with_table(
        pool: AnyPool,
        backend: DatabaseBackend,
        table: &'static str,
        keys: Option<Keyring>,
    ) -> Self {
        Self {
            pool,
            backend,
            table,
            signing_kid: None,
            encryption_key: keys,
        }
    }

    pub fn with_signing_kid(mut self, kid: Option<String>) -> Self {
        self.signing_kid = kid;
        self
    }

    /// A stored session's JSON, with the stored value it came from for a
    /// later [`Self::compare_and_set_json`]. `None` when there's no row or it
    /// won't open under this store's key.
    pub async fn read_json(&self, did: &str) -> Result<Option<StoredJson>, StoreError> {
        let row: Option<(String, i64)> = crate::db::query_as(&adapt_sql(
            &format!(
                "SELECT session_data, CAST(encrypted AS BIGINT) FROM {} WHERE did = ?",
                self.table
            ),
            self.backend,
        ))
        .bind(did)
        .fetch_optional(&self.pool)
        .await?;
        Ok(row.and_then(|(stored, encrypted)| {
            open(self.encryption_key.as_ref(), &stored, encrypted != 0)
                .map(|json| StoredJson { stored, json })
        }))
    }

    /// Replace a session's JSON only if its row still holds `expected`, the
    /// stored value [`Self::read_json`] returned. Answers the new
    /// [`StoredJson`] when it was written, and `None` when the row changed or
    /// went away meanwhile.
    pub async fn compare_and_set_json(
        &self,
        did: &str,
        expected: &StoredJson,
        json: String,
    ) -> Result<Option<StoredJson>, StoreError> {
        let sealed = seal(self.encryption_key.as_ref(), &json).map_err(StoreError::Seal)?;
        let result = crate::db::query(&adapt_sql(
            &format!(
                "UPDATE {} SET session_data = ?, encrypted = ?, updated_at = datetime('now') \
                 WHERE did = ? AND session_data = ?",
                self.table
            ),
            self.backend,
        ))
        .bind(&sealed.value)
        .bind(sealed.encrypted)
        .bind(did)
        .bind(&expected.stored)
        .execute(&self.pool)
        .await?;
        Ok((result.rows_affected() == 1).then_some(StoredJson {
            stored: sealed.value,
            json,
        }))
    }
    /// Write a session's JSON whatever its row holds now.
    pub async fn set_json(&self, did: &str, json: &str) -> Result<(), StoreError> {
        let sealed = seal(self.encryption_key.as_ref(), json).map_err(StoreError::Seal)?;
        crate::db::query(&adapt_sql(
            &format!(
                "UPDATE {} SET session_data = ?, encrypted = ?, updated_at = datetime('now') \
                 WHERE did = ?",
                self.table
            ),
            self.backend,
        ))
        .bind(&sealed.value)
        .bind(sealed.encrypted)
        .bind(did)
        .execute(&self.pool)
        .await?;
        Ok(())
    }
}

/// A session's JSON and the value its row stores, sealed or not.
#[derive(Clone)]
pub struct StoredJson {
    stored: String,
    pub json: String,
}

impl StoredJson {
    /// Whether `other` was read from the same stored value.
    pub fn same_row(&self, other: &StoredJson) -> bool {
        self.stored == other.stored
    }
}

impl fmt::Debug for StoredJson {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("StoredJson(..)")
    }
}

tokio::task_local! {
    /// Set while a sign-in's code exchange stores its session. Holds the new
    /// session's JSON when the earlier session was kept instead.
    static NEW_AUTHORIZATION: std::sync::Mutex<Option<String>>;

    /// Set while a sign-in that only re-authenticates exchanges its code.
    /// Holds the session the exchange yields, as (DID, JSON), in memory only:
    /// the exchange reads it straight back to build its session object. The
    /// DID stays claimed once the session is deleted (JSON `None`).
    static DISCARD_SESSION: std::sync::Mutex<Option<(String, Option<String>)>>;

    /// Set while a sign-in's authorize runs. Holds the state key it stored.
    static STATE_KEY: std::sync::Mutex<Option<String>>;
}

/// Run a sign-in's authorize, answering what it gives and the state key it
/// stored. atrium stores the state in the same task, so each sign-in gets its
/// own key without waiting on any other.
pub async fn capturing_state_key<F: std::future::Future>(fut: F) -> (F::Output, Option<String>) {
    STATE_KEY
        .scope(std::sync::Mutex::new(None), async {
            let out = fut.await;
            let key = STATE_KEY.with(|key| key.lock().unwrap_or_else(|e| e.into_inner()).take());
            (out, key)
        })
        .await
}

/// Run a re-authentication's code exchange without storing the session it
/// yields. A reauth sign-in proves the user is present; it isn't a grant for
/// HappyView to keep. Storing it would replace the account's stored session,
/// which the write bridge, space sync and lexicon publishing act through,
/// with this narrower one.
///
/// Inside the scope, `set` never writes the table: it keeps the session in
/// the scope's memory and claims its DID. For that DID, `get` reads the held
/// session back and `del` clears it, so the table row of the DID being
/// re-authenticated is never read, written or deleted. Any other DID falls
/// through to the table as usual, and `clear` isn't intercepted (atrium's
/// exchange never calls it). The held session is gone when the scope ends.
/// atrium writes the session and reads it straight back in the same task,
/// so the scope covers both.
pub async fn without_storing_session<F: std::future::Future>(fut: F) -> F::Output {
    DISCARD_SESSION
        .scope(std::sync::Mutex::new(None), fut)
        .await
}

/// The session a [`without_storing_session`] scope holds for `did`, when
/// the scope has claimed that DID: `Some(None)` once it was deleted. `None`
/// outside a scope, or for a DID the scope hasn't claimed.
fn discarded_session(did: &str) -> Option<Option<String>> {
    DISCARD_SESSION
        .try_with(|held| {
            held.lock()
                .unwrap_or_else(|e| e.into_inner())
                .as_ref()
                .filter(|(held_did, _)| held_did == did)
                .map(|(_, json)| json.clone())
        })
        .ok()
        .flatten()
}

/// Run a sign-in's code exchange, keeping the account's stored session when
/// the new one only narrows it ([`narrows`]). Answers the new session's JSON
/// when the stored one was kept, for the caller to store after all if the
/// kept one turns out unusable.
///
/// HappyView keeps one session per account, which its native-space sync and
/// write bridge use. A later sign-in asking for less, such as the dashboard's
/// `atproto`-only one, would otherwise take away the space access the earlier
/// one was granted. A refresh never runs in here: its tokens replace the old
/// ones whatever their scope, or the session would keep a spent refresh token.
pub async fn keep_wider_session<F: std::future::Future>(fut: F) -> (F::Output, Option<String>) {
    NEW_AUTHORIZATION
        .scope(std::sync::Mutex::new(None), async {
            let out = fut.await;
            let kept = NEW_AUTHORIZATION
                .with(|kept| kept.lock().unwrap_or_else(|e| e.into_inner()).take());
            (out, kept)
        })
        .await
}

/// A stored session's issuer, audience (its PDS) and granted scopes.
fn grant_of(json: &str) -> Option<(String, String, std::collections::BTreeSet<String>)> {
    let v: serde_json::Value = serde_json::from_str(json).ok()?;
    let token_set = v.get("token_set")?;
    let text = |k: &str| {
        token_set
            .get(k)
            .and_then(|v| v.as_str())
            .unwrap_or_default()
            .trim_end_matches('/')
            .to_string()
    };
    let scopes = token_set
        .get("scope")
        .and_then(|s| s.as_str())
        .unwrap_or_default()
        .split_whitespace()
        .map(str::to_string)
        .collect();
    Some((text("iss"), text("aud"), scopes))
}

/// Whether a sign-in's session `new` only narrows the stored `old`: the same
/// issuer and PDS, every scope it grants already granted, and some `space`
/// scope dropped. Anything else (a new scope, another space scope in place of
/// one, another issuer or PDS) is a different grant, and replaces the old.
pub(crate) fn narrows(old: &str, new: &str) -> bool {
    let (Some((old_iss, old_aud, old_scopes)), Some((new_iss, new_aud, new_scopes))) =
        (grant_of(old), grant_of(new))
    else {
        return false;
    };
    old_iss == new_iss
        && old_aud == new_aud
        && new_scopes.is_subset(&old_scopes)
        && old_scopes
            .iter()
            .any(|s| happyview_scopes::is_space_scope(s) && !new_scopes.contains(s))
}

impl Store<Did, Session> for DbSessionStore {
    type Error = StoreError;

    async fn get(&self, key: &Did) -> Result<Option<Session>, Self::Error> {
        if let Some(held) = discarded_session(key.as_ref()) {
            return Ok(held.map(|json| serde_json::from_str(&json)).transpose()?);
        }
        let data = stored_session_json(
            &self.pool,
            self.backend,
            self.table,
            key.as_ref(),
            self.encryption_key.as_ref(),
        )
        .await?;
        Ok(data.map(|data| serde_json::from_str(&data)).transpose()?)
    }

    async fn set(&self, key: Did, value: Session) -> Result<(), Self::Error> {
        let json = serde_json::to_string(&value)?;
        if DISCARD_SESSION
            .try_with(|held| {
                *held.lock().unwrap_or_else(|e| e.into_inner()) =
                    Some((key.as_ref().to_string(), Some(json.clone())));
            })
            .is_ok()
        {
            return Ok(());
        }
        if self.table == SESSIONS_TABLE
            && NEW_AUTHORIZATION.try_with(|_| ()).is_ok()
            && let Some(old) = self.read_json(key.as_ref()).await?
            && narrows(&old.json, &json)
        {
            tracing::info!(
                did = %key.as_ref(),
                "kept the stored session: the new sign-in only grants fewer space scopes"
            );
            NEW_AUTHORIZATION.with(|kept| {
                *kept.lock().unwrap_or_else(|e| e.into_inner()) = Some(json);
            });
            return Ok(());
        }
        let sealed = seal(self.encryption_key.as_ref(), &json).map_err(StoreError::Seal)?;
        // `updated_at` is TEXT, and `adapt_sql` turns `datetime('now')` into
        // Postgres's `NOW()`, whose assignment cast stores a space-separated
        // `+00` form — so the column holds one shape on SQLite and another on
        // Postgres, and neither is the `+00:00` RFC 3339 every other time
        // column here carries. Nothing compares or orders it, so that costs
        // nothing; anything that starts to must bind `now_rfc3339()` here
        // first, since the two shapes do not sort against each other and a
        // SQL clock cannot be compared against TEXT on Postgres at all.
        crate::db::query(&adapt_sql(
            &format!(
                "INSERT INTO {} (did, session_data, encrypted, signing_kid, updated_at) \
                 VALUES (?, ?, ?, ?, datetime('now')) \
                 ON CONFLICT (did) DO UPDATE SET session_data = EXCLUDED.session_data, \
                 encrypted = EXCLUDED.encrypted, updated_at = datetime('now')",
                self.table
            ),
            self.backend,
        ))
        .bind(key.as_ref())
        .bind(&sealed.value)
        .bind(sealed.encrypted)
        .bind(self.signing_kid.as_deref())
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    async fn del(&self, key: &Did) -> Result<(), Self::Error> {
        let claimed = DISCARD_SESSION
            .try_with(|held| {
                let mut held = held.lock().unwrap_or_else(|e| e.into_inner());
                match held.as_mut() {
                    Some((did, json)) if did == key.as_ref() => {
                        *json = None;
                        true
                    }
                    _ => false,
                }
            })
            .unwrap_or(false);
        if claimed {
            return Ok(());
        }
        crate::db::query(&adapt_sql(
            &format!("DELETE FROM {} WHERE did = ?", self.table),
            self.backend,
        ))
        .bind(key.as_ref())
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    async fn clear(&self) -> Result<(), Self::Error> {
        crate::db::query(&format!("DELETE FROM {}", self.table))
            .execute(&self.pool)
            .await?;
        Ok(())
    }
}

impl SessionStore for DbSessionStore {}

pub async fn lookup_signing_kid(
    pool: &AnyPool,
    backend: DatabaseBackend,
    table: &str,
    did: &str,
) -> Result<Option<String>, StoreError> {
    let row: Option<(Option<String>,)> = crate::db::query_as(&adapt_sql(
        &format!("SELECT signing_kid FROM {table} WHERE did = ?"),
        backend,
    ))
    .bind(did)
    .fetch_optional(pool)
    .await?;

    Ok(row.and_then(|(kid,)| kid))
}

pub async fn stamp_signing_kid_if_unset(
    pool: &AnyPool,
    backend: DatabaseBackend,
    table: &'static str,
    id_column: &'static str,
    id: &str,
    kid: &str,
) -> Result<(), StoreError> {
    crate::db::query(&adapt_sql(
        &format!(
            "UPDATE {table} SET signing_kid = ? WHERE {id_column} = ? AND signing_kid IS NULL"
        ),
        backend,
    ))
    .bind(kid)
    .bind(id)
    .execute(pool)
    .await?;
    Ok(())
}

/// Unconditionally overwrite `signing_kid` for a session row — the opposite
/// of [`stamp_signing_kid_if_unset`], which only ever fills a `NULL`.
pub async fn repin_signing_kid(
    pool: &AnyPool,
    backend: DatabaseBackend,
    table: &'static str,
    id_column: &'static str,
    id: &str,
    kid: Option<&str>,
) -> Result<(), StoreError> {
    crate::db::query(&adapt_sql(
        &format!("UPDATE {table} SET signing_kid = ? WHERE {id_column} = ?"),
        backend,
    ))
    .bind(kid)
    .bind(id)
    .execute(pool)
    .await?;
    Ok(())
}

// --- DbStateStore ---

#[derive(Clone)]
pub struct DbStateStore {
    pool: AnyPool,
    backend: DatabaseBackend,
    encryption_key: Option<Keyring>,
}

impl DbStateStore {
    pub fn new(pool: AnyPool, backend: DatabaseBackend, keys: Option<Keyring>) -> Self {
        Self {
            pool,
            backend,
            encryption_key: keys,
        }
    }
}

impl Store<String, InternalStateData> for DbStateStore {
    type Error = StoreError;

    async fn get(&self, key: &String) -> Result<Option<InternalStateData>, Self::Error> {
        let row: Option<(String, i64)> = crate::db::query_as(&adapt_sql(
            "SELECT state_data, CAST(encrypted AS BIGINT) FROM happyview_oauth_state WHERE state_key = ?",
            self.backend,
        ))
        .bind(key)
        .fetch_optional(&self.pool)
        .await?;

        // State that won't open reads as no state, and the sign-in restarts.
        let data = row.and_then(|(data, encrypted)| {
            open(self.encryption_key.as_ref(), &data, encrypted != 0)
        });
        Ok(data.map(|data| serde_json::from_str(&data)).transpose()?)
    }

    async fn set(&self, key: String, value: InternalStateData) -> Result<(), Self::Error> {
        let json = serde_json::to_string(&value)?;
        let sealed = seal(self.encryption_key.as_ref(), &json).map_err(StoreError::Seal)?;
        crate::db::query(&adapt_sql(
            "INSERT INTO happyview_oauth_state (state_key, state_data, encrypted) VALUES (?, ?, ?)
             ON CONFLICT (state_key) DO UPDATE SET state_data = EXCLUDED.state_data, \
             encrypted = EXCLUDED.encrypted",
            self.backend,
        ))
        .bind(&key)
        .bind(&sealed.value)
        .bind(sealed.encrypted)
        .execute(&self.pool)
        .await?;
        let _ = STATE_KEY.try_with(|slot| {
            *slot.lock().unwrap_or_else(|e| e.into_inner()) = Some(key);
        });
        Ok(())
    }

    async fn del(&self, key: &String) -> Result<(), Self::Error> {
        crate::db::query(&adapt_sql(
            "DELETE FROM happyview_oauth_state WHERE state_key = ?",
            self.backend,
        ))
        .bind(key)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    async fn clear(&self) -> Result<(), Self::Error> {
        crate::db::query("DELETE FROM happyview_oauth_state")
            .execute(&self.pool)
            .await?;
        Ok(())
    }
}

impl StateStore for DbStateStore {}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use atrium_oauth::TokenSet;

    async fn sessions_pool() -> AnyPool {
        let pool = crate::test_support::memory_pool().await;
        crate::db::query(
            "CREATE TABLE happyview_oauth_sessions (
                did TEXT PRIMARY KEY,
                session_data TEXT NOT NULL,
                encrypted INTEGER NOT NULL DEFAULT 0,
                signing_kid TEXT,
                updated_at TEXT
            )",
        )
        .execute(&pool)
        .await
        .unwrap();
        pool
    }

    const KEY: [u8; 32] = [2; 32];

    async fn raw_row(pool: &AnyPool, did: &str) -> (String, i64) {
        crate::db::query_as(
            "SELECT session_data, CAST(encrypted AS BIGINT) FROM happyview_oauth_sessions WHERE did = ?",
        )
        .bind(did)
        .fetch_one(pool)
        .await
        .unwrap()
    }

    #[tokio::test]
    async fn a_session_is_sealed_on_write_and_opened_on_read() {
        let pool = sessions_pool().await;
        let did = Did::new("did:plc:sealed".to_string()).unwrap();
        let store = DbSessionStore::new(pool.clone(), DatabaseBackend::Sqlite, Some(KEY.into()));

        store
            .set(did.clone(), sample_session("tok-secret"))
            .await
            .unwrap();

        let (stored, encrypted) = raw_row(&pool, did.as_ref()).await;
        assert_eq!(encrypted, 1);
        assert!(!stored.contains("tok-secret"));
        let session = store.get(&did).await.unwrap().expect("the session opens");
        assert_eq!(session.token_set.access_token, "tok-secret");
    }

    /// A reauth sign-in's exchange leaves the account's stored session exactly
    /// as it was. (That its pin is left alone is the callback's to show: see
    /// `a_reauth_sign_in_leaves_the_sessions_pin_alone` in auth::routes.)
    #[tokio::test]
    async fn a_reauth_exchange_leaves_the_stored_session_alone() {
        let pool = sessions_pool().await;
        let did = Did::new("did:plc:admin".to_string()).unwrap();
        let store = DbSessionStore::new(pool.clone(), DatabaseBackend::Sqlite, Some(KEY.into()));
        store
            .set(did.clone(), sample_session("tok-wide"))
            .await
            .unwrap();
        let before = raw_row(&pool, did.as_ref()).await;

        let narrower = DbSessionStore::new(pool.clone(), DatabaseBackend::Sqlite, Some(KEY.into()));
        super::without_storing_session(narrower.set(did.clone(), sample_session("tok-reauth")))
            .await
            .unwrap();

        assert_eq!(raw_row(&pool, did.as_ref()).await, before);
        assert_eq!(
            store
                .get(&did)
                .await
                .unwrap()
                .unwrap()
                .token_set
                .access_token,
            "tok-wide"
        );
        // Outside a reauth, the same write replaces it as before.
        narrower
            .set(did.clone(), sample_session("tok-new"))
            .await
            .unwrap();
        assert_eq!(
            store
                .get(&did)
                .await
                .unwrap()
                .unwrap()
                .token_set
                .access_token,
            "tok-new"
        );
    }

    /// An account with no stored session can still re-authenticate: the
    /// exchange reads back the session it just yielded, from memory, and
    /// nothing reaches the table.
    #[tokio::test]
    async fn a_reauth_exchange_reads_its_own_session_back_and_stores_none() {
        let pool = sessions_pool().await;
        let did = Did::new("did:plc:newcomer".to_string()).unwrap();
        let store = DbSessionStore::new(pool.clone(), DatabaseBackend::Sqlite, Some(KEY.into()));
        let read_back = super::without_storing_session(async {
            store
                .set(did.clone(), sample_session("tok-reauth"))
                .await
                .unwrap();
            let other = Did::new("did:plc:someoneelse".to_string()).unwrap();
            assert!(store.get(&other).await.unwrap().is_none());
            store.get(&did).await.unwrap()
        })
        .await;
        assert_eq!(read_back.unwrap().token_set.access_token, "tok-reauth");
        let (rows,): (i64,) = crate::db::query_as("SELECT COUNT(*) FROM happyview_oauth_sessions")
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(rows, 0);
        assert!(store.get(&did).await.unwrap().is_none());

        // Inside a scope, another DID is read and deleted in the table as
        // usual, and deleting the claimed DID's session never reaches its row.
        let other = Did::new("did:plc:other".to_string()).unwrap();
        store
            .set(other.clone(), sample_session("tok-other"))
            .await
            .unwrap();
        store
            .set(did.clone(), sample_session("tok-stored"))
            .await
            .unwrap();
        super::without_storing_session(async {
            store
                .set(did.clone(), sample_session("tok-reauth"))
                .await
                .unwrap();
            assert_eq!(
                store
                    .get(&other)
                    .await
                    .unwrap()
                    .unwrap()
                    .token_set
                    .access_token,
                "tok-other"
            );
            store.del(&did).await.unwrap();
            assert!(store.get(&did).await.unwrap().is_none());
            store.del(&other).await.unwrap();
        })
        .await;
        assert!(store.get(&other).await.unwrap().is_none());
        assert_eq!(
            store
                .get(&did)
                .await
                .unwrap()
                .unwrap()
                .token_set
                .access_token,
            "tok-stored"
        );
    }

    /// A refresh after sealing rewrites the row under the same flag, and a row
    /// from before sealing is still read.
    #[tokio::test]
    async fn a_plaintext_row_stays_readable_and_a_rewrite_seals_it() {
        let pool = sessions_pool().await;
        let did = Did::new("did:plc:plain".to_string()).unwrap();
        DbSessionStore::new(pool.clone(), DatabaseBackend::Sqlite, None)
            .set(did.clone(), sample_session("tok-old"))
            .await
            .unwrap();

        let store = DbSessionStore::new(pool.clone(), DatabaseBackend::Sqlite, Some(KEY.into()));
        assert_eq!(
            store
                .get(&did)
                .await
                .unwrap()
                .unwrap()
                .token_set
                .access_token,
            "tok-old"
        );

        store
            .set(did.clone(), sample_session("tok-new"))
            .await
            .unwrap();
        assert_eq!(raw_row(&pool, did.as_ref()).await.1, 1);
    }

    /// Nothing can recover a session this key won't open, but signing in again
    /// replaces it, so it reads as no session rather than as an error.
    #[tokio::test]
    async fn a_session_another_key_sealed_reads_as_none_and_stays_stored() {
        let pool = sessions_pool().await;
        let did = Did::new("did:plc:other".to_string()).unwrap();
        DbSessionStore::new(pool.clone(), DatabaseBackend::Sqlite, Some(KEY.into()))
            .set(did.clone(), sample_session("tok"))
            .await
            .unwrap();
        let before = raw_row(&pool, did.as_ref()).await;

        for key in [Some(Keyring::from([3u8; 32])), None] {
            let store = DbSessionStore::new(pool.clone(), DatabaseBackend::Sqlite, key);
            assert!(store.get(&did).await.unwrap().is_none());
        }
        assert_eq!(raw_row(&pool, did.as_ref()).await, before);
    }

    #[tokio::test]
    async fn boot_seals_both_session_tables_once() {
        let pool = crate::test_support::migrated_memory_pool().await;
        for table in [
            SESSIONS_TABLE,
            crate::linked_repos::client::LINKED_SESSIONS_TABLE,
        ] {
            crate::db::query(&format!(
                "INSERT INTO {table} (did, session_data, updated_at) VALUES ('did:plc:a', '{{\"t\":1}}', 'now')"
            ))
            .execute(&pool)
            .await
            .unwrap();
        }

        let sealed = seal_stored_sessions(&pool, DatabaseBackend::Sqlite, &KEY)
            .await
            .unwrap();
        assert_eq!(sealed, 2);
        assert_eq!(
            seal_stored_sessions(&pool, DatabaseBackend::Sqlite, &KEY)
                .await
                .unwrap(),
            0
        );

        for table in [
            SESSIONS_TABLE,
            crate::linked_repos::client::LINKED_SESSIONS_TABLE,
        ] {
            let json = stored_session_json(
                &pool,
                DatabaseBackend::Sqlite,
                table,
                "did:plc:a",
                Some(&KEY.into()),
            )
            .await
            .unwrap();
            assert_eq!(json.as_deref(), Some("{\"t\":1}"));
        }
    }

    pub(crate) fn sample_state() -> InternalStateData {
        let key = crate::oauth::client_keys::generate_client_key("test-owner").unwrap();
        InternalStateData {
            iss: "https://issuer.example".to_string(),
            dpop_key: crate::oauth::client_keys::to_atrium_jwk(&key).unwrap().key,
            verifier: "pkce-verifier".to_string(),
            app_state: None,
        }
    }

    async fn raw_state(pool: &AnyPool) -> (String, i64) {
        crate::db::query_as(
            "SELECT state_data, CAST(encrypted AS BIGINT) FROM happyview_oauth_state WHERE state_key = 'k'",
        )
        .fetch_one(pool)
        .await
        .unwrap()
    }

    #[tokio::test]
    async fn sign_in_state_is_sealed_and_opens_for_the_callback() {
        let pool = crate::test_support::migrated_memory_pool().await;
        let store = DbStateStore::new(pool.clone(), DatabaseBackend::Sqlite, Some(KEY.into()));

        store.set("k".to_string(), sample_state()).await.unwrap();

        let (stored, encrypted) = raw_state(&pool).await;
        assert_eq!(encrypted, 1);
        assert!(!stored.contains("pkce-verifier"));
        let state = store
            .get(&"k".to_string())
            .await
            .unwrap()
            .expect("state opens");
        assert_eq!(state.verifier, "pkce-verifier");
    }

    /// A sign-in in flight across an upgrade wrote plaintext, and its callback
    /// still has to work on the new version.
    #[tokio::test]
    async fn sign_in_state_from_before_sealing_is_still_read() {
        let pool = crate::test_support::migrated_memory_pool().await;
        DbStateStore::new(pool.clone(), DatabaseBackend::Sqlite, None)
            .set("k".to_string(), sample_state())
            .await
            .unwrap();

        let store = state_store_with_key(&pool);
        assert_eq!(
            store.get(&"k".to_string()).await.unwrap().unwrap().verifier,
            "pkce-verifier"
        );
    }

    /// State that won't open restarts the sign-in, as expired state does.
    #[tokio::test]
    async fn sign_in_state_another_key_sealed_reads_as_none() {
        let pool = crate::test_support::migrated_memory_pool().await;
        DbStateStore::new(
            pool.clone(),
            DatabaseBackend::Sqlite,
            Some(Keyring::from([3u8; 32])),
        )
        .set("k".to_string(), sample_state())
        .await
        .unwrap();

        let store = state_store_with_key(&pool);
        assert!(store.get(&"k".to_string()).await.unwrap().is_none());
    }

    fn state_store_with_key(pool: &AnyPool) -> DbStateStore {
        DbStateStore::new(pool.clone(), DatabaseBackend::Sqlite, Some(KEY.into()))
    }

    pub(crate) fn sample_session(access_token: &str) -> Session {
        let key = crate::oauth::client_keys::generate_client_key("test-owner").unwrap();
        let dpop_key = crate::oauth::client_keys::to_atrium_jwk(&key).unwrap().key;
        let token_set: TokenSet = serde_json::from_value(serde_json::json!({
            "iss": "https://issuer.example",
            "sub": "did:plc:abc123test",
            "aud": "https://aud.example",
            "scope": null,
            "refresh_token": null,
            "access_token": access_token,
            "token_type": "DPoP",
            "expires_at": null,
        }))
        .unwrap();
        Session {
            dpop_key,
            token_set,
        }
    }

    fn session_with_scope(access_token: &str, scope: &str) -> Session {
        let mut session = sample_session(access_token);
        let mut token_set = serde_json::to_value(&session.token_set).unwrap();
        token_set["scope"] = scope.into();
        session.token_set = serde_json::from_value(token_set).unwrap();
        session
    }

    async fn stored_access_token(store: &DbSessionStore, did: &Did) -> String {
        store
            .get(did)
            .await
            .unwrap()
            .unwrap()
            .token_set
            .access_token
    }

    const SPACES: &str = "atproto space:com.example.forum?collection=com.example.forum.post";

    fn unique_did() -> Did {
        Did::new(format!(
            "did:plc:{}",
            &uuid::Uuid::new_v4().simple().to_string()[..24]
        ))
        .unwrap()
    }

    /// Sign in with `scope` over a stored `SPACES` session, and answer whether
    /// the stored one was kept, and the access token stored after.
    async fn sign_in_over_spaces(
        pool: &AnyPool,
        backend: DatabaseBackend,
        new: Session,
    ) -> (bool, String) {
        let did = unique_did();
        let store = DbSessionStore::new(pool.clone(), backend, Some(KEY.into()));
        store
            .set(did.clone(), session_with_scope("old", SPACES))
            .await
            .unwrap();
        let ((), kept) = keep_wider_session(async {
            store.set(did.clone(), new).await.unwrap();
        })
        .await;
        (kept.is_some(), stored_access_token(&store, &did).await)
    }

    /// A sign-in that only drops space scopes keeps the stored session, and
    /// hands back its own for the caller.
    #[tokio::test]
    async fn a_narrower_sign_in_keeps_the_space_scoped_session() {
        for (pool, backend) in crate::test_support::test_pools().await {
            let (kept, token) =
                sign_in_over_spaces(&pool, backend, session_with_scope("new", "atproto")).await;
            assert!(kept, "{backend:?}");
            assert_eq!(token, "old");
        }
    }

    /// Any other sign-in replaces it: one granting more, one granting another
    /// scope beside fewer space scopes, another space scope in place of one,
    /// or one from another issuer.
    #[tokio::test]
    async fn a_sign_in_that_is_not_only_narrower_replaces_the_session() {
        for (pool, backend) in crate::test_support::test_pools().await {
            for scope in [
                &format!("{SPACES} space:com.example.chat?collection=*"),
                "atproto repo:com.example.post",
                "atproto space:com.example.chat?collection=*",
            ] {
                let (kept, token) =
                    sign_in_over_spaces(&pool, backend, session_with_scope("new", scope)).await;
                assert!(!kept, "{scope} on {backend:?}");
                assert_eq!(token, "new", "{scope} on {backend:?}");
            }
            let mut other_issuer = session_with_scope("new", "atproto");
            let mut token_set = serde_json::to_value(&other_issuer.token_set).unwrap();
            token_set["iss"] = "https://other-issuer.example".into();
            other_issuer.token_set = serde_json::from_value(token_set).unwrap();
            let (kept, token) = sign_in_over_spaces(&pool, backend, other_issuer).await;
            assert!(!kept, "{backend:?}");
            assert_eq!(token, "new");
        }
    }

    /// A refresh runs outside a sign-in, and its tokens replace the stored
    /// ones whatever their scope.
    #[tokio::test]
    async fn a_refresh_replaces_the_session_whatever_its_scope() {
        for (pool, backend) in crate::test_support::test_pools().await {
            let did = unique_did();
            let store = DbSessionStore::new(pool.clone(), backend, Some(KEY.into()));
            store
                .set(did.clone(), session_with_scope("wide", SPACES))
                .await
                .unwrap();
            store
                .set(did.clone(), session_with_scope("refreshed", "atproto"))
                .await
                .unwrap();
            assert_eq!(
                stored_access_token(&store, &did).await,
                "refreshed",
                "{backend:?}"
            );
        }
    }

    /// A first sign-in has nothing to keep.
    #[tokio::test]
    async fn a_first_sign_in_is_stored() {
        for (pool, backend) in crate::test_support::test_pools().await {
            let did = unique_did();
            let store = DbSessionStore::new(pool, backend, None);
            let ((), kept) = keep_wider_session(async {
                store
                    .set(did.clone(), session_with_scope("first", "atproto"))
                    .await
                    .unwrap();
            })
            .await;
            assert!(kept.is_none(), "{backend:?}");
            assert_eq!(stored_access_token(&store, &did).await, "first");
        }
    }

    async fn stored_signing_kid(pool: &AnyPool, did: &str) -> Option<String> {
        let row: (Option<String>,) =
            crate::db::query_as("SELECT signing_kid FROM happyview_oauth_sessions WHERE did = ?")
                .bind(did)
                .fetch_one(pool)
                .await
                .unwrap();
        row.0
    }

    #[tokio::test]
    async fn set_stamps_signing_kid_only_on_the_first_insert() {
        let pool = sessions_pool().await;
        let did = Did::new("did:plc:abc123test".to_string()).unwrap();

        let store = DbSessionStore::new(pool.clone(), DatabaseBackend::Sqlite, None)
            .with_signing_kid(Some("kid-1".to_string()));
        store
            .set(did.clone(), sample_session("tok-1"))
            .await
            .unwrap();
        assert_eq!(
            stored_signing_kid(&pool, did.as_ref()).await,
            Some("kid-1".to_string())
        );

        let store_after_rotation = DbSessionStore::new(pool.clone(), DatabaseBackend::Sqlite, None)
            .with_signing_kid(Some("kid-2".to_string()));
        store_after_rotation
            .set(did.clone(), sample_session("tok-2"))
            .await
            .unwrap();
        assert_eq!(
            stored_signing_kid(&pool, did.as_ref()).await,
            Some("kid-1".to_string()),
            "signing_kid must not change on a later set()"
        );

        let (session_data,): (String,) =
            crate::db::query_as("SELECT session_data FROM happyview_oauth_sessions WHERE did = ?")
                .bind(did.as_ref())
                .fetch_one(&pool)
                .await
                .unwrap();
        assert!(session_data.contains("tok-2"));
    }

    #[tokio::test]
    async fn repin_moves_the_pin_but_a_later_refresh_set_does_not() {
        let pool = sessions_pool().await;
        let did = Did::new("did:plc:abc123test".to_string()).unwrap();

        // Establish under kid-1, as an initial login would.
        let store_k1 = DbSessionStore::new(pool.clone(), DatabaseBackend::Sqlite, None)
            .with_signing_kid(Some("kid-1".to_string()));
        store_k1
            .set(did.clone(), sample_session("tok-1"))
            .await
            .unwrap();
        assert_eq!(
            stored_signing_kid(&pool, did.as_ref()).await,
            Some("kid-1".to_string())
        );

        let store_k2 = DbSessionStore::new(pool.clone(), DatabaseBackend::Sqlite, None)
            .with_signing_kid(Some("kid-2".to_string()));
        store_k2
            .set(did.clone(), sample_session("tok-2"))
            .await
            .unwrap();
        assert_eq!(
            stored_signing_kid(&pool, did.as_ref()).await,
            Some("kid-1".to_string()),
            "atrium's own set() must not move the pin by itself — this is the bug this task fixes downstream"
        );

        repin_signing_kid(
            &pool,
            DatabaseBackend::Sqlite,
            "happyview_oauth_sessions",
            "did",
            did.as_ref(),
            Some("kid-2"),
        )
        .await
        .unwrap();
        assert_eq!(
            stored_signing_kid(&pool, did.as_ref()).await,
            Some("kid-2".to_string()),
            "an unconditional re-pin after a fresh exchange must move the kid"
        );

        let store_k3 = DbSessionStore::new(pool.clone(), DatabaseBackend::Sqlite, None)
            .with_signing_kid(Some("kid-3".to_string()));
        store_k3
            .set(did.clone(), sample_session("tok-3"))
            .await
            .unwrap();
        assert_eq!(
            stored_signing_kid(&pool, did.as_ref()).await,
            Some("kid-2".to_string()),
            "a refresh's set() must not move the kid the callback just re-pinned"
        );
    }

    #[tokio::test]
    async fn set_leaves_signing_kid_null_for_an_unpinned_store() {
        let pool = sessions_pool().await;
        let did = Did::new("did:plc:abc123test".to_string()).unwrap();

        let store = DbSessionStore::new(pool.clone(), DatabaseBackend::Sqlite, None);
        store
            .set(did.clone(), sample_session("tok-1"))
            .await
            .unwrap();

        assert_eq!(stored_signing_kid(&pool, did.as_ref()).await, None);
    }

    #[tokio::test]
    async fn lookup_signing_kid_distinguishes_no_row_from_no_pin() {
        let pool = sessions_pool().await;

        // No row at all.
        assert_eq!(
            lookup_signing_kid(
                &pool,
                DatabaseBackend::Sqlite,
                "happyview_oauth_sessions",
                "did:plc:missing"
            )
            .await
            .unwrap(),
            None
        );

        // A row that exists but was never pinned.
        let unpinned_did = Did::new("did:plc:unpinnedtest".to_string()).unwrap();
        DbSessionStore::new(pool.clone(), DatabaseBackend::Sqlite, None)
            .set(unpinned_did.clone(), sample_session("tok-1"))
            .await
            .unwrap();
        assert_eq!(
            lookup_signing_kid(
                &pool,
                DatabaseBackend::Sqlite,
                "happyview_oauth_sessions",
                unpinned_did.as_ref()
            )
            .await
            .unwrap(),
            None
        );

        // A row pinned to a kid on its first insert.
        let pinned_did = Did::new("did:plc:pinnedtest".to_string()).unwrap();
        DbSessionStore::new(pool.clone(), DatabaseBackend::Sqlite, None)
            .with_signing_kid(Some("kid-1".to_string()))
            .set(pinned_did.clone(), sample_session("tok-2"))
            .await
            .unwrap();
        assert_eq!(
            lookup_signing_kid(
                &pool,
                DatabaseBackend::Sqlite,
                "happyview_oauth_sessions",
                pinned_did.as_ref()
            )
            .await
            .unwrap(),
            Some("kid-1".to_string())
        );
    }

    #[tokio::test]
    async fn each_sign_in_takes_its_own_state_key_without_waiting() {
        let pool = crate::test_support::migrated_memory_pool().await;
        let store = DbStateStore::new(pool, DatabaseBackend::Sqlite, None);
        let slow_may_store = tokio::sync::Notify::new();

        let slow = capturing_state_key(async {
            slow_may_store.notified().await;
            store.set("slow".to_string(), sample_state()).await.unwrap();
        });
        let fast = async {
            let (_, key) = capturing_state_key(async {
                store.set("fast".to_string(), sample_state()).await.unwrap();
            })
            .await;
            slow_may_store.notify_one();
            key
        };
        let ((_, slow_key), fast_key) = tokio::join!(slow, fast);

        assert_eq!(slow_key.as_deref(), Some("slow"));
        assert_eq!(fast_key.as_deref(), Some("fast"));
    }

    #[tokio::test]
    async fn a_state_stored_outside_a_sign_in_is_not_captured() {
        let pool = crate::test_support::migrated_memory_pool().await;
        let store = DbStateStore::new(pool, DatabaseBackend::Sqlite, None);
        store
            .set("loose".to_string(), sample_state())
            .await
            .unwrap();
        let (_, key) = capturing_state_key(async {}).await;
        assert_eq!(key, None);
    }
}
