//! Managing a space DID's identity after its genesis.
//!
//! HappyView signs every operation on a space DID with the rotation key it
//! generated for it (see [`crate::spaces::authority`]). This module reads the
//! DID's current state from the PLC directory and signs updates to it: adding
//! a rotation key so its holder can take control of the space, or any other
//! change an operator makes. It also exports HappyView's rotation key, when
//! an operator allows that.
//!
//! An update is built in two steps, so a caller can check everything before
//! spending anything (a reauth token, say): [`prepare`] reads the DID's head
//! once and signs the update against it, and [`commit`] reserves the
//! operation under this instance's rate limit, then submits it. Every
//! operation is stored, signed, before it is submitted, and recorded in the
//! audit log.
//!
//! Private keys are unsealed only to sign or export, into a [`SigningKey`]
//! (whose `Debug` doesn't print them) or [`Zeroizing`] buffers, and leave
//! this instance only through [`export_rotation_key`]. Reading a DID's state
//! takes its public keys from the stored genesis operation instead.

use std::collections::BTreeSet;

use p256::ecdsa::SigningKey;
use serde::{Deserialize, Serialize};
use zeroize::Zeroizing;

use crate::AppState;
use crate::db::{DatabaseBackend, adapt_sql, now_rfc3339};
use crate::error::AppError;
use crate::event_log::{EventLog, Severity, log_event};
use crate::plc::Submitted;

/// Operations this instance signs for one DID in an hour. Below the
/// directory's own limit of 10, so an operator who reaches it can still
/// recover with the directory's remaining allowance.
pub const OPS_PER_HOUR: i64 = 5;

/// Rotation key exports of one DID in a day.
pub const EXPORTS_PER_DAY: i64 = 1;

/// How long an operation stays `prepared` before another request may settle
/// it against the directory's log. Longer than a submission can take, so a
/// request never settles another's operation while it is still in flight.
const SETTLE_AFTER_SECS: i64 = 120;

pub const EVENT_OPERATION: &str = "space_identity.plc_operation_submitted";
pub const EVENT_EXPORT: &str = "space_identity.rotation_key_exported";
pub const EVENT_SETTLED: &str = "space_identity.plc_operation_settled";

const OP_PREPARED: &str = "prepared";
const OP_PUBLISHED: &str = "published";
const OP_FAILED: &str = "failed";
/// Accepted by the directory, then nullified by an operation signed with a
/// higher rotation key.
const OP_NULLIFIED: &str = "nullified";

/// How long after it was first submitted an operation whose answer was lost
/// may still be submitted again. Past this it is given up rather than sent
/// long after its operator was told it was pending.
const RESUBMIT_WITHIN_SECS: i64 = 15 * 60;

/// How many times an operation whose answer keeps getting lost is submitted
/// again before it is given up as failed.
const MAX_SUBMISSIONS: i64 = 3;

/// How long a DID's head is reused for reads (the view and dry runs), which
/// sign nothing.
const READ_CACHE_SECS: u64 = 10;

/// Reads (the view and dry runs) one caller may make in a minute.
pub const READS_PER_MINUTE: u32 = 30;

/// Callers and DIDs tracked at once by the read limit and cache.
const MAX_TRACKED: usize = 10_000;

/// Multicodec prefix of a P-256 private key (`p256-priv`, 0x1306).
const P256_PRIV_MULTICODEC: [u8; 2] = [0x86, 0x26];

fn not_held() -> AppError {
    AppError::BadRequest(
        "this space's authority is not a DID this instance created, so it has no keys to manage"
            .into(),
    )
}

/// What this instance knows about a space DID it created, without unsealing
/// anything: the public keys it published at genesis.
struct Known {
    /// HappyView's rotation key, the last one listed at genesis.
    rotation_key: String,
    creator_rotation_key: Option<String>,
    signing_key: Option<String>,
    kem_key: Option<String>,
}

async fn known(state: &AppState, did: &str) -> Result<Known, AppError> {
    let row: Option<(String, Option<String>, String)> = crate::db::query_as(&adapt_sql(
        "SELECT genesis_op, creator_rotation_key, plc_state FROM happyview_space_authorities \
         WHERE did = ? AND deleted_at IS NULL",
        state.db_backend,
    ))
    .bind(did)
    .fetch_optional(&state.db)
    .await
    .map_err(|e| AppError::Internal(format!("failed to look up a space DID: {e}")))?;
    let Some((genesis, creator_rotation_key, plc_state)) = row else {
        return Err(not_held());
    };
    if plc_state != "published" {
        return Err(AppError::BadRequest(format!(
            "this space's DID is {plc_state}, not published to a PLC directory"
        )));
    }
    let genesis: serde_json::Value = serde_json::from_str(&genesis).map_err(|e| {
        AppError::Internal(format!("a stored genesis operation is unreadable: {e}"))
    })?;
    let rotation_key = strings(&genesis, "rotationKeys").pop().ok_or_else(|| {
        AppError::Internal("a stored genesis operation has no rotation key".into())
    })?;
    let method = |name: &str| {
        genesis["verificationMethods"][name]
            .as_str()
            .map(str::to_owned)
    };
    Ok(Known {
        rotation_key,
        creator_rotation_key,
        signing_key: method("atproto"),
        kem_key: method("atproto_kem"),
    })
}

/// HappyView's rotation key for `did`, unsealed to sign or export with.
async fn rotation_key(state: &AppState, did: &str) -> Result<SigningKey, AppError> {
    let keyring = state.config.keyring().ok_or_else(|| {
        AppError::ServerMisconfigured(
            "TOKEN_ENCRYPTION_KEY is required to unseal a space's rotation key".into(),
        )
    })?;
    let row: Option<(Vec<u8>,)> = crate::db::query_as(&adapt_sql(
        "SELECT rotation_key_enc FROM happyview_space_authorities \
         WHERE did = ? AND deleted_at IS NULL AND plc_state = 'published'",
        state.db_backend,
    ))
    .bind(did)
    .fetch_optional(&state.db)
    .await
    .map_err(|e| AppError::Internal(format!("failed to look up a space DID: {e}")))?;
    let (sealed,) = row.ok_or_else(not_held)?;
    let bytes = Zeroizing::new(keyring.decrypt(&sealed).map_err(|e| {
        AppError::Internal(format!("failed to unseal a space's rotation key: {e}"))
    })?);
    SigningKey::from_slice(&bytes)
        .map_err(|e| AppError::Internal(format!("invalid space rotation key: {e}")))
}

/// The did:key of `key`'s public half, without copying the private half.
fn public_did_key(key: &SigningKey) -> String {
    let mut bytes = vec![0x80, 0x24];
    bytes.extend_from_slice(key.verifying_key().to_sec1_point(true).as_bytes());
    format!(
        "did:key:{}",
        multibase::encode(multibase::Base::Base58Btc, &bytes)
    )
}

static HEADS: std::sync::LazyLock<
    dashmap::DashMap<String, (std::time::Instant, crate::plc::AuditEntry)>,
> = std::sync::LazyLock::new(Default::default);

static READS: std::sync::LazyLock<dashmap::DashMap<String, (i64, u32)>> =
    std::sync::LazyLock::new(Default::default);

/// Count a read (the view or a dry run) by `caller`, refusing it past
/// [`READS_PER_MINUTE`]. Each read can reach the PLC directory, whose limits
/// the instance's own identity work shares.
pub fn charge_read(caller: &str) -> Result<(), AppError> {
    let now = chrono::Utc::now().timestamp();
    if !READS.contains_key(caller) && READS.len() >= MAX_TRACKED {
        READS.retain(|_, (start, _)| now - *start < 60);
        if READS.len() >= MAX_TRACKED {
            return Err(rate_limited(1, READS_PER_MINUTE));
        }
    }
    let mut entry = READS.entry(caller.to_string()).or_insert((now, 0));
    let (start, count) = &mut *entry;
    if now - *start >= 60 {
        *start = now;
        *count = 0;
    }
    if *count >= READS_PER_MINUTE {
        return Err(rate_limited(
            (60 - (now - *start)).max(1) as u64,
            READS_PER_MINUTE,
        ));
    }
    *count += 1;
    Ok(())
}

