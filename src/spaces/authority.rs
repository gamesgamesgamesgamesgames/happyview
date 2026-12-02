//! A space's own did:plc.
//!
//! Proposal 0016 resolves a space authority like any account: its
//! `#atproto_pds` service is the space host, and its `#atproto` key signs the
//! space's credentials and any service auth sent as the authority. A space
//! anchored on a user's DID can therefore be hosted only by that user's PDS, so
//! every space this instance creates gets a DID of its own, whose
//! `#atproto_pds` names this instance.
//!
//! Its genesis operation lists HappyView's rotation key, and ahead of it any
//! rotation key the creator supplied. A key earlier in the list can nullify an
//! operation signed by a later one for 72 hours, so a creator holding one can
//! move the space to another host without this instance's cooperation, and
//! undo anything this instance signed.
//!
//! The DID also publishes `#atproto_kem`, because the authority has a space
//! repo of its own (for published policy and member records) and this instance
//! is its repo host.
//!
//! For syncers written before the Oct 29 text, the DID also publishes its
//! `#atproto` key a second time as `#atproto_space`, and this instance as
//! `#atproto_space_host`: that revision found a space's host and the key its
//! credentials are signed with under those names.

use p256::ecdsa::SigningKey;
use rand::Rng;

use crate::AppState;
use crate::db::{DatabaseBackend, adapt_sql, now_rfc3339};
use crate::error::AppError;
use crate::plugin::encryption::Keyring;

/// The `kid` of everything signed with an authority's `#atproto` key.
pub const SIGNING_KID: &str = "#atproto";

/// The verification method under which simplespace syncers find the key a
/// space's credentials are signed with. A space DID publishes its `#atproto`
/// key under this name too.
pub const LEGACY_SIGNING_METHOD: &str = "atproto_space";

/// The `kid` of a credential issued to a simplespace client.
pub const LEGACY_SIGNING_KID: &str = "#atproto_space";

/// The service under which simplespace clients find a space's host.
pub const LEGACY_HOST_SERVICE: &str = "atproto_space_host";

/// Stored and signed, not yet accepted by the directory.
const PLC_PREPARED: &str = "prepared";
/// Accepted by the directory.
const PLC_PUBLISHED: &str = "published";
/// Created by a `happyview test` run, which has no directory to publish to.
const PLC_LOCAL: &str = "local";

