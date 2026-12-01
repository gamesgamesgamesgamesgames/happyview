//! Managing a space DID's identity after its genesis.
//!
//! HappyView signs every operation on a space DID with the rotation key it
//! generated for it (see [`crate::spaces::authority`]). This module reads the
//! DID's current state from the PLC directory and signs updates to it: adding
//! a rotation key so its holder can take control of the space, or any other
//! change an operator makes. It also exports HappyView's rotation key, when
//! an operator allows that.
//!
//! Every update is stored, signed, before it is submitted, and each one is
//! recorded in the audit log. Private keys are only ever unsealed into a
//! [`SigningKey`], whose `Debug` doesn't print them, and leave this instance
//! only through [`export_rotation_key`].

use std::collections::BTreeSet;

use p256::ecdsa::SigningKey;
use serde::{Deserialize, Serialize};
use zeroize::Zeroizing;

use crate::AppState;
use crate::db::{adapt_sql, now_rfc3339};
use crate::error::AppError;
use crate::event_log::{EventLog, Severity, log_event};

/// Operations this instance signs for one DID in an hour. Below the
/// directory's own limit of 10, so an operator who reaches it can still
/// recover with the directory's remaining allowance.
pub const OPS_PER_HOUR: i64 = 5;

/// Rotation key exports of one DID in a day.
pub const EXPORTS_PER_DAY: i64 = 1;

pub const EVENT_OPERATION: &str = "space_identity.plc_operation_submitted";
pub const EVENT_EXPORT: &str = "space_identity.rotation_key_exported";

const OP_PREPARED: &str = "prepared";
const OP_PUBLISHED: &str = "published";
const OP_FAILED: &str = "failed";

/// Multicodec prefix of a P-256 private key (`p256-priv`, 0x1306).
const P256_PRIV_MULTICODEC: [u8; 2] = [0x86, 0x26];

fn not_held() -> AppError {
    AppError::BadRequest(
        "this space's authority is not a DID this instance created, so it has no keys to manage"
            .into(),
    )
}

/// A space DID this instance created and published, with its rotation key.
struct Held {
    did: String,
    rotation_key: SigningKey,
    creator_rotation_key: Option<String>,
}

async fn held(state: &AppState, did: &str) -> Result<Held, AppError> {
    let keyring = state.config.keyring().ok_or_else(|| {
        AppError::ServerMisconfigured(
            "TOKEN_ENCRYPTION_KEY is required to unseal a space's rotation key".into(),
        )
    })?;
    let row: Option<(Vec<u8>, Option<String>, String)> = crate::db::query_as(&adapt_sql(
        "SELECT rotation_key_enc, creator_rotation_key, plc_state FROM happyview_space_authorities \
         WHERE did = ? AND deleted_at IS NULL",
        state.db_backend,
    ))
    .bind(did)
    .fetch_optional(&state.db)
    .await
    .map_err(|e| AppError::Internal(format!("failed to look up a space DID: {e}")))?;
    let Some((sealed, creator_rotation_key, plc_state)) = row else {
        return Err(not_held());
    };
    if plc_state != "published" {
        return Err(AppError::BadRequest(format!(
            "this space's DID is {plc_state}, not published to a PLC directory"
        )));
    }
    let bytes = Zeroizing::new(keyring.decrypt(&sealed).map_err(|e| {
        AppError::Internal(format!("failed to unseal a space's rotation key: {e}"))
    })?);
    let rotation_key = SigningKey::from_slice(&bytes)
        .map_err(|e| AppError::Internal(format!("invalid space rotation key: {e}")))?;
    Ok(Held {
        did: did.to_string(),
        rotation_key,
        creator_rotation_key,
    })
}

fn did_key(key: &SigningKey) -> Result<String, AppError> {
    let bytes = Zeroizing::new(key.to_bytes().to_vec());
    Ok(happyview_plc::private_key_to_did_key(&bytes)?)
}

/// The DID's newest operation the directory hasn't nullified.
async fn head(state: &AppState, did: &str) -> Result<crate::plc::AuditEntry, AppError> {
    let log = crate::plc::fetch_audit_log(&state.http, &state.config.plc_url, did)
        .await?
        .ok_or_else(|| AppError::NotFound(format!("the PLC directory doesn't know {did}")))?;
    let head = log
        .into_iter()
        .rev()
        .find(|e| !e.nullified)
        .ok_or_else(|| AppError::Internal(format!("{did} has no operation in effect")))?;
    if head.operation["type"] != "plc_operation" {
        return Err(AppError::BadRequest(format!(
            "{did}'s newest operation is a {}, which can't be updated",
            head.operation["type"]
        )));
    }
    Ok(head)
}