/// The DID's head for a read, reused for [`READ_CACHE_SECS`].
async fn cached_head(state: &AppState, did: &str) -> Result<crate::plc::AuditEntry, AppError> {
    if let Some(hit) = HEADS.get(did)
        && hit.0.elapsed().as_secs() < READ_CACHE_SECS
    {
        return Ok(hit.1.clone());
    }
    let fresh = head(state, did).await?;
    if HEADS.len() >= MAX_TRACKED {
        HEADS.retain(|_, (at, _)| at.elapsed().as_secs() < READ_CACHE_SECS);
    }
    if HEADS.len() < MAX_TRACKED {
        HEADS.insert(did.to_string(), (std::time::Instant::now(), fresh.clone()));
    }
    Ok(fresh)
}

/// The DID's newest operation the directory hasn't nullified, read now.
async fn head(state: &AppState, did: &str) -> Result<crate::plc::AuditEntry, AppError> {
    let head = crate::plc::fetch_head(&state.http, &state.config.plc_url, did).await?;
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
    let known = known(state, did).await?;
    let head = cached_head(state, did).await?;
    let rotation_keys: Vec<RotationKey> = strings(&head.operation, "rotationKeys")
        .into_iter()
        .map(|key| {
            let holder = if key == known.rotation_key {
                KeyHolder::Happyview
            } else if known.creator_rotation_key.as_deref() == Some(key.as_str()) {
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
        did: did.to_string(),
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

/// An update to make, applied to the head [`prepare`] reads.
#[derive(Debug, Clone)]
pub enum Edit {
    /// Add `key` at `position` (0 is the highest authority, and the
    /// default; past the end appends).
    AddRotationKey {
        key: String,
        position: Option<usize>,
    },
    /// Replace the fields given.
    Replace(Changes),
}

/// What an update changes, for the operator to confirm and the audit log to
/// keep. Public keys and service names only.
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
    /// What the update takes away from this instance's hosting of the space:
    /// its `#atproto` or `#atproto_kem` key no longer HappyView's, or its
    /// `#atproto_pds` no longer this instance. HappyView keeps signing and
    /// serving the space as before, so an update with warnings needs them
    /// acknowledged.
    pub warnings: Vec<String>,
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

/// The parts of this instance's hosting an update takes away. Only changes
/// count: a DID already pointing elsewhere warns of nothing new.
fn host_warnings(
    before: &serde_json::Value,
    after: &serde_json::Value,
    known: &Known,
    public_url: &str,
) -> Vec<String> {
    let mut warnings = Vec::new();
    let mut lost_key = |name: &str, ours: &Option<String>| {
        let at =
            |op: &serde_json::Value| op["verificationMethods"][name].as_str().map(str::to_owned);
        if ours.is_some() && at(before) == *ours && at(after) != *ours {
            warnings.push(format!(
                "#{name} would no longer be HappyView's key, but HappyView keeps using it for this space"
            ));
        }
    };
    lost_key("atproto", &known.signing_key);
    lost_key("atproto_kem", &known.kem_key);
    // The names syncers written before the Oct 29 text look up.
    lost_key(
        crate::spaces::authority::LEGACY_SIGNING_METHOD,
        &known.signing_key,
    );
    let here = Some(public_url.trim_end_matches('/').to_owned());
    for service in ["atproto_pds", crate::spaces::authority::LEGACY_HOST_SERVICE] {
        let endpoint = |op: &serde_json::Value| {
            op["services"][service]["endpoint"]
                .as_str()
                .map(|e| e.trim_end_matches('/').to_owned())
        };
        if endpoint(before) == here && endpoint(after) != here {
            warnings.push(format!(
                "#{service} would no longer be this instance, but HappyView keeps hosting the space"
            ));
        }
    }
    warnings
}

fn summarize(
    before: &serde_json::Value,
    after: &serde_json::Value,
    known: &Known,
    public_url: &str,
) -> Summary {
    let ours = known.rotation_key.as_str();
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
        warnings: host_warnings(before, after, known, public_url),
    }
}

/// An update, signed against the head it was built on, and what it changes.
pub struct Prepared {
    did: String,
    prev: String,
    signed: serde_json::Value,
    /// Built for a dry run: checked but unsigned, so never submitted.
    dry_run: bool,
    pub summary: Summary,
}

impl Prepared {
    /// The rotation keys the operation lists, highest ranked first.
    pub fn rotation_keys(&self) -> Vec<String> {
        strings(&self.signed, "rotationKeys")
    }
}

/// What [`prepare`] lets through: an update that drops HappyView's own key,
/// or one with warnings, only when confirmed.
#[derive(Debug, Clone, Copy, Default)]
pub struct Confirmations {
    pub relinquish: bool,
    pub warnings: bool,
}

/// Build and sign the update `edit` makes to `did`, against the DID's head as
/// one read finds it, and check it: it must change something, and needs
/// `confirm` to drop HappyView's key or set off a warning. Nothing is stored
/// or submitted.
pub async fn prepare(
    state: &AppState,
    did: &str,
    edit: &Edit,
    confirm: Confirmations,
) -> Result<Prepared, AppError> {
    build(state, did, edit, confirm, false).await
}

/// [`prepare`] for a dry run: against a head read moments ago, checked
/// against the directory's limits as [`prepare`] checks it, but not signed,
/// so no key is unsealed. The result can't be committed.
pub async fn dry_run(
    state: &AppState,
    did: &str,
    edit: &Edit,
    confirm: Confirmations,
) -> Result<Prepared, AppError> {
    build(state, did, edit, confirm, true).await
}

async fn build(
    state: &AppState,
    did: &str,
    edit: &Edit,
    confirm: Confirmations,
    dry_run: bool,
) -> Result<Prepared, AppError> {
    let known = known(state, did).await?;
    let head = if dry_run {
        cached_head(state, did).await?
    } else {
        head(state, did).await?
    };
    let current = &head.operation;
    if !strings(current, "rotationKeys").contains(&known.rotation_key) {
        return Err(AppError::Conflict(
            "this instance's rotation key is no longer listed for this DID, so it can't sign for it"
                .into(),
        ));
    }
    let changes = match edit {
        Edit::Replace(changes) => changes.clone(),
        Edit::AddRotationKey { key, position } => {
            let mut keys = strings(current, "rotationKeys");
            if keys.iter().any(|k| k == key) {
                return Err(AppError::Conflict(
                    "that rotation key is already listed".into(),
                ));
            }
            let position = position.unwrap_or(0).min(keys.len());
            keys.insert(position, key.clone());
            Changes {
                rotation_keys: Some(keys),
                ..Default::default()
            }
        }
    };
    let unsigned = happyview_plc::build_update_operation(
        &head.cid,
        changes
            .rotation_keys
            .unwrap_or_else(|| strings(current, "rotationKeys")),
        changes
            .verification_methods
            .unwrap_or_else(|| object(current, "verificationMethods")),
        changes
            .also_known_as
            .unwrap_or_else(|| strings(current, "alsoKnownAs")),
        changes
            .services
            .unwrap_or_else(|| object(current, "services")),
    );
    let summary = summarize(current, &unsigned, &known, &state.config.public_url);
    if summary.is_empty() {
        return Err(AppError::BadRequest("the update changes nothing".into()));
    }
    if summary.relinquishes && !confirm.relinquish {
        return Err(AppError::BadRequest(
            "this update removes HappyView's rotation key, after which HappyView can't sign for \
             this DID again; confirm it to go ahead"
                .into(),
        ));
    }
    if !summary.warnings.is_empty() && !confirm.warnings {
        return Err(AppError::BadRequest(format!(
            "this update needs its warnings acknowledged: {}",
            summary.warnings.join("; ")
        )));
    }
    // Checked against the directory's limits as it is signed: a key that
    // isn't a did:key, or a sixth rotation key, fails here as a bad request.
    // A dry run checks the same with a signature-sized placeholder.
    let signed = if dry_run {
        let mut placeholder = unsigned.clone();
        placeholder["sig"] = serde_json::json!("A".repeat(86));
        happyview_plc::check_operation(&placeholder)?;
        placeholder
    } else {
        let key = rotation_key(state, did).await?;
        happyview_plc::sign_operation(&unsigned, &key)?
    };
    Ok(Prepared {
        did: did.to_string(),
        prev: head.cid,
        signed,
        dry_run,
        summary,
    })
}

/// What the directory's log says of an operation signed as `signed`:
/// published, nullified since, or nothing.
fn state_in_log(
    log: &[crate::plc::AuditEntry],
    signed: &serde_json::Value,
) -> Option<&'static str> {
    log.iter()
        .find(|e| e.operation["sig"] == signed["sig"])
        .map(|e| {
            if e.nullified {
                OP_NULLIFIED
            } else {
                OP_PUBLISHED
            }
        })
}

fn pending(id: &str) -> AppError {
    AppError::XrpcError {
        status: axum::http::StatusCode::SERVICE_UNAVAILABLE,
        code: "PlcOperationPending",
        message: format!(
            "the PLC directory's answer was lost; operation {id} is pending. The next change to \
             this DID after two minutes checks it, and submits it again if it is still \
             missing, for up to fifteen minutes"
        ),
    }
}

/// Settle operations left `prepared` by a lost answer, once nothing has
/// touched them for longer than a submission takes. Each is first claimed,
/// so two requests (or two instances) never settle the same one, and then:
///
/// - published, or nullified, if the directory's log shows it;
/// - submitted again if it is less than [`RESUBMIT_WITHIN_SECS`] old and the
///   DID's head is still the one it chains on (the same signed operation, so
///   this is safe however many times it reaches the directory). A refusal,
///   or a third lost answer, is checked against the log once more before the
///   operation is given up as failed;
/// - failed otherwise: the head has moved on without it, or it is too old to
///   submit unasked.
///
/// Left as they are if the log can't be read. Each outcome is recorded in the
/// audit log.
async fn settle_prepared(state: &AppState, did: &str) -> Result<(), AppError> {
    let before = (chrono::Utc::now() - chrono::Duration::seconds(SETTLE_AFTER_SECS)).to_rfc3339();
    let rows: Vec<(String, String, String, i64, String, String)> = crate::db::query_as(&adapt_sql(
        "SELECT id, prev, signed_op, submissions, created_at, updated_at FROM happyview_space_plc_ops \
         WHERE did = ? AND state = ? AND updated_at < ?",
        state.db_backend,
    ))
    .bind(did)
    .bind(OP_PREPARED)
    .bind(before)
    .fetch_all(&state.db)
    .await
    .map_err(|e| AppError::Internal(format!("failed to list prepared operations: {e}")))?;
    if rows.is_empty() {
        return Ok(());
    }
    let Ok(Some(log)) = crate::plc::fetch_audit_log(&state.http, &state.config.plc_url, did).await
    else {
        return Ok(());
    };
    HEADS.remove(did);
    let head_cid = log
        .iter()
        .rev()
        .find(|e| !e.nullified)
        .map(|e| e.cid.clone());
    let resubmit_after =
        (chrono::Utc::now() - chrono::Duration::seconds(RESUBMIT_WITHIN_SECS)).to_rfc3339();
    for (id, prev, signed, submissions, created_at, updated_at) in rows {
        if !claim(state, &id, &updated_at).await? {
            continue;
        }
        let signed: serde_json::Value = serde_json::from_str(&signed).unwrap_or_default();
        let outcome = if let Some(found) = state_in_log(&log, &signed) {
            Some(found)
        } else if head_cid.as_deref() != Some(prev.as_str()) || created_at < resubmit_after {
            Some(OP_FAILED)
        } else {
            match crate::plc::submit_classified(&state.http, &state.config.plc_url, did, &signed)
                .await
            {
                Submitted::Accepted => Some(OP_PUBLISHED),
                Submitted::Unknown(_) if submissions + 1 < MAX_SUBMISSIONS => {
                    record_submission(state, &id, submissions + 1).await?;
                    None
                }
                // Refused, or a last answer lost too: it may still have
                // landed in the meantime, so the log decides.
                Submitted::Refused(_) | Submitted::Unknown(_) => {
                    let log = crate::plc::fetch_audit_log(&state.http, &state.config.plc_url, did)
                        .await
                        .ok()
                        .flatten()
                        .unwrap_or_default();
                    Some(state_in_log(&log, &signed).unwrap_or(OP_FAILED))
                }
            }
        };
        if let Some(outcome) = outcome {
            set_op_state(state, &id, outcome).await?;
            log_event(
                &state.db,
                EventLog {
                    event_type: EVENT_SETTLED.into(),
                    severity: if outcome == OP_PUBLISHED {
                        Severity::Warn
                    } else {
                        Severity::Error
                    },
                    actor_did: None,
                    subject: Some(did.to_string()),
                    detail: serde_json::json!({ "operation": id, "state": outcome }),
                },
                state.db_backend,
            )
            .await;
        }
    }
    Ok(())
}

/// Claim a prepared operation for settling: only one request whose read of
/// it is still current gets it.
async fn claim(state: &AppState, id: &str, updated_at: &str) -> Result<bool, AppError> {
    let claimed = crate::db::query(&adapt_sql(
        "UPDATE happyview_space_plc_ops SET updated_at = ? WHERE id = ? AND state = ? AND updated_at = ?",
        state.db_backend,
    ))
    .bind(now_rfc3339())
    .bind(id)
    .bind(OP_PREPARED)
    .bind(updated_at)
    .execute(&state.db)
    .await
    .map_err(|e| AppError::Internal(format!("failed to claim an operation: {e}")))?;
    Ok(claimed.rows_affected() == 1)
}

async fn record_submission(state: &AppState, id: &str, submissions: i64) -> Result<(), AppError> {
    crate::db::query(&adapt_sql(
        "UPDATE happyview_space_plc_ops SET submissions = ?, updated_at = ? WHERE id = ? AND state = ?",
        state.db_backend,
    ))
    .bind(submissions)
    .bind(now_rfc3339())
    .bind(id)
    .bind(OP_PREPARED)
    .execute(&state.db)
    .await
    .map_err(|e| AppError::Internal(format!("failed to record an operation's state: {e}")))?;
    Ok(())
}

/// Move a prepared operation to `op_state`. An operation already settled is
/// left as it is.
async fn set_op_state(state: &AppState, id: &str, op_state: &str) -> Result<(), AppError> {
    let failed =
        |e: sqlx::Error| AppError::Internal(format!("failed to record an operation's state: {e}"));
    let mut tx = crate::db::begin_write(&state.db, state.db_backend)
        .await
        .map_err(failed)?;
    let moved = crate::db::query(&adapt_sql(
        "UPDATE happyview_space_plc_ops SET state = ?, updated_at = ? WHERE id = ? AND state = ?",
        state.db_backend,
    ))
    .bind(op_state)
    .bind(now_rfc3339())
    .bind(id)
    .bind(OP_PREPARED)
    .execute(&mut *tx)
    .await
    .map_err(failed)?;
    // An owner's one add that never reached the directory isn't spent. Only
    // this update's own move to `failed` releases it: an operation already
    // settled (published, say) keeps its claim.
    if op_state == OP_FAILED && moved.rows_affected() == 1 {
        crate::db::query(&adapt_sql(
            "DELETE FROM happyview_owner_key_adds WHERE op_id = ?",
            state.db_backend,
        ))
        .bind(id)
        .execute(&mut *tx)
        .await
        .map_err(failed)?;
    }
    tx.commit().await.map_err(failed)
}

fn in_flight() -> AppError {
    AppError::Conflict(
        "another operation on this DID is pending; try again once it is settled".into(),
    )
}

fn rate_limited(window_secs: u64, limit: u32) -> AppError {
    let now = chrono::Utc::now().timestamp() as u64;
    AppError::RateLimited {
        retry_after: window_secs,
        limit,
        reset: now + window_secs,
    }
}

/// Lock `did`'s authority row for the rest of `tx`, so two requests for one
/// DID count and reserve one after the other. SQLite's write transaction
/// already holds the database's write lock.
async fn lock_did(
    tx: &mut sqlx::Transaction<'static, sqlx::Any>,
    backend: DatabaseBackend,
    did: &str,
) -> Result<(), AppError> {
    if backend == DatabaseBackend::Postgres {
        crate::db::query(&adapt_sql(
            "SELECT did FROM happyview_space_authorities WHERE did = ? FOR UPDATE",
            backend,
        ))
        .bind(did)
        .fetch_optional(&mut **tx)
        .await
        .map_err(|e| AppError::Internal(format!("failed to lock a space DID: {e}")))?;
    }
    Ok(())
}

async fn count(
    tx: &mut sqlx::Transaction<'static, sqlx::Any>,
    backend: DatabaseBackend,
    sql: &str,
    binds: &[&str],
) -> Result<i64, AppError> {
    let sql = adapt_sql(sql, backend);
    let mut query = crate::db::query_as::<(i64,)>(&sql);
    for bind in binds {
        query = query.bind(*bind);
    }
    let (n,) = query
        .fetch_one(&mut **tx)
        .await
        .map_err(|e| AppError::Internal(format!("failed to count operations: {e}")))?;
    Ok(n)
}

/// Whether one more operation on `did` would be within this instance's
/// limit, without reserving it. A caller checks this before spending
/// anything on the operation; [`commit`] checks again as it reserves.
pub async fn check_limit(state: &AppState, did: &str) -> Result<(), AppError> {
    settle_prepared(state, did).await?;
    let (pending_ops,): (i64,) = crate::db::query_as(&adapt_sql(
        "SELECT COUNT(*) FROM happyview_space_plc_ops WHERE did = ? AND state = ?",
        state.db_backend,
    ))
    .bind(did)
    .bind(OP_PREPARED)
    .fetch_one(&state.db)
    .await
    .map_err(|e| AppError::Internal(format!("failed to count a DID's operations: {e}")))?;
    if pending_ops > 0 {
        return Err(in_flight());
    }
    let since = (chrono::Utc::now() - chrono::Duration::hours(1)).to_rfc3339();
    let (n,): (i64,) = crate::db::query_as(&adapt_sql(
        "SELECT COUNT(*) FROM happyview_space_plc_ops WHERE did = ? AND state <> ? AND created_at > ?",
        state.db_backend,
    ))
    .bind(did)
    .bind(OP_FAILED)
    .bind(since)
    .fetch_one(&state.db)
    .await
    .map_err(|e| AppError::Internal(format!("failed to count a DID's operations: {e}")))?;
    if n >= OPS_PER_HOUR {
        return Err(rate_limited(3600, OPS_PER_HOUR as u32));
    }
    Ok(())
}

/// Reserve `prepared` as `actor_did`'s operation: refused while another
/// operation on the DID is in flight, or once the DID has had
/// [`OPS_PER_HOUR`] in the last hour. Counted and stored in one transaction.
async fn reserve(
    state: &AppState,
    actor_did: &str,
    prepared: &Prepared,
    claim: Option<&OwnerClaim<'_>>,
) -> Result<String, AppError> {
    let backend = state.db_backend;
    let mut tx = crate::db::begin_write(&state.db, backend)
        .await
        .map_err(|e| AppError::Internal(format!("failed to start a transaction: {e}")))?;
    lock_did(&mut tx, backend, &prepared.did).await?;
    let in_flight = count(
        &mut tx,
        backend,
        "SELECT COUNT(*) FROM happyview_space_plc_ops WHERE did = ? AND state = ?",
        &[&prepared.did, OP_PREPARED],
    )
    .await?;
    if in_flight > 0 {
        return Err(self::in_flight());
    }
    let since = (chrono::Utc::now() - chrono::Duration::hours(1)).to_rfc3339();
    let recent = count(
        &mut tx,
        backend,
        "SELECT COUNT(*) FROM happyview_space_plc_ops WHERE did = ? AND state <> ? AND created_at > ?",
        &[&prepared.did, OP_FAILED, &since],
    )
    .await?;
    if recent >= OPS_PER_HOUR {
        return Err(rate_limited(3600, OPS_PER_HOUR as u32));
    }
    let id = uuid::Uuid::new_v4().to_string();
    if let Some(claim) = claim {
        // Under the DID's lock: no other operation was reserved on the head
        // this one was built over since it was read.
        let on_same_head = count(
            &mut tx,
            backend,
            "SELECT COUNT(*) FROM happyview_space_plc_ops WHERE did = ? AND prev = ? AND state <> ?",
            &[&prepared.did, &prepared.prev, OP_FAILED],
        )
        .await?;
        if on_same_head > 0 {
            return Err(AppError::Conflict(
                "the space's DID changed while this was being prepared; try again".into(),
            ));
        }
        // And, under the same lock, the operation ranks the new key first
        // and this instance's directly below it: nothing else outranks ours.
        let ranked = strings(&prepared.signed, "rotationKeys");
        if ranked.first().map(String::as_str) != Some(claim.rotation_key)
            || ranked.get(1).map(String::as_str) != Some(claim.ours)
        {
            return Err(AppError::Conflict(
                "a key already ranks above this instance's for this DID".into(),
            ));
        }
        let claimed = crate::db::query(&adapt_sql(
            "INSERT INTO happyview_owner_key_adds (did, op_id, intent_id, rotation_key, actor_did, created_at) VALUES (?, ?, ?, ?, ?, ?)",
            backend,
        ))
        .bind(&prepared.did)
        .bind(&id)
        .bind(claim.intent_id)
        .bind(claim.rotation_key)
        .bind(actor_did)
        .bind(now_rfc3339())
        .execute(&mut *tx)
        .await;
        if let Err(e) = claimed {
            return Err(
                match e.as_database_error().map(|d| d.is_unique_violation()) {
                    Some(true) => AppError::Conflict(
                        "a key has already been added to this space's DID this way".into(),
                    ),
                    _ => AppError::Internal(format!("failed to claim the owner's key: {e}")),
                },
            );
        }
    }
    let summary = serde_json::to_string(&prepared.summary)
        .map_err(|e| AppError::Internal(format!("failed to encode a summary: {e}")))?;
    let now = now_rfc3339();
    crate::db::query(&adapt_sql(
        "INSERT INTO happyview_space_plc_ops (id, did, prev, signed_op, summary, state, actor_did, created_at, updated_at) \
         VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?)",
        backend,
    ))
    .bind(&id)
    .bind(&prepared.did)
    .bind(&prepared.prev)
    .bind(prepared.signed.to_string())
    .bind(&summary)
    .bind(OP_PREPARED)
    .bind(actor_did)
    .bind(&now)
    .bind(&now)
    .execute(&mut *tx)
    .await
    .map_err(|e| AppError::Internal(format!("failed to store an operation: {e}")))?;
    tx.commit()
        .await
        .map_err(|e| AppError::Internal(format!("failed to store an operation: {e}")))?;
    Ok(id)
}

/// Reserve and submit `prepared` as `actor_did`.
///
/// The operation is recorded `published` once the directory accepts it, or
/// its log shows it; `failed` only when the directory refuses it outright;
/// and left `prepared` when the answer is lost, for a later call to settle.
pub async fn commit(
    state: &AppState,
    actor_did: &str,
    prepared: Prepared,
) -> Result<Summary, AppError> {
    commit_with_id(state, actor_did, prepared).await.0
}

/// [`commit`], also answering the operation's id once it was reserved (even
/// when it then fails or is left pending), so a caller can record it.
pub async fn commit_with_id(
    state: &AppState,
    actor_did: &str,
    prepared: Prepared,
) -> (Result<Summary, AppError>, Option<String>) {
    match commit_inner(state, actor_did, prepared, None).await {
        Ok((result, id)) => (result, Some(id)),
        Err(e) => (Err(e), None),
    }
}

/// The one rotation key a space's creator may add from HappyView's page,
/// claimed for the DID in the transaction that reserves its operation.
pub struct OwnerClaim<'a> {
    pub intent_id: &'a str,
    pub rotation_key: &'a str,
    /// This instance's own rotation key for the DID, which the new key must
    /// rank directly above, with nothing above either.
    pub ours: &'a str,
}

/// [`commit`], claiming the DID's one owner-added key as the operation is
/// reserved. Refused when the key was already claimed, or when another
/// operation was reserved on the same head since `prepared` read it.
pub async fn commit_owner_add(
    state: &AppState,
    actor_did: &str,
    prepared: Prepared,
    claim: OwnerClaim<'_>,
) -> Result<Summary, AppError> {
    commit_inner(state, actor_did, prepared, Some(&claim))
        .await?
        .0
}

async fn commit_inner(
    state: &AppState,
    actor_did: &str,
    prepared: Prepared,
    claim: Option<&OwnerClaim<'_>>,
) -> Result<(Result<Summary, AppError>, String), AppError> {
    if prepared.dry_run {
        return Err(AppError::Internal(
            "a dry run's operation can't be submitted".into(),
        ));
    }
    settle_prepared(state, &prepared.did).await?;
    let id = reserve(state, actor_did, &prepared, claim).await?;
    let did = prepared.did.as_str();

    let submitted =
        crate::plc::submit_classified(&state.http, &state.config.plc_url, did, &prepared.signed)
            .await;
    let (outcome, error) = match submitted {
        Submitted::Accepted => (OP_PUBLISHED, None),
        Submitted::Refused(e) => (OP_FAILED, Some(e)),
        Submitted::Unknown(e) => {
            tracing::warn!(did, operation = %id, error = %e, "a PLC submission's answer was lost");
            match crate::plc::fetch_audit_log(&state.http, &state.config.plc_url, did).await {
                Ok(Some(log)) => match state_in_log(&log, &prepared.signed) {
                    Some(found) => (found, None),
                    None => (OP_PREPARED, Some(pending(&id))),
                },
                _ => (OP_PREPARED, Some(pending(&id))),
            }
        }
    };
    if outcome != OP_PREPARED {
        set_op_state(state, &id, outcome).await?;
    }
    // A read after this one sees the DID as the directory now has it.
    HEADS.remove(did);

    log_event(
        &state.db,
        EventLog {
            event_type: EVENT_OPERATION.into(),
            severity: match outcome {
                OP_PUBLISHED => Severity::Warn,
                _ => Severity::Error,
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

    Ok((
        match error {
            None => Ok(prepared.summary),
            Some(e) => Err(e),
        },
        id,
    ))
}

/// The CID of the DID's operation in effect, and the operation, read from
/// the directory now.
pub async fn current_head(
    state: &AppState,
    did: &str,
) -> Result<(String, serde_json::Value), AppError> {
    known(state, did).await?;
    let head = head(state, did).await?;
    Ok((head.cid, head.operation))
}

/// The DID's operation in effect, read from the directory now.
pub async fn current_operation(state: &AppState, did: &str) -> Result<serde_json::Value, AppError> {
    known(state, did).await?;
    Ok(head(state, did).await?.operation)
}

/// Whether an operation for `did` was submitted and its answer lost, so the
/// DID may still change under a caller. Settles what can be settled first.
pub async fn operation_pending(state: &AppState, did: &str) -> Result<bool, AppError> {
    settle_prepared(state, did).await?;
    let (count,): (i64,) = crate::db::query_as(&adapt_sql(
        "SELECT COUNT(*) FROM happyview_space_plc_ops WHERE did = ? AND state = ?",
        state.db_backend,
    ))
    .bind(did)
    .bind(OP_PREPARED)
    .fetch_one(&state.db)
    .await
    .map_err(|e| AppError::Internal(format!("failed to list prepared operations: {e}")))?;
    Ok(count > 0)
}

/// Whether the DID's one owner-added key has been claimed.
pub async fn owner_key_claimed(state: &AppState, did: &str) -> Result<bool, AppError> {
    let row: Option<(String,)> = crate::db::query_as(&adapt_sql(
        "SELECT did FROM happyview_owner_key_adds WHERE did = ?",
        state.db_backend,
    ))
    .bind(did)
    .fetch_optional(&state.db)
    .await
    .map_err(|e| AppError::Internal(format!("failed to read an owner's key claim: {e}")))?;
    Ok(row.is_some())
}

/// HappyView's own rotation key for `did`, and the `#atproto` and
/// `#atproto_kem` keys it published at genesis: what an undelegate restores.
pub async fn genesis_keys(
    state: &AppState,
    did: &str,
) -> Result<(String, Option<String>, Option<String>), AppError> {
    let known = known(state, did).await?;
    Ok((known.rotation_key, known.signing_key, known.kem_key))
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

/// Whether `did`'s rotation key may be exported now, without recording an
/// export. A caller checks this before spending anything on the export;
/// [`export_rotation_key`] checks again as it records one.
pub async fn check_export(state: &AppState, did: &str) -> Result<(), AppError> {
    known(state, did).await?;
    // Unsealed here too, so a key that can't be unsealed is found before
    // anything is spent on the export.
    rotation_key(state, did).await?;
    let since = (chrono::Utc::now() - chrono::Duration::days(1)).to_rfc3339();
    let (n,): (i64,) = crate::db::query_as(&adapt_sql(
        "SELECT COUNT(*) FROM happyview_event_logs WHERE event_type = ? AND subject = ? AND created_at > ?",
        state.db_backend,
    ))
    .bind(EVENT_EXPORT)
    .bind(did)
    .bind(since)
    .fetch_one(&state.db)
    .await
    .map_err(|e| AppError::Internal(format!("failed to count key exports: {e}")))?;
    if n >= EXPORTS_PER_DAY {
        return Err(rate_limited(86_400, EXPORTS_PER_DAY as u32));
    }
    Ok(())
}

/// Export HappyView's rotation key for `did`, as `actor_did`. The export is
/// counted and recorded in one transaction before the key is returned.
pub async fn export_rotation_key(
    state: &AppState,
    did: &str,
    actor_did: &str,
) -> Result<ExportedKey, AppError> {
    let key = rotation_key(state, did).await?;
    let public_key = public_did_key(&key);

    let backend = state.db_backend;
    let mut tx = crate::db::begin_write(&state.db, backend)
        .await
        .map_err(|e| AppError::Internal(format!("failed to start a transaction: {e}")))?;
    lock_did(&mut tx, backend, did).await?;
    let since = (chrono::Utc::now() - chrono::Duration::days(1)).to_rfc3339();
    let exports = count(
        &mut tx,
        backend,
        "SELECT COUNT(*) FROM happyview_event_logs WHERE event_type = ? AND subject = ? AND created_at > ?",
        &[EVENT_EXPORT, did, &since],
    )
    .await?;
    if exports >= EXPORTS_PER_DAY {
        return Err(rate_limited(86_400, EXPORTS_PER_DAY as u32));
    }
    crate::event_log::write_event(
        &mut *tx,
        &EventLog {
            event_type: EVENT_EXPORT.into(),
            severity: Severity::Warn,
            actor_did: Some(actor_did.to_string()),
            subject: Some(did.to_string()),
            detail: serde_json::json!({ "publicKey": public_key }),
        },
        backend,
    )
    .await
    .map_err(|e| AppError::Internal(format!("failed to record a key export: {e}")))?;
    tx.commit()
        .await
        .map_err(|e| AppError::Internal(format!("failed to record a key export: {e}")))?;

    let mut bytes = Zeroizing::new([0u8; 34]);
    bytes[..2].copy_from_slice(&P256_PRIV_MULTICODEC);
    {
        let mut private = key.to_bytes();
        bytes[2..].copy_from_slice(&private);
        zeroize::Zeroize::zeroize(private.as_mut_slice());
    }
    let private_key_multibase = Zeroizing::new(multibase::encode(
        multibase::Base::Base58Btc,
        bytes.as_slice(),
    ));
    Ok(ExportedKey {
        did: did.to_string(),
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
    const ADMIN: &str = "did:plc:admin";

    struct Fixture {
        state: AppState,
        plc: MockServer,
        did: String,
        genesis: serde_json::Value,
    }

    /// A space DID created here, on each test backend, whose directory log
    /// holds its genesis operation and which answers every later submission
    /// with `submit_status`.
    async fn fixtures(creator_key: Option<&str>, submit_status: u16) -> Vec<Fixture> {
        let mut out = Vec::new();
        for (pool, backend) in crate::test_support::test_pools().await {
            let state = crate::test_support::test_state_with_pool_on(pool, backend);
            out.push(fixture_on(state, creator_key, submit_status).await);
        }
        out
    }

    async fn fixture(creator_key: Option<&str>, submit_status: u16) -> Fixture {
        let state = crate::test_support::test_state_with_pool(
            crate::test_support::migrated_memory_pool().await,
        );
        fixture_on(state, creator_key, submit_status).await
    }

    async fn fixture_on(
        mut state: AppState,
        creator_key: Option<&str>,
        submit_status: u16,
    ) -> Fixture {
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
        log_is(&plc, &did, vec![(GENESIS_CID, genesis.clone())], 5).await;
        Fixture {
            state,
            plc,
            did,
            genesis,
        }
    }

    /// A lower `priority` answers ahead of a log mounted earlier.
    async fn log_is(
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

    fn add(key: &str) -> Edit {
        Edit::AddRotationKey {
            key: key.to_string(),
            position: None,
        }
    }

    fn aka(name: &str) -> Edit {
        Edit::Replace(Changes {
            also_known_as: Some(vec![format!("at://{name}")]),
            ..Default::default()
        })
    }

    async fn run(f: &Fixture, edit: &Edit, confirm: Confirmations) -> Result<Summary, AppError> {
        let prepared = prepare(&f.state, &f.did, edit, confirm).await?;
        commit(&f.state, ADMIN, prepared).await
    }

    async fn ops(f: &Fixture) -> Vec<String> {
        crate::db::query_as::<(String,)>(&adapt_sql(
            "SELECT state FROM happyview_space_plc_ops WHERE did = ? ORDER BY created_at",
            f.state.db_backend,
        ))
        .bind(&f.did)
        .fetch_all(&f.state.db)
        .await
        .unwrap()
        .into_iter()
        .map(|(s,)| s)
        .collect()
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
        for f in fixtures(None, 200).await {
            let theirs = other_key(9);
            let summary = run(&f, &add(&theirs), Confirmations::default())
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
            assert_eq!(ops(&f).await, vec!["published"]);

            let (event_type, detail): (String, String) = crate::db::query_as(&adapt_sql(
                "SELECT event_type, detail FROM happyview_event_logs WHERE subject = ? AND event_type = ?",
                f.state.db_backend,
            ))
            .bind(&f.did)
            .bind(EVENT_OPERATION)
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
    }

    #[tokio::test]
    async fn a_key_already_listed_is_not_added_twice() {
        let creator = other_key(7);
        let f = fixture(Some(&creator), 200).await;
        let err = prepare(&f.state, &f.did, &add(&creator), Confirmations::default())
            .await
            .err()
            .unwrap();
        assert!(matches!(err, AppError::Conflict(_)), "{err:?}");
    }

    #[tokio::test]
    async fn dropping_happyviews_key_needs_confirmation() {
        let f = fixture(None, 200).await;
        let edit = Edit::Replace(Changes {
            rotation_keys: Some(vec![other_key(9)]),
            ..Default::default()
        });
        let err = prepare(&f.state, &f.did, &edit, Confirmations::default())
            .await
            .err()
            .unwrap();
        assert!(matches!(err, AppError::BadRequest(_)), "{err:?}");

        let confirm = Confirmations {
            relinquish: true,
            ..Default::default()
        };
        let summary = run(&f, &edit, confirm).await.unwrap();
        assert!(summary.relinquishes);
        assert_eq!(submitted(&f.plc).await.len(), 1);
    }

    #[tokio::test]
    async fn moving_the_host_away_needs_its_warning_acknowledged() {
        let f = fixture(None, 200).await;
        let mut services = object(&f.genesis, "services");
        services.insert(
            "atproto_pds".into(),
            serde_json::json!({ "type": "AtprotoPersonalDataServer", "endpoint": "https://pds.example" }),
        );
        let edit = Edit::Replace(Changes {
            services: Some(services),
            ..Default::default()
        });
        let err = prepare(&f.state, &f.did, &edit, Confirmations::default())
            .await
            .err()
            .unwrap();
        assert!(matches!(err, AppError::BadRequest(_)), "{err:?}");
        let confirm = Confirmations {
            warnings: true,
            ..Default::default()
        };
        let summary = run(&f, &edit, confirm).await.unwrap();
        assert_eq!(summary.warnings.len(), 1, "{:?}", summary.warnings);
    }

    #[tokio::test]
    async fn an_update_that_changes_nothing_is_refused() {
        let f = fixture(None, 200).await;
        let err = prepare(
            &f.state,
            &f.did,
            &Edit::Replace(Changes::default()),
            Confirmations::default(),
        )
        .await
        .err()
        .unwrap();
        assert!(matches!(err, AppError::BadRequest(_)), "{err:?}");
    }

    #[tokio::test]
    async fn a_refused_submission_is_recorded_as_failed_and_surfaced() {
        let f = fixture(None, 400).await;
        let err = run(&f, &add(&other_key(9)), Confirmations::default())
            .await
            .unwrap_err();
        assert!(
            matches!(&err, AppError::XrpcError { code, .. } if *code == "PlcOperationRefused"),
            "{err:?}"
        );
        assert_eq!(ops(&f).await, vec!["failed"]);
        // A failed operation doesn't count toward the limit.
        check_limit(&f.state, &f.did).await.unwrap();
    }

    /// The stored operation, and its row made old enough to settle.
    async fn age_pending(f: &Fixture) -> serde_json::Value {
        let (signed,): (String,) = crate::db::query_as(&adapt_sql(
            "SELECT signed_op FROM happyview_space_plc_ops WHERE did = ? AND state = 'prepared'",
            f.state.db_backend,
        ))
        .bind(&f.did)
        .fetch_one(&f.state.db)
        .await
        .unwrap();
        crate::db::query(&adapt_sql(
            "UPDATE happyview_space_plc_ops SET updated_at = ? WHERE did = ?",
            f.state.db_backend,
        ))
        .bind((chrono::Utc::now() - chrono::Duration::minutes(10)).to_rfc3339())
        .bind(&f.did)
        .execute(&f.state.db)
        .await
        .unwrap();
        serde_json::from_str(&signed).unwrap()
    }

    fn is_pending(err: &AppError) -> bool {
        matches!(err, AppError::XrpcError { code, .. } if *code == "PlcOperationPending")
    }

    #[tokio::test]
    async fn a_lost_answer_is_pending_and_settled_from_the_log() {
        for f in fixtures(None, 503).await {
            let err = run(&f, &add(&other_key(9)), Confirmations::default())
                .await
                .unwrap_err();
            assert!(is_pending(&err), "{err:?}");
            assert_eq!(ops(&f).await, vec!["prepared"]);

            // While it may still be in flight, nothing else is signed for the DID,
            // and the caller is told so before anything is spent.
            let err = check_limit(&f.state, &f.did).await.unwrap_err();
            assert!(matches!(err, AppError::Conflict(_)), "{err:?}");

            // Once it's old enough to settle, and the directory's log shows it
            // was accepted after all, it counts as published.
            let signed = age_pending(&f).await;
            log_is(
                &f.plc,
                &f.did,
                vec![(GENESIS_CID, f.genesis.clone()), ("bafyreiadded", signed)],
                1,
            )
            .await;
            check_limit(&f.state, &f.did).await.unwrap();
            assert_eq!(ops(&f).await, vec!["published"]);
        }
    }

    #[tokio::test]
    async fn an_operation_that_never_arrived_is_submitted_again() {
        for f in fixtures(None, 503).await {
            assert!(
                run(&f, &add(&other_key(9)), Confirmations::default())
                    .await
                    .is_err()
            );
            let signed = age_pending(&f).await;
            // The directory answers now.
            Mock::given(method("POST"))
                .respond_with(ResponseTemplate::new(200))
                .with_priority(1)
                .mount(&f.plc)
                .await;
            check_limit(&f.state, &f.did).await.unwrap();
            assert_eq!(ops(&f).await, vec!["published"]);
            let sent = submitted(&f.plc).await;
            assert_eq!(sent.len(), 2, "submitted once more");
            assert_eq!(sent[1], signed, "the same signed operation");
        }
    }

    #[tokio::test]
    async fn an_operation_whose_answers_keep_getting_lost_is_given_up() {
        for f in fixtures(None, 503).await {
            assert!(
                run(&f, &add(&other_key(9)), Confirmations::default())
                    .await
                    .is_err()
            );
            for _ in 1..MAX_SUBMISSIONS {
                age_pending(&f).await;
                settle_prepared(&f.state, &f.did).await.unwrap();
            }
            assert_eq!(ops(&f).await, vec!["failed"]);
            assert_eq!(submitted(&f.plc).await.len() as i64, MAX_SUBMISSIONS);
            check_limit(&f.state, &f.did).await.unwrap();
        }
    }

    #[tokio::test]
    async fn an_operation_passed_by_the_dids_head_fails() {
        for f in fixtures(None, 503).await {
            assert!(
                run(&f, &add(&other_key(9)), Confirmations::default())
                    .await
                    .is_err()
            );
            age_pending(&f).await;
            let mut other = f.genesis.clone();
            other["prev"] = serde_json::json!(GENESIS_CID);
            other["sig"] = serde_json::json!("someone-elses");
            log_is(
                &f.plc,
                &f.did,
                vec![(GENESIS_CID, f.genesis.clone()), ("bafyreiother", other)],
                1,
            )
            .await;
            settle_prepared(&f.state, &f.did).await.unwrap();
            assert_eq!(ops(&f).await, vec!["failed"]);
        }
    }

    #[tokio::test]
    async fn an_operation_accepted_then_nullified_is_recorded_so() {
        for f in fixtures(None, 503).await {
            assert!(
                run(&f, &add(&other_key(9)), Confirmations::default())
                    .await
                    .is_err()
            );
            let signed = age_pending(&f).await;
            let entries = serde_json::json!([
                { "did": f.did, "cid": GENESIS_CID, "nullified": false,
                  "createdAt": "2026-12-01T00:00:00.000Z", "operation": f.genesis },
                { "did": f.did, "cid": "bafyreiadded", "nullified": true,
                  "createdAt": "2026-12-01T00:01:00.000Z", "operation": signed },
            ]);
            Mock::given(method("GET"))
                .and(path(format!("/{}/log/audit", f.did)))
                .respond_with(ResponseTemplate::new(200).set_body_json(entries))
                .with_priority(1)
                .mount(&f.plc)
                .await;
            settle_prepared(&f.state, &f.did).await.unwrap();
            assert_eq!(ops(&f).await, vec!["nullified"]);
        }
    }

    #[tokio::test]
    async fn an_operation_too_old_to_resubmit_is_given_up() {
        for f in fixtures(None, 503).await {
            assert!(
                run(&f, &add(&other_key(9)), Confirmations::default())
                    .await
                    .is_err()
            );
            age_pending(&f).await;
            crate::db::query(&adapt_sql(
                "UPDATE happyview_space_plc_ops SET created_at = ? WHERE did = ?",
                f.state.db_backend,
            ))
            .bind((chrono::Utc::now() - chrono::Duration::minutes(20)).to_rfc3339())
            .bind(&f.did)
            .execute(&f.state.db)
            .await
            .unwrap();
            settle_prepared(&f.state, &f.did).await.unwrap();
            assert_eq!(ops(&f).await, vec!["failed"]);
            assert_eq!(submitted(&f.plc).await.len(), 1, "not submitted again");

            let (detail,): (String,) = crate::db::query_as(&adapt_sql(
                "SELECT detail FROM happyview_event_logs WHERE event_type = ? AND subject = ?",
                f.state.db_backend,
            ))
            .bind(EVENT_SETTLED)
            .bind(&f.did)
            .fetch_one(&f.state.db)
            .await
            .unwrap();
            assert!(detail.contains("\"state\":\"failed\""), "{detail}");
        }
    }

    #[tokio::test]
    async fn two_settles_at_once_resubmit_an_operation_once() {
        for f in fixtures(None, 503).await {
            assert!(
                run(&f, &add(&other_key(9)), Confirmations::default())
                    .await
                    .is_err()
            );
            age_pending(&f).await;
            Mock::given(method("POST"))
                .respond_with(ResponseTemplate::new(200))
                .with_priority(1)
                .mount(&f.plc)
                .await;
            let (a, b) = tokio::join!(
                settle_prepared(&f.state, &f.did),
                settle_prepared(&f.state, &f.did),
            );
            a.unwrap();
            b.unwrap();
            assert_eq!(ops(&f).await, vec!["published"]);
            assert_eq!(submitted(&f.plc).await.len(), 2, "submitted again once");
        }
    }

    #[tokio::test]
    async fn a_published_owner_add_keeps_its_claim_whatever_settles_later() {
        let f = fixture(None, 200).await;
        let now = now_rfc3339();
        crate::db::query(
            "INSERT INTO happyview_space_plc_ops (id, did, prev, signed_op, summary, state, actor_did, created_at, updated_at) VALUES ('op', ?, 'p', '{}', '{}', 'prepared', ?, ?, ?)",
        )
        .bind(&f.did)
        .bind(ADMIN)
        .bind(&now)
        .bind(&now)
        .execute(&f.state.db)
        .await
        .unwrap();
        crate::db::query(
            "INSERT INTO happyview_owner_key_adds (did, op_id, intent_id, rotation_key, actor_did, created_at) VALUES (?, 'op', 'i', 'k', ?, ?)",
        )
        .bind(&f.did)
        .bind(ADMIN)
        .bind(&now)
        .execute(&f.state.db)
        .await
        .unwrap();
        set_op_state(&f.state, "op", OP_PUBLISHED).await.unwrap();
        set_op_state(&f.state, "op", OP_FAILED).await.unwrap();
        assert!(owner_key_claimed(&f.state, &f.did).await.unwrap());

        // A prepared one that fails does release it.
        crate::db::query("UPDATE happyview_space_plc_ops SET state = 'prepared' WHERE id = 'op'")
            .execute(&f.state.db)
            .await
            .unwrap();
        set_op_state(&f.state, "op", OP_FAILED).await.unwrap();
        assert!(!owner_key_claimed(&f.state, &f.did).await.unwrap());
    }

    #[tokio::test]
    async fn a_settled_operation_is_never_settled_again() {
        let f = fixture(None, 503).await;
        assert!(
            run(&f, &add(&other_key(9)), Confirmations::default())
                .await
                .is_err()
        );
        let (id,): (String,) = crate::db::query_as("SELECT id FROM happyview_space_plc_ops")
            .fetch_one(&f.state.db)
            .await
            .unwrap();
        set_op_state(&f.state, &id, OP_PUBLISHED).await.unwrap();
        set_op_state(&f.state, &id, OP_FAILED).await.unwrap();
        assert_eq!(ops(&f).await, vec!["published"]);
    }

    #[tokio::test]
    async fn a_dry_run_unseals_nothing() {
        let mut f = fixture(None, 200).await;
        f.state.config.token_encryption_key = None;
        let prepared = dry_run(
            &f.state,
            &f.did,
            &add(&other_key(9)),
            Confirmations::default(),
        )
        .await
        .unwrap();
        assert_eq!(prepared.summary.rotation_keys_added.len(), 1);
        assert!(commit(&f.state, ADMIN, prepared).await.is_err());
        // A real one needs the key.
        assert!(
            prepare(
                &f.state,
                &f.did,
                &add(&other_key(9)),
                Confirmations::default()
            )
            .await
            .is_err()
        );
    }

    #[tokio::test]
    async fn operations_on_one_did_are_rate_limited() {
        for f in fixtures(None, 200).await {
            for n in 0..OPS_PER_HOUR {
                run(
                    &f,
                    &aka(&format!("space{n}.example")),
                    Confirmations::default(),
                )
                .await
                .unwrap();
            }
            let err = check_limit(&f.state, &f.did).await.unwrap_err();
            assert!(matches!(err, AppError::RateLimited { .. }), "{err:?}");
            let err = run(&f, &aka("one-more.example"), Confirmations::default())
                .await
                .unwrap_err();
            assert!(matches!(err, AppError::RateLimited { .. }), "{err:?}");
        }
    }

    #[tokio::test]
    async fn nothing_is_signed_once_happyviews_key_is_gone() {
        let f = fixture(None, 200).await;
        let mut taken = f.genesis.clone();
        taken["rotationKeys"] = serde_json::json!([other_key(9)]);
        log_is(
            &f.plc,
            &f.did,
            vec![(GENESIS_CID, f.genesis.clone()), ("bafyreitaken", taken)],
            1,
        )
        .await;
        let view = view(&f.state, &f.did).await.unwrap();
        assert!(!view.happyview_can_sign);
        let err = prepare(
            &f.state,
            &f.did,
            &aka("x.example"),
            Confirmations::default(),
        )
        .await
        .err()
        .unwrap();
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
        for f in fixtures(None, 200).await {
            check_export(&f.state, &f.did).await.unwrap();
            let exported = export_rotation_key(&f.state, &f.did, ADMIN).await.unwrap();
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

            let (detail,): (String,) = crate::db::query_as(&adapt_sql(
                "SELECT detail FROM happyview_event_logs WHERE event_type = ? AND subject = ?",
                f.state.db_backend,
            ))
            .bind(EVENT_EXPORT)
            .bind(&f.did)
            .fetch_one(&f.state.db)
            .await
            .unwrap();
            assert!(!detail.contains(exported.private_key_multibase.as_str()));

            let err = check_export(&f.state, &f.did).await.unwrap_err();
            assert!(matches!(err, AppError::RateLimited { .. }), "{err:?}");
            let err = export_rotation_key(&f.state, &f.did, ADMIN)
                .await
                .unwrap_err();
            assert!(matches!(err, AppError::RateLimited { .. }), "{err:?}");
        }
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
        let prepared = prepare(&state, &did, &add(&theirs), Confirmations::default())
            .await
            .unwrap();
        commit(&state, ADMIN, prepared).await.unwrap();
        let after = super::view(&state, &did).await.unwrap();
        assert_eq!(after.rotation_keys[0].key, theirs);
        assert_eq!(after.rotation_keys[1].holder, KeyHolder::Happyview);

        // A second update chains on the first.
        let prepared = prepare(
            &state,
            &did,
            &aka("forum.example"),
            Confirmations::default(),
        )
        .await
        .unwrap();
        commit(&state, ADMIN, prepared).await.unwrap();
        let after = super::view(&state, &did).await.unwrap();
        assert_eq!(after.also_known_as, vec!["at://forum.example"]);

        // A stale operation is refused by the directory, and reported as such.
        let stale = Prepared {
            did: did.clone(),
            prev: after.head_cid.clone(),
            signed: serde_json::json!({ "type": "plc_operation", "prev": GENESIS_CID, "sig": "x" }),
            dry_run: false,
            summary: Summary::default(),
        };
        let err = commit(&state, ADMIN, stale).await.unwrap_err();
        assert!(
            matches!(&err, AppError::XrpcError { code, .. } if *code == "PlcOperationRefused"),
            "{err:?}"
        );
    }

    #[test]
    fn the_summary_names_what_changes() {
        let known = Known {
            rotation_key: "b".into(),
            creator_rotation_key: None,
            signing_key: Some("k1".into()),
            kem_key: Some("k2".into()),
        };
        let before = serde_json::json!({
            "rotationKeys": ["a", "b"],
            "verificationMethods": { "atproto": "k1", "atproto_kem": "k2" },
            "services": { "atproto_pds": { "endpoint": "https://hv.example" } },
            "alsoKnownAs": [],
        });
        let after = serde_json::json!({
            "rotationKeys": ["c", "b", "a"],
            "verificationMethods": { "atproto": "k3", "atproto_kem": "k2" },
            "services": { "atproto_pds": { "endpoint": "https://new" } },
            "alsoKnownAs": [],
        });
        let s = summarize(&before, &after, &known, "https://hv.example/");
        assert_eq!(s.rotation_keys_added, vec!["c"]);
        assert!(s.rotation_keys_removed.is_empty());
        assert!(s.rotation_keys_reordered);
        assert_eq!(s.verification_methods_changed, vec!["atproto"]);
        assert_eq!(s.services_changed, vec!["atproto_pds"]);
        assert!(!s.also_known_as_changed);
        assert!(!s.relinquishes);
        assert_eq!(s.warnings.len(), 2, "{:?}", s.warnings);

        // The names earlier syncers look up warn the same way.
        let legacy_before = serde_json::json!({
            "rotationKeys": ["b"],
            "verificationMethods": { "atproto": "k1", "atproto_space": "k1" },
            "services": { "atproto_space_host": { "endpoint": "https://hv.example" } },
        });
        let legacy_after = serde_json::json!({
            "rotationKeys": ["b"],
            "verificationMethods": { "atproto": "k1" },
            "services": {},
        });
        let s = summarize(&legacy_before, &legacy_after, &known, "https://hv.example");
        assert_eq!(s.warnings.len(), 2, "{:?}", s.warnings);
        assert!(summarize(&before, &before, &known, "https://hv.example").is_empty());
        assert!(
            summarize(
                &before,
                &serde_json::json!({ "rotationKeys": ["a"] }),
                &known,
                ""
            )
            .relinquishes
        );
    }
}