/// Create and publish the DID for the space `creator_did` is about to create
/// with `space_type` and `skey`, returning it.
///
/// One DID belongs to each (creator, type, key). A DID left `prepared` by a
/// submission that failed is submitted again with its stored operation, and
/// the DID of a deleted space is reused, so a recreated space has the address
/// its members' records name. The keys and the signed genesis operation are
/// stored before the operation is submitted, and a failed submission fails the
/// call, so no space is created on a DID the directory does not know.
///
/// Public so `tests/spaces_reference_interop.rs` can publish a space DID
/// the reference PDS resolves; the space routes are its real callers.
#[doc(hidden)]
pub async fn create(
    state: &AppState,
    creator_did: &str,
    space_type: &str,
    skey: &str,
    creator_rotation_key: Option<&str>,
) -> Result<String, AppError> {
    let keyring = state.config.keyring().ok_or_else(|| {
        AppError::ServerMisconfigured(
            "TOKEN_ENCRYPTION_KEY is required to create a space: it seals the space's keys".into(),
        )
    })?;
    // A `happyview test` run has no PLC directory (its configuration blanks
    // PLC_URL), so there the DID is created and stored but not published.
    let publish = state.test.is_none();
    if publish {
        check_publishable(&state.config.plc_url, &state.config.public_url)?;
    }

    let existing: Option<(String, String, String, Option<String>)> = crate::db::query_as(&adapt_sql(
        "SELECT did, genesis_op, plc_state, creator_rotation_key FROM happyview_space_authorities \
         WHERE created_by = ? AND space_type = ? AND skey = ?",
        state.db_backend,
    ))
    .bind(creator_did)
    .bind(space_type)
    .bind(skey)
    .fetch_optional(&state.db)
    .await
    .map_err(|e| AppError::Internal(format!("failed to look up a space DID: {e}")))?;

    let reused = existing.is_some();
    let (did, signed, plc_state) = match existing {
        Some((did, genesis_op, plc_state, stored_rotation_key)) => {
            if creator_rotation_key.is_some()
                && creator_rotation_key != stored_rotation_key.as_deref()
            {
                return Err(AppError::Conflict(
                    "this space's DID already exists, with a different rotation key".into(),
                ));
            }
            let signed: serde_json::Value = serde_json::from_str(&genesis_op).map_err(|e| {
                AppError::Internal(format!("a stored genesis operation is unreadable: {e}"))
            })?;
            (did, signed, plc_state)
        }
        None => {
            let (did, signed) = prepare(
                state,
                &keyring,
                creator_did,
                space_type,
                skey,
                creator_rotation_key,
            )
            .await?;
            (did, signed, PLC_PREPARED.to_string())
        }
    };

    // Creating a deleted space again takes its DID back out of deletion.
    if reused {
        crate::db::query(&adapt_sql(
            "UPDATE happyview_space_authorities SET deleted_at = NULL WHERE did = ?",
            state.db_backend,
        ))
        .bind(&did)
        .execute(&state.db)
        .await
        .map_err(|e| AppError::Internal(format!("failed to reuse a space DID: {e}")))?;
    }
    if plc_state == PLC_PUBLISHED || (!publish && plc_state == PLC_LOCAL) {
        return Ok(did);
    }
    if publish {
        // A row left `prepared` may name a DID the directory already holds:
        // the answer to its submission was lost, or a concurrent create got
        // there first. The directory refuses a second genesis for a DID, so
        // its log is asked first, and again when a submission is refused.
        let already = reused && in_directory(state, &did, &signed).await;
        if !already
            && let Err(e) =
                crate::plc::submit_operation(&state.http, &state.config.plc_url, &did, &signed)
                    .await
            && !in_directory(state, &did, &signed).await
        {
            return Err(e);
        }
    }
    crate::db::query(&adapt_sql(
        "UPDATE happyview_space_authorities SET plc_state = ?, updated_at = ? WHERE did = ?",
        state.db_backend,
    ))
    .bind(if publish { PLC_PUBLISHED } else { PLC_LOCAL })
    .bind(now_rfc3339())
    .bind(&did)
    .execute(&state.db)
    .await
    .map_err(|e| AppError::Internal(format!("failed to record a space DID as published: {e}")))?;

    Ok(did)
}

/// Mark the space DID `did`'s space (`space_type`, `skey`) deleted. A space
/// anchored on its creator's DID has no such row, and nothing is marked.
pub async fn mark_deleted(
    executor: impl sqlx::Executor<'_, Database = sqlx::Any>,
    backend: DatabaseBackend,
    did: &str,
    space_type: &str,
    skey: &str,
) -> Result<(), AppError> {
    crate::db::query(&adapt_sql(
        "UPDATE happyview_space_authorities SET deleted_at = ? \
         WHERE did = ? AND space_type = ? AND skey = ?",
        backend,
    ))
    .bind(now_rfc3339())
    .bind(did)
    .bind(space_type)
    .bind(skey)
    .execute(executor)
    .await
    .map_err(|e| AppError::Internal(format!("failed to mark a space DID deleted: {e}")))?;
    Ok(())
}

/// Whether `did` is the DID of the space (`space_type`, `skey`), created here
/// and since deleted. A space that was never created here, or whose creation
/// didn't complete, isn't.
pub async fn deleted_here(
    state: &AppState,
    did: &str,
    space_type: &str,
    skey: &str,
) -> Result<bool, AppError> {
    let row: Option<(String,)> = crate::db::query_as(&adapt_sql(
        "SELECT did FROM happyview_space_authorities \
         WHERE did = ? AND space_type = ? AND skey = ? AND deleted_at IS NOT NULL",
        state.db_backend,
    ))
    .bind(did)
    .bind(space_type)
    .bind(skey)
    .fetch_optional(&state.db)
    .await
    .map_err(|e| AppError::Internal(format!("failed to look up a space DID: {e}")))?;
    Ok(row.is_some())
}

/// Whether the directory's log for `did` holds `signed`. A log that cannot be
/// read counts as not holding it.
async fn in_directory(state: &AppState, did: &str, signed: &serde_json::Value) -> bool {
    match crate::plc::fetch_operation_log(&state.http, &state.config.plc_url, did).await {
        Ok(Some(ops)) => ops.iter().any(|op| op["sig"] == signed["sig"]),
        Ok(None) => false,
        Err(e) => {
            tracing::warn!(did, error = %e, "could not read a space DID's log");
            false
        }
    }
}