fn strings(op: &serde_json::Value, field: &str) -> Vec<String> {
    op[field]
        .as_array()
        .map(|a| {
            a.iter()
                .filter_map(|v| v.as_str().map(str::to_owned))
                .collect()
        })
        .unwrap_or_default()
}

fn object(op: &serde_json::Value, field: &str) -> serde_json::Map<String, serde_json::Value> {
    op[field].as_object().cloned().unwrap_or_default()
}

/// Who holds a rotation key, as far as this instance knows.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum KeyHolder {
    /// This instance.
    Happyview,
    /// The space's creator, who supplied it when the space was created.
    Creator,
    /// Anyone else: a key added since.
    Other,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RotationKey {
    pub key: String,
    pub holder: KeyHolder,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RecordedOperation {
    pub id: String,
    pub prev: String,
    pub summary: serde_json::Value,
    pub state: String,
    pub actor_did: String,
    pub created_at: String,
}

/// A space DID's state in the directory, and the operations this instance
/// has signed for it.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct IdentityView {
    pub did: String,
    /// Highest authority first.
    pub rotation_keys: Vec<RotationKey>,
    pub verification_methods: serde_json::Map<String, serde_json::Value>,
    pub services: serde_json::Map<String, serde_json::Value>,
    pub also_known_as: Vec<String>,
    pub head_cid: String,
    pub head_created_at: String,
    /// Whether this instance's rotation key is still listed, so it can sign.
    pub happyview_can_sign: bool,
    pub operations: Vec<RecordedOperation>,
}

pub async fn view(state: &AppState, did: &str) -> Result<IdentityView, AppError> {
    let held = held(state, did).await?;
    let ours = did_key(&held.rotation_key)?;
    let head = head(state, did).await?;
    let rotation_keys: Vec<RotationKey> = strings(&head.operation, "rotationKeys")
        .into_iter()
        .map(|key| {
            let holder = if key == ours {
                KeyHolder::Happyview
            } else if held.creator_rotation_key.as_deref() == Some(key.as_str()) {
                KeyHolder::Creator
            } else {
                KeyHolder::Other
            };
            RotationKey { key, holder }
        })
        .collect();
    let happyview_can_sign = rotation_keys
        .iter()
        .any(|k| k.holder == KeyHolder::Happyview);
    Ok(IdentityView {
        did: held.did,
        rotation_keys,
        verification_methods: object(&head.operation, "verificationMethods"),
        services: object(&head.operation, "services"),
        also_known_as: strings(&head.operation, "alsoKnownAs"),
        head_cid: head.cid,
        head_created_at: head.created_at,
        happyview_can_sign,
        operations: recorded(state, did).await?,
    })
}

async fn recorded(state: &AppState, did: &str) -> Result<Vec<RecordedOperation>, AppError> {
    let rows: Vec<(String, String, String, String, String, String)> =
        crate::db::query_as(&adapt_sql(
            "SELECT id, prev, summary, state, actor_did, created_at FROM happyview_space_plc_ops \
         WHERE did = ? ORDER BY created_at DESC LIMIT 50",
            state.db_backend,
        ))
        .bind(did)
        .fetch_all(&state.db)
        .await
        .map_err(|e| AppError::Internal(format!("failed to list a space DID's operations: {e}")))?;
    Ok(rows
        .into_iter()
        .map(
            |(id, prev, summary, state, actor_did, created_at)| RecordedOperation {
                id,
                prev,
                summary: serde_json::from_str(&summary).unwrap_or_default(),
                state,
                actor_did,
                created_at,
            },
        )
        .collect())
}

/// The fields of an update. Each one given replaces the DID's current value;
/// each one left out keeps it.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Changes {
    pub rotation_keys: Option<Vec<String>>,
    pub verification_methods: Option<serde_json::Map<String, serde_json::Value>>,
    pub services: Option<serde_json::Map<String, serde_json::Value>>,
    pub also_known_as: Option<Vec<String>>,
}

/// What an update changes, for the operator to confirm and the audit log to
/// keep. Public keys and service endpoints only.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Summary {
    pub rotation_keys_added: Vec<String>,
    pub rotation_keys_removed: Vec<String>,
    pub rotation_keys_reordered: bool,
    pub verification_methods_changed: Vec<String>,
    pub services_changed: Vec<String>,
    pub also_known_as_changed: bool,
    /// The update drops this instance's own rotation key, after which it can
    /// sign nothing more for the DID.
    pub relinquishes: bool,
}