/// Generate the keys and genesis operation for a new space DID, and store them
/// as `prepared`. A concurrent create of the same space loses on the table's
/// (creator, type, key) constraint, as a conflict.
async fn prepare(
    state: &AppState,
    keyring: &Keyring,
    creator_did: &str,
    space_type: &str,
    skey: &str,
    creator_rotation_key: Option<&str>,
) -> Result<(String, serde_json::Value), AppError> {
    let signing = random_key()?;
    let kem = random_key()?;
    let rotation = random_key()?;

    let mut rotation_keys: Vec<String> = creator_rotation_key
        .map(str::to_owned)
        .into_iter()
        .collect();
    rotation_keys.push(did_key(&rotation)?);
    let params = happyview_plc::PlcGenesisParams {
        rotation_keys,
        verification_methods: std::collections::BTreeMap::from([
            ("atproto".to_string(), did_key(&signing)?),
            ("atproto_kem".to_string(), did_key(&kem)?),
            // The same key, under the name simplespace syncers look up.
            (LEGACY_SIGNING_METHOD.to_string(), did_key(&signing)?),
        ]),
        also_known_as: vec![],
        service_entries: vec![
            (
                "atproto_pds".into(),
                "AtprotoPersonalDataServer".into(),
                state.config.public_url.clone(),
            ),
            (
                LEGACY_HOST_SERVICE.into(),
                "AtprotoSpaceHost".into(),
                state.config.public_url.clone(),
            ),
        ],
    };
    // A creator key that is not a P-256 or secp256k1 did:key fails here, as a
    // bad request naming the key.
    let signed =
        happyview_plc::sign_operation(&happyview_plc::build_unsigned_genesis(&params), &rotation)?;
    let did = happyview_plc::derive_did(&signed)?;

    let seal = |key: &SigningKey| {
        crate::plugin::encryption::encrypt(keyring.current(), &key.to_bytes())
            .map_err(|e| AppError::Internal(format!("failed to seal a space key: {e}")))
    };
    let now = now_rfc3339();
    crate::db::query(&adapt_sql(
        "INSERT INTO happyview_space_authorities \
         (did, signing_key_enc, kem_key_enc, rotation_key_enc, creator_rotation_key, genesis_op, plc_state, created_by, space_type, skey, created_at, updated_at) \
         VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
        state.db_backend,
    ))
    .bind(&did)
    .bind(seal(&signing)?)
    .bind(seal(&kem)?)
    .bind(seal(&rotation)?)
    .bind(creator_rotation_key)
    .bind(signed.to_string())
    .bind(PLC_PREPARED)
    .bind(creator_did)
    .bind(space_type)
    .bind(skey)
    .bind(&now)
    .bind(&now)
    .execute(&state.db)
    .await
    .map_err(|e| match e.as_database_error().map(|d| d.is_unique_violation()) {
        Some(true) => AppError::Conflict("You already have a space with this type and key".into()),
        _ => AppError::Internal(format!("failed to store a space's keys: {e}")),
    })?;

    Ok((did, signed))
}

/// Refuse to publish a DID to plc.directory that names an address only this
/// machine can reach. A did:plc is permanent, so a development instance would
/// leave one behind for every space it creates.
fn check_publishable(plc_url: &str, public_url: &str) -> Result<(), AppError> {
    if plc_url.is_empty() {
        return Err(AppError::ServerMisconfigured(
            "PLC_URL is required to create a space: each space gets its own did:plc".into(),
        ));
    }
    let public_directory = url::Url::parse(plc_url)
        .ok()
        .and_then(|u| {
            u.host_str()
                .map(|h| h.eq_ignore_ascii_case("plc.directory"))
        })
        .unwrap_or(false);
    if !public_directory {
        return Ok(());
    }
    let reachable = url::Url::parse(public_url).ok().is_some_and(|u| {
        u.scheme() == "https"
            && match u.host() {
                Some(url::Host::Domain(host)) => {
                    let host = host.to_ascii_lowercase();
                    host != "localhost" && !host.ends_with(".localhost")
                }
                Some(url::Host::Ipv4(ip)) => {
                    // 100.64.0.0/10, carrier-grade NAT space.
                    let shared = ip.octets()[0] == 100 && (ip.octets()[1] & 0xc0) == 64;
                    !(ip.is_loopback()
                        || ip.is_private()
                        || ip.is_link_local()
                        || ip.is_unspecified()
                        || shared)
                }
                Some(url::Host::Ipv6(ip)) => {
                    !(ip.is_loopback()
                        || ip.is_unspecified()
                        || ip.is_unique_local()
                        || ip.is_unicast_link_local())
                }
                None => false,
            }
    });
    if reachable {
        Ok(())
    } else {
        Err(AppError::ServerMisconfigured(format!(
            "creating a space publishes a permanent did:plc naming PUBLIC_URL ({public_url}) as its host, \
             and plc.directory would keep one for every space this instance creates; \
             set PUBLIC_URL to the instance's public https address, or PLC_URL to a local PLC directory"
        )))
    }
}

/// Whether this instance hosts a space whose DID it created.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Hosting {
    /// As always: this instance is the space's host.
    Hosted,
    /// The space is moving to another PDS. This instance is still its host,
    /// and still signs as its DID, but takes no writes.
    HandingOff,
    /// The space's DID names another PDS, which hosts it. This instance is
    /// only its managing app: it signs nothing as the space's DID.
    Delegated,
}

impl Hosting {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Hosted => "hosted",
            Self::HandingOff => "handing_off",
            Self::Delegated => "delegated",
        }
    }

    pub fn parse(value: &str) -> Self {
        match value {
            "handing_off" => Self::HandingOff,
            "delegated" => Self::Delegated,
            _ => Self::Hosted,
        }
    }
}

/// The error for anything that would act as the host or authority of a space
/// this instance has handed to another PDS.
pub fn space_delegated() -> AppError {
    AppError::XrpcError {
        status: axum::http::StatusCode::BAD_REQUEST,
        code: "SpaceMoved",
        message: "this space is now hosted by another PDS; resolve its DID to find it".into(),
    }
}

/// How this instance hosts the space DID `did`, or `None` when `did` isn't a
/// space DID it created and published.
pub(crate) async fn hosting(
    pool: &sqlx::AnyPool,
    backend: DatabaseBackend,
    did: &str,
) -> Result<Option<Hosting>, AppError> {
    let row: Option<(String,)> = crate::db::query_as(&adapt_sql(
        "SELECT hosting FROM happyview_space_authorities WHERE did = ? AND plc_state IN ('published', 'local')",
        backend,
    ))
    .bind(did)
    .fetch_optional(pool)
    .await
    .map_err(|e| AppError::Internal(format!("failed to look up a space DID: {e}")))?;
    Ok(row.map(|(h,)| Hosting::parse(&h)))
}

/// How this instance hosts `space`. A space not on a DID this instance
/// created (one anchored on its creator's DID, or the instance's) is hosted
/// here as always.
pub(crate) async fn space_hosting(
    pool: &sqlx::AnyPool,
    backend: DatabaseBackend,
    space: &crate::spaces::types::Space,
) -> Result<Hosting, AppError> {
    Ok(hosting(pool, backend, &space.authority_did)
        .await?
        .unwrap_or(Hosting::Hosted))
}

/// The `#atproto` signing key of a space DID this instance holds, or `None`
/// when `did` is not one: a space created before space DIDs existed, anchored
/// on the instance's DID or its creator's.
///
/// A space handed to another PDS is refused with [`space_delegated`], never
/// answered `None`: a caller must not fall back to another key for it.
pub(crate) async fn signing_key(
    pool: &sqlx::AnyPool,
    backend: DatabaseBackend,
    keyring: &Keyring,
    did: &str,
) -> Result<Option<SigningKey>, AppError> {
    let row: Option<(Vec<u8>, String)> = crate::db::query_as(&adapt_sql(
        "SELECT signing_key_enc, hosting FROM happyview_space_authorities WHERE did = ? AND plc_state IN ('published', 'local')",
        backend,
    ))
    .bind(did)
    .fetch_optional(pool)
    .await
    .map_err(|e| AppError::Internal(format!("failed to look up a space's signing key: {e}")))?;
    let Some((sealed, hosting)) = row else {
        return Ok(None);
    };
    if Hosting::parse(&hosting) == Hosting::Delegated {
        return Err(space_delegated());
    }
    let bytes = keyring
        .decrypt(&sealed)
        .map_err(|e| AppError::Internal(format!("failed to unseal a space's signing key: {e}")))?;
    SigningKey::from_slice(&bytes)
        .map(Some)
        .map_err(|e| AppError::Internal(format!("invalid space signing key: {e}")))
}