impl Summary {
    pub fn is_empty(&self) -> bool {
        self.rotation_keys_added.is_empty()
            && self.rotation_keys_removed.is_empty()
            && !self.rotation_keys_reordered
            && self.verification_methods_changed.is_empty()
            && self.services_changed.is_empty()
            && !self.also_known_as_changed
    }
}

fn changed_keys(
    before: &serde_json::Map<String, serde_json::Value>,
    after: &serde_json::Map<String, serde_json::Value>,
) -> Vec<String> {
    before
        .keys()
        .chain(after.keys())
        .collect::<BTreeSet<_>>()
        .into_iter()
        .filter(|k| before.get(*k) != after.get(*k))
        .cloned()
        .collect()
}

fn summarize(before: &serde_json::Value, after: &serde_json::Value, ours: &str) -> Summary {
    let (old_keys, new_keys) = (
        strings(before, "rotationKeys"),
        strings(after, "rotationKeys"),
    );
    let added: Vec<String> = new_keys
        .iter()
        .filter(|k| !old_keys.contains(k))
        .cloned()
        .collect();
    let removed: Vec<String> = old_keys
        .iter()
        .filter(|k| !new_keys.contains(k))
        .cloned()
        .collect();
    let kept_old: Vec<&String> = old_keys.iter().filter(|k| new_keys.contains(k)).collect();
    let kept_new: Vec<&String> = new_keys.iter().filter(|k| old_keys.contains(k)).collect();
    Summary {
        rotation_keys_reordered: kept_old != kept_new,
        relinquishes: old_keys.iter().any(|k| k == ours) && !new_keys.iter().any(|k| k == ours),
        rotation_keys_added: added,
        rotation_keys_removed: removed,
        verification_methods_changed: changed_keys(
            &object(before, "verificationMethods"),
            &object(after, "verificationMethods"),
        ),
        services_changed: changed_keys(&object(before, "services"), &object(after, "services")),
        also_known_as_changed: strings(before, "alsoKnownAs") != strings(after, "alsoKnownAs"),
    }
}

/// An update, signed, and what it changes.
pub struct Prepared {
    pub prev: String,
    pub signed: serde_json::Value,
    pub summary: Summary,
}

/// Build and sign the update `changes` make to `did`, without submitting it.
pub async fn prepare(state: &AppState, did: &str, changes: &Changes) -> Result<Prepared, AppError> {
    let held = held(state, did).await?;
    let ours = did_key(&held.rotation_key)?;
    let head = head(state, did).await?;
    if !strings(&head.operation, "rotationKeys").contains(&ours) {
        return Err(AppError::Conflict(
            "this instance's rotation key is no longer listed for this DID, so it can't sign for it"
                .into(),
        ));
    }
    let current = &head.operation;
    let unsigned = happyview_plc::build_update_operation(
        &head.cid,
        changes
            .rotation_keys
            .clone()
            .unwrap_or_else(|| strings(current, "rotationKeys")),
        changes
            .verification_methods
            .clone()
            .unwrap_or_else(|| object(current, "verificationMethods")),
        changes
            .also_known_as
            .clone()
            .unwrap_or_else(|| strings(current, "alsoKnownAs")),
        changes
            .services
            .clone()
            .unwrap_or_else(|| object(current, "services")),
    );
    // Checked against the directory's limits as it is signed: a key that
    // isn't a did:key, or a sixth rotation key, fails here as a bad request.
    let signed = happyview_plc::sign_operation(&unsigned, &held.rotation_key)?;
    let summary = summarize(current, &signed, &ours);
    Ok(Prepared {
        prev: head.cid,
        signed,
        summary,
    })
}

/// Settle operations left `prepared` by a submission whose answer was lost:
/// published if the directory's log holds them, failed if not.
async fn settle_prepared(state: &AppState, did: &str) -> Result<(), AppError> {
    let rows: Vec<(String, String)> = crate::db::query_as(&adapt_sql(
        "SELECT id, signed_op FROM happyview_space_plc_ops WHERE did = ? AND state = ?",
        state.db_backend,
    ))
    .bind(did)
    .bind(OP_PREPARED)
    .fetch_all(&state.db)
    .await
    .map_err(|e| AppError::Internal(format!("failed to list prepared operations: {e}")))?;
    for (id, signed) in rows {
        let signed: serde_json::Value = serde_json::from_str(&signed).unwrap_or_default();
        let outcome = if in_directory(state, did, &signed).await? {
            OP_PUBLISHED
        } else {
            OP_FAILED
        };
        set_op_state(state, &id, outcome).await?;
    }
    Ok(())
}