/// The `#atproto_kem` private key of a space DID this instance holds, or
/// `None` when `did` is not one. A repo host MACs the commits and records of
/// that DID's repo with it. Refused with [`space_delegated`] for a space handed
/// to another PDS.
pub(crate) async fn kem_key(
    pool: &sqlx::AnyPool,
    backend: DatabaseBackend,
    keyring: Option<&Keyring>,
    did: &str,
) -> Result<Option<p256::SecretKey>, AppError> {
    let row: Option<(Vec<u8>, String)> = crate::db::query_as(&adapt_sql(
        "SELECT kem_key_enc, hosting FROM happyview_space_authorities WHERE did = ? AND plc_state IN ('published', 'local')",
        backend,
    ))
    .bind(did)
    .fetch_optional(pool)
    .await
    .map_err(|e| AppError::Internal(format!("failed to look up a space's KEM key: {e}")))?;
    let Some((sealed, hosting)) = row else {
        return Ok(None);
    };
    // The other PDS holds the DID's KEM key now.
    if Hosting::parse(&hosting) == Hosting::Delegated {
        return Err(space_delegated());
    }
    let keyring = keyring.ok_or_else(|| {
        AppError::Internal("TOKEN_ENCRYPTION_KEY is required to unseal a space's KEM key".into())
    })?;
    let bytes = keyring
        .decrypt(&sealed)
        .map_err(|e| AppError::Internal(format!("failed to unseal a space's KEM key: {e}")))?;
    p256::SecretKey::from_slice(&bytes)
        .map(Some)
        .map_err(|e| AppError::Internal(format!("invalid space KEM key: {e}")))
}

/// Whether `did` is a space DID this instance holds. A DID still `prepared`
/// names no space, so it does not count.
pub(crate) async fn holds(
    pool: &sqlx::AnyPool,
    backend: DatabaseBackend,
    did: &str,
) -> Result<bool, AppError> {
    let row: Option<(String,)> = crate::db::query_as(&adapt_sql(
        "SELECT did FROM happyview_space_authorities WHERE did = ? AND plc_state IN ('published', 'local')",
        backend,
    ))
    .bind(did)
    .fetch_optional(pool)
    .await
    .map_err(|e| AppError::Internal(format!("failed to look up a space DID: {e}")))?;
    Ok(row.is_some())
}

/// Service auth signed as a space's own DID, for a call the authority makes:
/// a managing-app check, a credential revocation, a deletion notice, a
/// forwarded write notification. `None` when `authority_did` is not a space
/// DID this instance holds; the caller then falls back to how it signs for a
/// space created before space DIDs existed.
pub(crate) async fn mint_service_auth(
    pool: &sqlx::AnyPool,
    backend: DatabaseBackend,
    keyring: &Keyring,
    authority_did: &str,
    aud: &str,
    lxm: &str,
) -> Result<Option<String>, AppError> {
    match signing_key(pool, backend, keyring, authority_did).await? {
        Some(key) => {
            crate::auth::service_auth::sign_service_auth(&key, authority_did, aud, lxm).map(Some)
        }
        None => Ok(None),
    }
}

/// Service auth for the calls a space created before space DIDs existed signs
/// as this instance: deletion notices, forwarded write notifications,
/// revocations and webhook deliveries. A space on its own DID signs them as
/// that DID.
#[allow(clippy::too_many_arguments)]
pub(crate) async fn mint_service_auth_or_instance(
    pool: &sqlx::AnyPool,
    backend: DatabaseBackend,
    keyring: &Keyring,
    public_url: &str,
    authority_did: &str,
    aud: &str,
    lxm: &str,
) -> Result<String, AppError> {
    if let Some(token) = mint_service_auth(pool, backend, keyring, authority_did, aud, lxm).await? {
        return Ok(token);
    }
    crate::auth::service_auth::mint_service_auth(pool, backend, keyring, public_url, aud, lxm).await
}

pub(crate) fn random_key() -> Result<SigningKey, AppError> {
    let mut bytes = [0u8; 32];
    rand::rng().fill_bytes(&mut bytes);
    let key = SigningKey::from_slice(&bytes)
        .map_err(|e| AppError::Internal(format!("failed to generate a space key: {e}")));
    // The key holds its own copy; the seed isn't left on the stack.
    bytes.fill(0);
    std::hint::black_box(&bytes);
    key
}