async fn in_directory(
    state: &AppState,
    did: &str,
    signed: &serde_json::Value,
) -> Result<bool, AppError> {
    Ok(
        crate::plc::fetch_audit_log(&state.http, &state.config.plc_url, did)
            .await?
            .unwrap_or_default()
            .iter()
            .any(|e| e.operation["sig"] == signed["sig"]),
    )
}

async fn set_op_state(state: &AppState, id: &str, op_state: &str) -> Result<(), AppError> {
    crate::db::query(&adapt_sql(
        "UPDATE happyview_space_plc_ops SET state = ?, updated_at = ? WHERE id = ?",
        state.db_backend,
    ))
    .bind(op_state)
    .bind(now_rfc3339())
    .bind(id)
    .execute(&state.db)
    .await
    .map_err(|e| AppError::Internal(format!("failed to record an operation's state: {e}")))?;
    Ok(())
}

async fn ops_in_last_hour(state: &AppState, did: &str) -> Result<i64, AppError> {
    let since = (chrono::Utc::now() - chrono::Duration::hours(1)).to_rfc3339();
    let (count,): (i64,) = crate::db::query_as(&adapt_sql(
        "SELECT COUNT(*) FROM happyview_space_plc_ops WHERE did = ? AND state <> ? AND created_at > ?",
        state.db_backend,
    ))
    .bind(did)
    .bind(OP_FAILED)
    .bind(since)
    .fetch_one(&state.db)
    .await
    .map_err(|e| AppError::Internal(format!("failed to count a DID's operations: {e}")))?;
    Ok(count)
}

fn rate_limited(window_secs: u64, limit: u32) -> AppError {
    let now = chrono::Utc::now().timestamp() as u64;
    AppError::RateLimited {
        retry_after: window_secs,
        limit,
        reset: now + window_secs,
    }
}

/// Sign and submit the update `changes` make to `did`, as `actor_did`.
///
/// An update that drops this instance's own rotation key is refused unless
/// `confirm_relinquish` is set: after it, nothing here can sign for the DID
/// again.
pub async fn submit(
    state: &AppState,
    did: &str,
    actor_did: &str,
    changes: &Changes,
    confirm_relinquish: bool,
) -> Result<Summary, AppError> {
    settle_prepared(state, did).await?;
    if ops_in_last_hour(state, did).await? >= OPS_PER_HOUR {
        return Err(rate_limited(3600, OPS_PER_HOUR as u32));
    }
    let prepared = prepare(state, did, changes).await?;
    if prepared.summary.is_empty() {
        return Err(AppError::BadRequest("the update changes nothing".into()));
    }
    if prepared.summary.relinquishes && !confirm_relinquish {
        return Err(AppError::BadRequest(
            "this update removes HappyView's rotation key, after which HappyView can't sign for \
             this DID again; confirm it to go ahead"
                .into(),
        ));
    }

    let id = uuid::Uuid::new_v4().to_string();
    let summary_json = serde_json::to_string(&prepared.summary)
        .map_err(|e| AppError::Internal(format!("failed to encode a summary: {e}")))?;
    let now = now_rfc3339();
    crate::db::query(&adapt_sql(
        "INSERT INTO happyview_space_plc_ops (id, did, prev, signed_op, summary, state, actor_did, created_at, updated_at) \
         VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?)",
        state.db_backend,
    ))
    .bind(&id)
    .bind(did)
    .bind(&prepared.prev)
    .bind(prepared.signed.to_string())
    .bind(&summary_json)
    .bind(OP_PREPARED)
    .bind(actor_did)
    .bind(&now)
    .bind(&now)
    .execute(&state.db)
    .await
    .map_err(|e| AppError::Internal(format!("failed to store an operation: {e}")))?;

    let submitted =
        crate::plc::submit_operation(&state.http, &state.config.plc_url, did, &prepared.signed)
            .await;
    let outcome = match &submitted {
        Ok(()) => OP_PUBLISHED,
        // The answer may have been lost after the directory accepted it.
        Err(_)
            if in_directory(state, did, &prepared.signed)
                .await
                .unwrap_or(false) =>
        {
            OP_PUBLISHED
        }
        Err(_) => OP_FAILED,
    };
    set_op_state(state, &id, outcome).await?;

    log_event(
        &state.db,
        EventLog {
            event_type: EVENT_OPERATION.into(),
            severity: if outcome == OP_PUBLISHED {
                Severity::Warn
            } else {
                Severity::Error
            },
            actor_did: Some(actor_did.to_string()),
            subject: Some(did.to_string()),
            detail: serde_json::json!({
                "operation": id,
                "prev": prepared.prev,
                "state": outcome,
                "summary": prepared.summary,
            }),
        },
        state.db_backend,
    )
    .await;

    if outcome == OP_FAILED {
        submitted?;
    }
    Ok(prepared.summary)
}

/// The rotation keys `did` would have with `key` added at `position` (0 is
/// the highest authority; past the end appends). Fails if it is already
/// listed.
pub async fn with_rotation_key(
    state: &AppState,
    did: &str,
    key: &str,
    position: Option<usize>,
) -> Result<Changes, AppError> {
    let head = head(state, did).await?;
    let mut keys = strings(&head.operation, "rotationKeys");
    if keys.iter().any(|k| k == key) {
        return Err(AppError::Conflict(
            "that rotation key is already listed".into(),
        ));
    }
    let position = position.unwrap_or(0).min(keys.len());
    keys.insert(position, key.to_string());
    Ok(Changes {
        rotation_keys: Some(keys),
        ..Default::default()
    })
}

/// HappyView's rotation key for a space DID, for its holder to import.
/// Serialized into the response once; never logged.
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ExportedKey {
    pub did: String,
    pub key_type: &'static str,
    pub public_key: String,
    pub private_key_multibase: Zeroizing<String>,
}

impl std::fmt::Debug for ExportedKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ExportedKey")
            .field("did", &self.did)
            .field("public_key", &self.public_key)
            .finish_non_exhaustive()
    }
}

async fn exports_in_last_day(state: &AppState, did: &str) -> Result<i64, AppError> {
    let since = (chrono::Utc::now() - chrono::Duration::days(1)).to_rfc3339();
    let (count,): (i64,) = crate::db::query_as(&adapt_sql(
        "SELECT COUNT(*) FROM happyview_event_logs WHERE event_type = ? AND subject = ? AND created_at > ?",
        state.db_backend,
    ))
    .bind(EVENT_EXPORT)
    .bind(did)
    .bind(since)
    .fetch_one(&state.db)
    .await
    .map_err(|e| AppError::Internal(format!("failed to count key exports: {e}")))?;
    Ok(count)
}