fn did_key(key: &SigningKey) -> Result<String, AppError> {
    Ok(happyview_plc::private_key_to_did_key(&key.to_bytes())?)
}

#[cfg(test)]
mod tests {
    use super::check_publishable;

    /// The (creator, type, key) constraint is what settles two creates that
    /// both found no DID for the space: the second is a conflict.
    #[tokio::test]
    async fn a_second_did_for_one_space_is_a_conflict() {
        let state = crate::test_support::test_state_with_pool(
            crate::test_support::migrated_memory_pool().await,
        );
        let keyring = state.config.keyring().unwrap();
        super::prepare(
            &state,
            &keyring,
            "did:plc:creator",
            "com.example.chat",
            "general",
            None,
        )
        .await
        .unwrap();
        let err = super::prepare(
            &state,
            &keyring,
            "did:plc:creator",
            "com.example.chat",
            "general",
            None,
        )
        .await
        .unwrap_err();
        assert!(
            matches!(err, crate::error::AppError::Conflict(_)),
            "{err:?}"
        );
    }

    #[tokio::test]
    async fn a_delegated_space_dids_keys_are_refused_not_missing() {
        let state = crate::test_support::test_state_with_pool(
            crate::test_support::migrated_memory_pool().await,
        );
        let keyring = state.config.keyring().unwrap();
        let (did, _) = super::prepare(&state, &keyring, "did:plc:c", "com.example.chat", "g", None)
            .await
            .unwrap();
        crate::db::query("UPDATE happyview_space_authorities SET plc_state = 'published'")
            .execute(&state.db)
            .await
            .unwrap();
        for hosting in ["hosted", "handing_off"] {
            crate::db::query("UPDATE happyview_space_authorities SET hosting = ?")
                .bind(hosting)
                .execute(&state.db)
                .await
                .unwrap();
            assert!(
                super::signing_key(&state.db, state.db_backend, &keyring, &did)
                    .await
                    .unwrap()
                    .is_some(),
                "{hosting}"
            );
            assert!(
                super::kem_key(&state.db, state.db_backend, Some(&keyring), &did)
                    .await
                    .unwrap()
                    .is_some(),
                "{hosting}"
            );
        }
        crate::db::query("UPDATE happyview_space_authorities SET hosting = 'delegated'")
            .execute(&state.db)
            .await
            .unwrap();
        let is_moved = |e: crate::error::AppError| matches!(e, crate::error::AppError::XrpcError { code, .. } if code == "SpaceMoved");
        assert!(is_moved(
            super::signing_key(&state.db, state.db_backend, &keyring, &did)
                .await
                .unwrap_err()
        ));
        assert!(is_moved(
            super::kem_key(&state.db, state.db_backend, Some(&keyring), &did)
                .await
                .unwrap_err()
        ));
        // Still a DID this instance created, for routing to recognise.
        assert!(
            super::holds(&state.db, state.db_backend, &did)
                .await
                .unwrap()
        );
        assert_eq!(
            super::hosting(&state.db, state.db_backend, &did)
                .await
                .unwrap(),
            Some(super::Hosting::Delegated)
        );
        // mint_service_auth propagates the refusal; it never falls back.
        assert!(
            super::mint_service_auth_or_instance(
                &state.db,
                state.db_backend,
                &keyring,
                "https://hv.example",
                &did,
                "did:web:x",
                "com.example.m"
            )
            .await
            .is_err()
        );
    }

    #[test]
    fn plc_directory_needs_a_public_https_address() {
        for public_url in [
            "http://127.0.0.1:3000",
            "http://localhost:3000",
            "https://localhost",
            "https://happyview.localhost",
            "https://10.0.0.5",
            "https://[::1]",
            "https://[fd12:3456::1]",
            "https://[fe80::1]",
            "https://100.64.0.1",
            "https://100.127.255.254",
            "http://hv.example.com",
        ] {
            assert!(
                check_publishable("https://plc.directory", public_url).is_err(),
                "{public_url}"
            );
        }
        check_publishable("https://plc.directory", "https://hv.example.com").unwrap();
        check_publishable("https://plc.directory", "https://100.128.0.1").unwrap();
        check_publishable("https://plc.directory", "https://[2001:db8::1]").unwrap();
    }

    #[test]
    fn another_directory_takes_any_address() {
        check_publishable("http://127.0.0.1:2582", "http://127.0.0.1:0").unwrap();
        assert!(check_publishable("", "https://hv.example.com").is_err());
    }
}