/// Export HappyView's rotation key for `did`, as `actor_did`. The export is
/// recorded before the key is returned.
pub async fn export_rotation_key(
    state: &AppState,
    did: &str,
    actor_did: &str,
) -> Result<ExportedKey, AppError> {
    if exports_in_last_day(state, did).await? >= EXPORTS_PER_DAY {
        return Err(rate_limited(86_400, EXPORTS_PER_DAY as u32));
    }
    let held = held(state, did).await?;
    let public_key = did_key(&held.rotation_key)?;
    crate::event_log::write_event(
        &state.db,
        &EventLog {
            event_type: EVENT_EXPORT.into(),
            severity: Severity::Warn,
            actor_did: Some(actor_did.to_string()),
            subject: Some(did.to_string()),
            detail: serde_json::json!({ "publicKey": public_key }),
        },
        state.db_backend,
    )
    .await
    .map_err(|e| AppError::Internal(format!("failed to record a key export: {e}")))?;

    let mut bytes = Zeroizing::new(P256_PRIV_MULTICODEC.to_vec());
    bytes.extend_from_slice(&held.rotation_key.to_bytes());
    let private_key_multibase = Zeroizing::new(multibase::encode(
        multibase::Base::Base58Btc,
        bytes.as_slice(),
    ));
    Ok(ExportedKey {
        did: held.did,
        key_type: "p256",
        public_key,
        private_key_multibase,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    const GENESIS_CID: &str = "bafyreigenesis";

    struct Fixture {
        state: AppState,
        plc: MockServer,
        did: String,
        genesis: serde_json::Value,
    }

    /// A space DID created here, whose directory log holds its genesis
    /// operation and accepts every submission with `submit_status`.
    async fn fixture(creator_key: Option<&str>, submit_status: u16) -> Fixture {
        let mut state = crate::test_support::test_state_with_pool(
            crate::test_support::migrated_memory_pool().await,
        );
        let plc = MockServer::start().await;
        state.config.plc_url = plc.uri();
        state.config.public_url = "https://hv.example".into();
        Mock::given(method("POST"))
            .respond_with(ResponseTemplate::new(200))
            .up_to_n_times(1)
            .mount(&plc)
            .await;
        let did = crate::spaces::authority::create(
            &state,
            "did:plc:creator",
            "com.example.forum",
            &uuid::Uuid::new_v4().to_string(),
            creator_key,
        )
        .await
        .unwrap();
        let genesis: serde_json::Value = plc.received_requests().await.unwrap()[0]
            .body_json()
            .unwrap();
        Mock::given(method("POST"))
            .respond_with(
                ResponseTemplate::new(submit_status)
                    .set_body_json(serde_json::json!({ "message": "refused" })),
            )
            .mount(&plc)
            .await;
        log_is(&plc, &did, vec![(GENESIS_CID, genesis.clone())]).await;
        Fixture {
            state,
            plc,
            did,
            genesis,
        }
    }

    async fn log_is(plc: &MockServer, did: &str, ops: Vec<(&str, serde_json::Value)>) {
        log_with_priority(plc, did, ops, 5).await
    }

    /// A lower `priority` answers ahead of a log mounted earlier.
    async fn log_with_priority(
        plc: &MockServer,
        did: &str,
        ops: Vec<(&str, serde_json::Value)>,
        priority: u8,
    ) {
        let entries: Vec<serde_json::Value> = ops
            .into_iter()
            .map(|(cid, op)| {
                serde_json::json!({
                    "did": did,
                    "cid": cid,
                    "nullified": false,
                    "createdAt": "2026-12-01T00:00:00.000Z",
                    "operation": op,
                })
            })
            .collect();
        Mock::given(method("GET"))
            .and(path(format!("/{did}/log/audit")))
            .respond_with(ResponseTemplate::new(200).set_body_json(entries))
            .with_priority(priority)
            .mount(plc)
            .await;
    }

    /// The update operations the directory received, oldest first.
    async fn submitted(plc: &MockServer) -> Vec<serde_json::Value> {
        plc.received_requests()
            .await
            .unwrap()
            .into_iter()
            .filter(|r| r.method.as_str() == "POST")
            .map(|r| r.body_json::<serde_json::Value>().unwrap())
            .filter(|op| !op["prev"].is_null())
            .collect()
    }

    fn other_key(seed: u8) -> String {
        happyview_plc::private_key_to_did_key(&[seed; 32]).unwrap()
    }

    async fn ops(state: &AppState) -> Vec<(String, String)> {
        crate::db::query_as(
            "SELECT state, actor_did FROM happyview_space_plc_ops ORDER BY created_at",
        )
        .fetch_all(&state.db)
        .await
        .unwrap()
    }

    #[tokio::test]
    async fn the_view_names_who_holds_each_rotation_key() {
        let creator = other_key(7);
        let f = fixture(Some(&creator), 200).await;
        let view = view(&f.state, &f.did).await.unwrap();
        let holders: Vec<KeyHolder> = view.rotation_keys.iter().map(|k| k.holder).collect();
        assert_eq!(holders, vec![KeyHolder::Creator, KeyHolder::Happyview]);
        assert!(view.happyview_can_sign);
        assert_eq!(view.head_cid, GENESIS_CID);
        assert_eq!(view.services, object(&f.genesis, "services"));
    }

    #[tokio::test]
    async fn an_added_rotation_key_outranks_happyviews_and_is_recorded() {
        let f = fixture(None, 200).await;
        let theirs = other_key(9);
        let changes = with_rotation_key(&f.state, &f.did, &theirs, None)
            .await
            .unwrap();
        let summary = submit(&f.state, &f.did, "did:plc:admin", &changes, false)
            .await
            .unwrap();
        assert_eq!(summary.rotation_keys_added, vec![theirs.clone()]);
        assert!(!summary.relinquishes);

        let sent = submitted(&f.plc).await;
        assert_eq!(sent.len(), 1);
        assert_eq!(sent[0]["prev"], GENESIS_CID);
        let keys = strings(&sent[0], "rotationKeys");
        assert_eq!(keys[0], theirs);
        assert_eq!(keys[1..], strings(&f.genesis, "rotationKeys")[..]);
        assert_eq!(sent[0]["services"], f.genesis["services"]);
        assert_eq!(
            ops(&f.state).await,
            vec![("published".to_string(), "did:plc:admin".to_string())]
        );

        let (event_type, detail): (String, String) = crate::db::query_as(
            "SELECT event_type, detail FROM happyview_event_logs WHERE subject = ?",
        )
        .bind(&f.did)
        .fetch_one(&f.state.db)
        .await
        .unwrap();
        assert_eq!(event_type, EVENT_OPERATION);
        assert!(detail.contains(&theirs));
        assert!(
            !detail.contains("\"sig\""),
            "the signed operation isn't logged"
        );
    }

    #[tokio::test]
    async fn a_key_already_listed_is_not_added_twice() {
        let creator = other_key(7);
        let f = fixture(Some(&creator), 200).await;
        let err = with_rotation_key(&f.state, &f.did, &creator, None)
            .await
            .unwrap_err();
        assert!(matches!(err, AppError::Conflict(_)), "{err:?}");
    }

    #[tokio::test]
    async fn dropping_happyviews_key_needs_confirmation() {
        let f = fixture(None, 200).await;
        let changes = Changes {
            rotation_keys: Some(vec![other_key(9)]),
            ..Default::default()
        };
        let err = submit(&f.state, &f.did, "did:plc:admin", &changes, false)
            .await
            .unwrap_err();
        assert!(matches!(err, AppError::BadRequest(_)), "{err:?}");
        assert!(submitted(&f.plc).await.is_empty());

        let summary = submit(&f.state, &f.did, "did:plc:admin", &changes, true)
            .await
            .unwrap();
        assert!(summary.relinquishes);
        assert_eq!(submitted(&f.plc).await.len(), 1);
    }

    #[tokio::test]
    async fn an_update_that_changes_nothing_is_refused() {
        let f = fixture(None, 200).await;
        let err = submit(
            &f.state,
            &f.did,
            "did:plc:admin",
            &Changes::default(),
            false,
        )
        .await
        .unwrap_err();
        assert!(matches!(err, AppError::BadRequest(_)), "{err:?}");
    }

    #[tokio::test]
    async fn a_refused_submission_is_recorded_as_failed() {
        let f = fixture(None, 400).await;
        let changes = with_rotation_key(&f.state, &f.did, &other_key(9), None)
            .await
            .unwrap();
        assert!(
            submit(&f.state, &f.did, "did:plc:admin", &changes, false)
                .await
                .is_err()
        );
        assert_eq!(ops(&f.state).await[0].0, "failed");
        // A failed operation doesn't count toward the limit.
        assert_eq!(ops_in_last_hour(&f.state, &f.did).await.unwrap(), 0);
    }

    #[tokio::test]
    async fn operations_on_one_did_are_rate_limited() {
        let f = fixture(None, 200).await;
        for seed in 0..OPS_PER_HOUR as u8 {
            let changes = Changes {
                also_known_as: Some(vec![format!("at://space{seed}.example")]),
                ..Default::default()
            };
            submit(&f.state, &f.did, "did:plc:admin", &changes, false)
                .await
                .unwrap();
        }
        let changes = Changes {
            also_known_as: Some(vec!["at://one-more.example".into()]),
            ..Default::default()
        };
        let err = submit(&f.state, &f.did, "did:plc:admin", &changes, false)
            .await
            .unwrap_err();
        assert!(matches!(err, AppError::RateLimited { .. }), "{err:?}");
    }

    #[tokio::test]
    async fn nothing_is_signed_once_happyviews_key_is_gone() {
        let f = fixture(None, 200).await;
        let mut taken = f.genesis.clone();
        taken["rotationKeys"] = serde_json::json!([other_key(9)]);
        log_with_priority(
            &f.plc,
            &f.did,
            vec![(GENESIS_CID, f.genesis.clone()), ("bafyreitaken", taken)],
            1,
        )
        .await;
        let view = view(&f.state, &f.did).await.unwrap();
        assert!(!view.happyview_can_sign);
        let changes = Changes {
            also_known_as: Some(vec!["at://x.example".into()]),
            ..Default::default()
        };
        let err = prepare(&f.state, &f.did, &changes).await.err().unwrap();
        assert!(matches!(err, AppError::Conflict(_)), "{err:?}");
    }

    #[tokio::test]
    async fn a_did_not_created_here_has_nothing_to_manage() {
        let f = fixture(None, 200).await;
        let err = view(&f.state, "did:plc:someoneelse").await.unwrap_err();
        assert!(matches!(err, AppError::BadRequest(_)), "{err:?}");
    }

    #[tokio::test]
    async fn an_exported_key_is_happyviews_and_exported_once_a_day() {
        let f = fixture(None, 200).await;
        let exported = export_rotation_key(&f.state, &f.did, "did:plc:admin")
            .await
            .unwrap();
        let (_, bytes) = multibase::decode(exported.private_key_multibase.as_str()).unwrap();
        assert_eq!(bytes[..2], P256_PRIV_MULTICODEC);
        assert_eq!(
            happyview_plc::private_key_to_did_key(&bytes[2..]).unwrap(),
            exported.public_key
        );
        let view = view(&f.state, &f.did).await.unwrap();
        assert!(
            view.rotation_keys
                .iter()
                .any(|k| k.key == exported.public_key && k.holder == KeyHolder::Happyview)
        );
        assert!(
            !format!("{exported:?}").contains(exported.private_key_multibase.as_str()),
            "Debug must not print the key"
        );

        let (detail,): (String,) =
            crate::db::query_as("SELECT detail FROM happyview_event_logs WHERE event_type = ?")
                .bind(EVENT_EXPORT)
                .fetch_one(&f.state.db)
                .await
                .unwrap();
        assert!(!detail.contains(exported.private_key_multibase.as_str()));

        let err = export_rotation_key(&f.state, &f.did, "did:plc:admin")
            .await
            .unwrap_err();
        assert!(matches!(err, AppError::RateLimited { .. }), "{err:?}");
    }

    /// Against a real PLC directory: `PLC_TEST_URL=http://127.0.0.1:2597`
    /// (never plc.directory). Ignored by default.
    #[tokio::test]
    #[ignore = "needs a local PLC directory in PLC_TEST_URL"]
    async fn a_local_directory_accepts_an_added_rotation_key() {
        let Ok(plc_url) = std::env::var("PLC_TEST_URL") else {
            return;
        };
        assert!(!plc_url.contains("plc.directory"), "use a local directory");
        let mut state = crate::test_support::test_state_with_pool(
            crate::test_support::migrated_memory_pool().await,
        );
        state.config.plc_url = plc_url;
        state.config.public_url = "https://hv.example".into();
        let did = crate::spaces::authority::create(
            &state,
            "did:plc:creator",
            "com.example.forum",
            &uuid::Uuid::new_v4().to_string(),
            None,
        )
        .await
        .unwrap();

        let theirs = other_key(9);
        let changes = with_rotation_key(&state, &did, &theirs, None)
            .await
            .unwrap();
        submit(&state, &did, "did:plc:admin", &changes, false)
            .await
            .unwrap();
        let view = view(&state, &did).await.unwrap();
        assert_eq!(view.rotation_keys[0].key, theirs);
        assert_eq!(view.rotation_keys[1].holder, KeyHolder::Happyview);
        assert_eq!(ops(&state).await[0].0, "published");

        // A second update chains on the first.
        let changes = Changes {
            also_known_as: Some(vec!["at://forum.example".into()]),
            ..Default::default()
        };
        submit(&state, &did, "did:plc:admin", &changes, false)
            .await
            .unwrap();
        let after = super::view(&state, &did).await.unwrap();
        assert_eq!(after.also_known_as, vec!["at://forum.example"]);
    }

    #[test]
    fn the_summary_names_what_changes() {
        let before = serde_json::json!({
            "rotationKeys": ["a", "b"],
            "verificationMethods": { "atproto": "k1", "atproto_kem": "k2" },
            "services": { "atproto_pds": { "endpoint": "https://old" } },
            "alsoKnownAs": [],
        });
        let after = serde_json::json!({
            "rotationKeys": ["c", "b", "a"],
            "verificationMethods": { "atproto": "k3", "atproto_kem": "k2" },
            "services": { "atproto_pds": { "endpoint": "https://new" } },
            "alsoKnownAs": [],
        });
        let s = summarize(&before, &after, "b");
        assert_eq!(s.rotation_keys_added, vec!["c"]);
        assert!(s.rotation_keys_removed.is_empty());
        assert!(s.rotation_keys_reordered);
        assert_eq!(s.verification_methods_changed, vec!["atproto"]);
        assert_eq!(s.services_changed, vec!["atproto_pds"]);
        assert!(!s.also_known_as_changed);
        assert!(!s.relinquishes);
        assert!(summarize(&before, &before, "b").is_empty());
        assert!(
            summarize(&before, &serde_json::json!({ "rotationKeys": ["a"] }), "b").relinquishes
        );
    }
}
