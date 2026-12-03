use atrium_api::agent::Agent;
use atrium_api::types::Unknown;
use axum::{
    Json, Router,
    extract::{Query, State},
    http::{StatusCode, header},
    response::IntoResponse,
    routing::{get, post},
};
use axum_extra::extract::cookie::{Key, SignedCookieJar};
use rand::Rng;
use serde::Deserialize;

use crate::admin::auth::UserAuth;
use crate::admin::permissions::Permission;
use crate::auth::COOKIE_NAME;
use crate::auth::middleware::PageClaims;
use crate::event_log::{EventLog, Severity, log_event};
use crate::service_identity::{self, IdentityMode};
use crate::{AppState, error::AppError};

pub(crate) fn is_pds_session_expired(err: &impl std::fmt::Display) -> bool {
    let msg = err.to_string();
    msg.contains("invalid_token") || msg.contains("expired") || msg.contains("revoked")
}

/// The result of a call whose lexicon has no output, read as success when the
/// PDS answered 2xx with a body anyway.
///
/// atrium decodes a 2xx `application/json` body against the method's output.
/// With no output declared, `{}` or an empty body fails to decode, and a body
/// that decodes is reported as an unexpected type. Both happen only after a
/// 2xx, so the call succeeded. Errors the PDS returned are kept. Encoding the
/// request fails with the same JSON error, so callers check it first with
/// [`encode_input`].
pub(crate) fn ignore_unexpected_output<E: std::fmt::Debug>(
    result: Result<(), atrium_xrpc::Error<E>>,
) -> Result<(), atrium_xrpc::Error<E>> {
    match result {
        Err(atrium_xrpc::Error::SerdeJson(_)) | Err(atrium_xrpc::Error::UnexpectedResponseType) => {
            Ok(())
        }
        other => other,
    }
}

/// Encode a request body as atrium will, so an encoding failure is reported
/// before the call. atrium raises it as the same JSON error as a response it
/// can't decode, which [`ignore_unexpected_output`] reads as success: checked
/// here first, that can only be a response.
pub(crate) fn encode_input<T: serde::Serialize>(input: &T) -> Result<(), AppError> {
    serde_json::to_vec(input)
        .map(|_| ())
        .map_err(|e| AppError::Internal(format!("failed to encode the request: {e}")))
}

fn pds_reauth_error() -> AppError {
    AppError::Auth(
        "Your PDS session has expired or been revoked. \
         Use the Re-authenticate button on the Service Identity page to sign in again."
            .into(),
    )
}

/// Note that a PLC operation code was asked for (`true`) or used (`false`),
/// so a reloaded setup page knows whether one is waiting. Best effort: the
/// note only spares the operator a second email.
pub(crate) async fn set_plc_code_requested(state: &AppState, requested: bool) {
    let at = requested.then(crate::db::now_rfc3339);
    let sql = crate::db::adapt_sql(
        "UPDATE happyview_service_identity SET plc_code_requested_at = ? WHERE id = 1",
        state.db_backend,
    );
    if let Err(e) = crate::db::query(&sql).bind(at).execute(&state.db).await {
        tracing::warn!("could not note the PLC code request: {e}");
    }
}

pub(crate) async fn require_setup_incomplete(state: &AppState) -> Result<(), AppError> {
    let status = service_identity::get_setup_status(&state.db, state.db_backend).await?;
    if status.setup_complete {
        return Err(AppError::Forbidden("setup is already complete".into()));
    }
    Ok(())
}

/// The signed cookie naming who began verifying the attached account: the
/// user `attach-auth/confirm` returns the session to.
pub const ATTACH_SIGNER_COOKIE: &str = "hv_attach_signer";

/// How long the confirm step has, in seconds, after the attached account
/// signs in. The note carries when it runs out, so the server holds to it
/// whatever the browser keeps.
const ATTACH_SIGNER_TTL_SECS: i64 = 15 * 60;

/// What the note's value starts with. A signed value is only ever read as a
/// note when it says it is one.
const ATTACH_SIGNER_PREFIX: &str = "attach-signer:";

/// The note's value: who to return to, for which attached account, until
/// when.
pub fn attach_signer_note(signer: &str, attached: &str, expires: i64) -> String {
    format!("{ATTACH_SIGNER_PREFIX}{signer} {attached} {expires}")
}

/// The user a note returns to, when it is a note, for `attached`, and
/// current at `now`.
fn read_attach_signer_note(value: &str, attached: &str, now: i64) -> Option<String> {
    let rest = value.strip_prefix(ATTACH_SIGNER_PREFIX)?;
    let mut parts = rest.split(' ');
    let (signer, for_account, expires) = (parts.next()?, parts.next()?, parts.next()?);
    if parts.next().is_some() || signer.is_empty() || for_account != attached {
        return None;
    }
    let expires: i64 = expires.parse().ok()?;
    (expires > now).then(|| signer.to_string())
}

/// `jar` without the note.
pub(crate) fn clear_attach_signer(jar: SignedCookieJar<Key>) -> SignedCookieJar<Key> {
    let mut spent = axum_extra::extract::cookie::Cookie::from(ATTACH_SIGNER_COOKIE);
    spent.set_path("/");
    jar.remove(spent)
}

/// At a sign-in that reaches the session step, of `did`: when it is the
/// configured attached account and the request still carries the session of
/// another user who holds `settings:manage`, note that user in
/// [`ATTACH_SIGNER_COOKIE`]. Any other such sign-in clears an earlier note,
/// so none outlives the flow it was for.
pub(crate) async fn note_attach_signer(
    state: &AppState,
    jar: SignedCookieJar<Key>,
    did: &str,
) -> SignedCookieJar<Key> {
    let attached = crate::db::query_as::<(i32,)>(&crate::db::adapt_sql(
        "SELECT 1 FROM happyview_service_identity WHERE attached_account_did = ?",
        state.db_backend,
    ))
    .bind(did)
    .fetch_optional(&state.db)
    .await
    .ok()
    .flatten()
    .is_some();
    let signer = jar
        .get(COOKIE_NAME)
        .map(|c| c.value().split('\n').next().unwrap_or_default().to_string())
        .filter(|signer| !signer.is_empty() && signer != did);
    let signer = match signer {
        Some(signer) if attached => signer,
        _ => return clear_attach_signer(jar),
    };
    match crate::admin::auth::user_holds(state, &signer, Permission::SettingsManage).await {
        Ok(true) => {}
        _ => return clear_attach_signer(jar),
    }
    let expires = chrono::Utc::now().timestamp() + ATTACH_SIGNER_TTL_SECS;
    let mut cookie = axum_extra::extract::cookie::Cookie::new(
        ATTACH_SIGNER_COOKIE,
        attach_signer_note(&signer, did, expires),
    );
    cookie.set_path("/");
    cookie.set_http_only(true);
    cookie.set_same_site(axum_extra::extract::cookie::SameSite::Lax);
    cookie.set_secure(state.config.public_url.starts_with("https://"));
    cookie.set_max_age(time::Duration::seconds(ATTACH_SIGNER_TTL_SECS));
    jar.add(cookie)
}

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/status", get(status))
        .route("/identity", post(set_identity))
        .route("/plc/register", post(plc_register))
        .route("/plc/request", post(plc_request))
        .route("/plc/submit", post(plc_submit))
        .route("/plc/check", post(plc_check))
        .route("/complete", post(complete))
        .route("/rotation-key", get(export_rotation_key))
        .route("/resolve", get(resolve_identity))
        .route("/attach-auth/confirm", post(attach_auth_confirm))
}

pub(crate) async fn status(
    _auth: PageClaims,
    State(state): State<AppState>,
) -> Result<Json<service_identity::SetupStatus>, AppError> {
    let status = service_identity::get_setup_status(&state.db, state.db_backend).await?;
    Ok(Json(status))
}

#[derive(Debug, Deserialize)]
struct SetIdentityRequest {
    mode: String,
    attached_account_did: Option<String>,
    /// For did:web, the domain it names; left out, it follows whichever
    /// domain a request names.
    did_web_host: Option<String>,
}

#[derive(Debug, Deserialize)]
pub(crate) struct PlcSubmitBody {
    token: String,
}

async fn set_identity(
    auth: UserAuth,
    State(state): State<AppState>,
    Json(body): Json<SetIdentityRequest>,
) -> Result<StatusCode, AppError> {
    auth.require(Permission::SettingsManage).await?;
    require_setup_incomplete(&state).await?;
    let mode = IdentityMode::parse(&body.mode)
        .ok_or_else(|| AppError::BadRequest(format!("invalid identity mode: {}", body.mode)))?;
    crate::admin::identity_setup::require_mode_allowed(&state, &mode).await?;

    let (did, signing_key_enc, rotation_key_enc, attached_account_did) = match &mode {
        IdentityMode::DidWeb => {
            let did = match body.did_web_host.as_deref() {
                Some(host) => Some(crate::admin::identity_setup::did_web_for_host(
                    &crate::admin::identity_setup::check_did_web_host(&state, host)
                        .await
                        .map_err(AppError::BadRequest)?,
                )),
                None => None,
            };
            let signing_key_enc = generate_encrypted_signing_key(&state)?;

            (did, Some(signing_key_enc), None, None)
        }

        IdentityMode::DidPlc => {
            let signing_key_enc = generate_encrypted_signing_key(&state)?;
            let rotation_key_enc = generate_encrypted_signing_key(&state)?;

            (None, Some(signing_key_enc), Some(rotation_key_enc), None)
        }

        IdentityMode::AttachAccount => {
            let attached = body.attached_account_did.clone();
            if let Some(did) = attached.as_deref()
                && atrium_api::types::string::Did::new(did.to_string()).is_err()
            {
                return Err(AppError::BadRequest(
                    "attached_account_did must be a DID".into(),
                ));
            }
            (None, None, None, attached)
        }

        IdentityMode::NotExposed => (None, None, None, None),
    };

    service_identity::upsert_identity(
        &state.db,
        state.db_backend,
        &mode,
        did.as_deref(),
        signing_key_enc.as_deref(),
        rotation_key_enc.as_deref(),
        attached_account_did.as_deref(),
    )
    .await?;

    Ok(StatusCode::NO_CONTENT)
}

pub(crate) fn generate_encrypted_signing_key(state: &AppState) -> Result<String, AppError> {
    use base64::Engine;
    use p256::ecdsa::SigningKey;

    let mut rng_bytes = [0u8; 32];
    rand::rng().fill_bytes(&mut rng_bytes);

    // Validate the key bytes produce a valid signing key
    SigningKey::from_slice(&rng_bytes[..])
        .map_err(|e| AppError::Internal(format!("failed to generate signing key: {e}")))?;

    let encryption_key = state
        .config
        .token_encryption_key
        .as_ref()
        .ok_or_else(|| AppError::Internal("TOKEN_ENCRYPTION_KEY not configured".into()))?;

    let encrypted = crate::plugin::encryption::encrypt(encryption_key, &rng_bytes)
        .map_err(|e| AppError::Internal(format!("failed to encrypt signing key: {e}")))?;

    Ok(base64::engine::general_purpose::STANDARD.encode(&encrypted))
}

#[derive(Debug, serde::Serialize)]
pub(crate) struct PlcRegisterResponse {
    pub(crate) did: String,
}

/// Register a new did:plc identity by creating and submitting a genesis operation
/// to the PLC directory.
///
/// This endpoint:
/// 1. Validates the identity mode is did_plc
/// 2. Decrypts the signing and rotation keys from the database
/// 3. Builds a PLC genesis operation with service entries
/// 4. Signs the operation with the rotation key
/// 5. Derives the DID from the signed operation
/// 6. Submits the signed operation to the PLC directory
/// 7. Updates the service_identity row with the new DID
pub(crate) async fn plc_register(
    auth: UserAuth,
    State(state): State<AppState>,
) -> Result<Json<PlcRegisterResponse>, AppError> {
    auth.require(Permission::SettingsManage).await?;
    require_setup_incomplete(&state).await?;
    let identity = service_identity::get_identity(&state.db, state.db_backend).await?;
    let identity = identity.ok_or_else(|| AppError::BadRequest("no identity configured".into()))?;

    if identity.mode != IdentityMode::DidPlc {
        return Err(AppError::BadRequest(
            "PLC registration only supported for did_plc mode".into(),
        ));
    }

    if identity.did.is_some() {
        return Err(AppError::Conflict(
            "DID already registered for this identity".into(),
        ));
    }

    let encryption_key = state
        .config
        .keyring()
        .ok_or_else(|| AppError::Internal("TOKEN_ENCRYPTION_KEY not configured".into()))?;

    // Decrypt signing key
    let signing_key_enc = identity
        .signing_key_enc
        .as_ref()
        .ok_or_else(|| AppError::Internal("no signing key stored".into()))?;
    let signing_key_bytes = crate::plc::decrypt_key(signing_key_enc, &encryption_key)?;
    let signing_key_did = happyview_plc::private_key_to_did_key(&signing_key_bytes)?;

    // Decrypt rotation key
    let sql = crate::db::adapt_sql(
        "SELECT rotation_key_enc FROM happyview_service_identity WHERE id = 1",
        state.db_backend,
    );
    let row: Option<(Option<String>,)> = crate::db::query_as(&sql)
        .fetch_optional(&state.db)
        .await
        .map_err(|e| AppError::Internal(format!("failed to fetch rotation key: {e}")))?;
    let rotation_key_enc = row
        .and_then(|(k,)| k)
        .ok_or_else(|| AppError::Internal("no rotation key stored".into()))?;
    let rotation_key_bytes = crate::plc::decrypt_key(&rotation_key_enc, &encryption_key)?;
    let rotation_key_did = happyview_plc::private_key_to_did_key(&rotation_key_bytes)?;

    let rotation_signing_key =
        p256::ecdsa::SigningKey::from_slice(rotation_key_bytes.as_slice())
            .map_err(|e| AppError::Internal(format!("invalid rotation key: {e}")))?;

    // Build service entries from the database
    let entries = crate::service_entries::list_entries(&state.db, state.db_backend).await?;
    let public_url = &state.config.public_url;
    let service_entries: Vec<(String, String, String)> = entries
        .iter()
        .map(|e| {
            let key = e.fragment_id.trim_start_matches('#').to_string();
            (key, e.service_type.clone(), public_url.clone())
        })
        .collect();

    let params = happyview_plc::PlcGenesisParams {
        rotation_keys: vec![rotation_key_did],
        verification_methods: std::collections::BTreeMap::from([(
            "atproto".to_string(),
            signing_key_did,
        )]),
        also_known_as: vec![],
        service_entries,
    };

    // Build, sign, derive DID, and submit
    let unsigned = happyview_plc::build_unsigned_genesis(&params);
    let signed = happyview_plc::sign_operation(&unsigned, &rotation_signing_key)?;
    let did = happyview_plc::derive_did(&signed)?;

    crate::plc::submit_genesis(&state.http, &state.config.plc_url, &did, &signed).await?;

    // Keep the DID only on the identity it was registered from: still
    // did:plc, still without a DID, still these keys. A mode change made
    // while the directory answered must not be overwritten.
    let kept = crate::db::query(&crate::db::adapt_sql(
        "UPDATE happyview_service_identity SET did = ?, updated_at = ? \
         WHERE id = 1 AND mode = 'did_plc' AND did IS NULL AND signing_key_enc = ? \
           AND rotation_key_enc = ?",
        state.db_backend,
    ))
    .bind(&did)
    .bind(crate::db::now_rfc3339())
    .bind(signing_key_enc.as_str())
    .bind(rotation_key_enc.as_str())
    .execute(&state.db)
    .await
    .map_err(|e| AppError::Internal(format!("failed to store the registered DID: {e}")))?;
    if kept.rows_affected() == 0 {
        tracing::warn!(did = %did, "a DID was registered, but the identity changed meanwhile; not kept");
        return Err(AppError::Conflict(format!(
            "the identity changed while {did} was being registered, so it wasn't kept; look again before registering"
        )));
    }

    tracing::info!(did = %did, "PLC identity registered");

    Ok(Json(PlcRegisterResponse { did }))
}

pub(crate) async fn plc_request(
    auth: UserAuth,
    State(state): State<AppState>,
) -> Result<StatusCode, AppError> {
    auth.require(Permission::SettingsManage).await?;
    require_setup_incomplete(&state).await?;
    let identity = service_identity::get_identity(&state.db, state.db_backend).await?;
    let identity = identity.ok_or_else(|| AppError::BadRequest("no identity configured".into()))?;

    let account_did = match identity.mode {
        IdentityMode::AttachAccount => {
            let sql = crate::db::adapt_sql(
                "SELECT attached_account_did FROM happyview_service_identity WHERE id = 1",
                state.db_backend,
            );
            let row: Option<(Option<String>,)> = crate::db::query_as(&sql)
                .fetch_optional(&state.db)
                .await
                .map_err(|e| AppError::Internal(format!("failed to fetch identity: {e}")))?;
            row.and_then(|(did,)| did)
                .ok_or_else(|| AppError::BadRequest("no attached account DID configured".into()))?
        }
        _ => {
            return Err(AppError::BadRequest(
                "PLC flow only supported for attach_account mode".into(),
            ));
        }
    };

    // A session that can't sign PLC operations (one from a dashboard
    // sign-in, say) needs the attached account to sign in again.
    if !crate::admin::identity_setup::attached_session_stored(&state, &account_did).await? {
        return Err(pds_reauth_error());
    }

    // Restore OAuth session for the attached account
    let session = crate::repo::session::get_oauth_session(&state, &account_did)
        .await
        .map_err(|e| {
            if is_pds_session_expired(&e) {
                return pds_reauth_error();
            }
            e
        })?;
    crate::repo::pds::request_plc_operation_signature(&session)
        .await
        .map_err(|e| {
            if is_pds_session_expired(&e) {
                return pds_reauth_error();
            }
            AppError::Internal(format!("requestPlcOperationSignature failed: {e}"))
        })?;

    set_plc_code_requested(&state, true).await;

    Ok(StatusCode::NO_CONTENT)
}

pub(crate) async fn plc_submit(
    auth: UserAuth,
    State(state): State<AppState>,
    Json(body): Json<PlcSubmitBody>,
) -> Result<StatusCode, AppError> {
    auth.require(Permission::SettingsManage).await?;
    require_setup_incomplete(&state).await?;
    let identity = service_identity::get_identity(&state.db, state.db_backend).await?;
    let identity = identity.ok_or_else(|| AppError::BadRequest("no identity configured".into()))?;

    let account_did = match identity.mode {
        IdentityMode::AttachAccount => {
            let sql = crate::db::adapt_sql(
                "SELECT attached_account_did FROM happyview_service_identity WHERE id = 1",
                state.db_backend,
            );
            let row: Option<(Option<String>,)> = crate::db::query_as(&sql)
                .fetch_optional(&state.db)
                .await
                .map_err(|e| AppError::Internal(format!("failed to fetch identity: {e}")))?;
            row.and_then(|(did,)| did)
                .ok_or_else(|| AppError::BadRequest("no attached account DID configured".into()))?
        }
        _ => {
            return Err(AppError::BadRequest(
                "PLC flow only supported for attach_account mode".into(),
            ));
        }
    };

    let session = crate::repo::session::get_oauth_session(&state, &account_did)
        .await
        .map_err(|e| {
            if is_pds_session_expired(&e) {
                return pds_reauth_error();
            }
            e
        })?;
    let agent = Agent::new(session);

    // Fetch current PLC operation state
    let plc_url = state.config.plc_url.trim_end_matches('/');
    let last_op = state
        .http
        .get(format!("{}/{}/log/last", plc_url, account_did))
        .send()
        .await
        .map_err(|e| AppError::Internal(format!("failed to fetch PLC log: {e}")))?
        .json::<serde_json::Value>()
        .await
        .map_err(|e| AppError::Internal(format!("failed to parse PLC log: {e}")))?;

    // Preserve existing fields
    let rotation_keys: Vec<String> = last_op["rotationKeys"]
        .as_array()
        .ok_or_else(|| AppError::Internal("no rotationKeys in PLC operation".into()))?
        .iter()
        .filter_map(|v| v.as_str().map(String::from))
        .collect();

    let also_known_as: Vec<String> = last_op["alsoKnownAs"]
        .as_array()
        .unwrap_or(&vec![])
        .iter()
        .filter_map(|v| v.as_str().map(String::from))
        .collect();

    // Build services: merge existing + add our service entries
    let mut services_map = last_op["services"].as_object().cloned().unwrap_or_default();

    let entries = crate::service_entries::list_entries(&state.db, state.db_backend).await?;
    let public_url = &state.config.public_url;
    for entry in &entries {
        let key = entry.fragment_id.trim_start_matches('#').to_string();
        services_map.insert(
            key,
            serde_json::json!({
                "type": entry.service_type,
                "endpoint": public_url
            }),
        );
    }

    let services: Unknown = serde_json::from_value(serde_json::Value::Object(services_map))
        .map_err(|e| AppError::Internal(format!("failed to build services Unknown: {e}")))?;

    // Preserve existing verification methods
    let vm_map = last_op["verificationMethods"]
        .as_object()
        .cloned()
        .unwrap_or_default();
    let verification_methods: Unknown = serde_json::from_value(serde_json::Value::Object(vm_map))
        .map_err(|e| {
        AppError::Internal(format!("failed to build verification methods Unknown: {e}"))
    })?;

    // Sign the PLC operation via the user's PDS
    use atrium_api::com::atproto::identity::sign_plc_operation;
    let sign_result = agent
        .api
        .com
        .atproto
        .identity
        .sign_plc_operation(
            sign_plc_operation::InputData {
                token: Some(body.token),
                services: Some(services),
                verification_methods: Some(verification_methods),
                also_known_as: Some(also_known_as),
                rotation_keys: Some(rotation_keys),
            }
            .into(),
        )
        .await
        .map_err(|e| {
            if is_pds_session_expired(&e) {
                return pds_reauth_error();
            }
            AppError::Internal(format!("signPlcOperation failed: {e}"))
        })?;

    // Submit the signed operation
    use atrium_api::com::atproto::identity::submit_plc_operation;
    let input: submit_plc_operation::Input = submit_plc_operation::InputData {
        operation: sign_result.operation.clone(),
    }
    .into();
    encode_input(&input)?;
    let submitted = agent
        .api
        .com
        .atproto
        .identity
        .submit_plc_operation(input)
        .await;
    ignore_unexpected_output(submitted).map_err(|e| {
        if is_pds_session_expired(&e) {
            return pds_reauth_error();
        }
        AppError::Internal(format!("submitPlcOperation failed: {e}"))
    })?;

    // Update service_identity with the account's DID
    service_identity::upsert_identity(
        &state.db,
        state.db_backend,
        &IdentityMode::AttachAccount,
        Some(&account_did),
        None,
        None,
        Some(&account_did),
    )
    .await?;

    set_plc_code_requested(&state, false).await;

    Ok(StatusCode::NO_CONTENT)
}

/// Whether `services`, from a DID's current PLC operation, lists every service
/// entry at `public_url`.
fn lists_every_entry(
    services: &serde_json::Value,
    entries: &[crate::service_entries::ServiceEntry],
    public_url: &str,
) -> bool {
    entries.iter().all(|entry| {
        let service = &services[entry.fragment_id.trim_start_matches('#')];
        service["type"] == entry.service_type.as_str() && service["endpoint"] == public_url
    })
}

/// POST /api/setup/plc/check: finish an attached account's PLC step when its
/// DID document already lists this instance.
///
/// A submit can fail after the PDS has applied the operation, for instance
/// when its answer is lost. The DID document is the record of what applied:
/// when it lists every service entry at this instance, the step is done, and
/// setup continues as it would after a submit. With no service entries there
/// is nothing for it to list, so the step is done too. Otherwise it answers
/// 409, and the operator submits again.
pub(crate) async fn plc_check(
    auth: UserAuth,
    State(state): State<AppState>,
) -> Result<StatusCode, AppError> {
    auth.require(Permission::SettingsManage).await?;
    require_setup_incomplete(&state).await?;
    let identity = service_identity::get_identity(&state.db, state.db_backend)
        .await?
        .ok_or_else(|| AppError::BadRequest("no identity configured".into()))?;
    if identity.mode != IdentityMode::AttachAccount {
        return Err(AppError::BadRequest(
            "PLC flow only supported for attach_account mode".into(),
        ));
    }
    let account_did = identity
        .attached_account_did
        .ok_or_else(|| AppError::BadRequest("no attached account DID configured".into()))?;

    let plc_url = state.config.plc_url.trim_end_matches('/');
    let last_op = crate::plc::fetch_last_operation(&state.http, plc_url, &account_did).await?;
    let entries = crate::service_entries::list_entries(&state.db, state.db_backend).await?;
    if !lists_every_entry(&last_op["services"], &entries, &state.config.public_url) {
        return Err(AppError::Conflict(
            "The DID document doesn't list this instance yet. Submit the confirmation code again."
                .into(),
        ));
    }

    service_identity::upsert_identity(
        &state.db,
        state.db_backend,
        &IdentityMode::AttachAccount,
        Some(&account_did),
        None,
        None,
        Some(&account_did),
    )
    .await?;

    set_plc_code_requested(&state, false).await;

    Ok(StatusCode::NO_CONTENT)
}

#[derive(Debug, Deserialize)]
struct AttachAuthConfirmBody {
    /// Checked against the user noted at the attached account's sign-in
    /// when sent; that user is who the session returns to either way.
    #[serde(default)]
    original_did: String,
}

/// Restore the admin's session cookie after the attach-account OAuth flow.
///
/// After the admin authenticates as the attached account (via the regular
/// `/auth/login` flow), the session cookie holds the attached account's DID.
/// This endpoint:
/// 1. Reads the current session (attached account DID) and verifies it matches
///    the `attached_account_did` stored in service_identity.
/// 2. Restores the session of the user noted at the attached account's
///    sign-in, who began verifying it. A body `original_did` must name them.
///
/// The attached account's OAuth session remains stored in the database for
/// use by the subsequent PLC request/submit flow.
async fn attach_auth_confirm(
    State(state): State<AppState>,
    jar: SignedCookieJar<Key>,
    Json(body): Json<AttachAuthConfirmBody>,
) -> Result<(SignedCookieJar<Key>, StatusCode), AppError> {
    // This sets a session cookie; refuse as the sign-in does when its
    // signing key isn't secure.
    if !state.config.session_secret_secure() {
        return Err(AppError::ServerMisconfigured(
            crate::auth::COOKIE_AUTH_DISABLED_MSG.into(),
        ));
    }
    // Verify the current session is for the attached account
    let current_cookie = jar
        .get(COOKIE_NAME)
        .ok_or_else(|| AppError::Auth("no session cookie present".into()))?;
    let raw = current_cookie.value().to_string();
    let current_did = raw.split('\n').next().unwrap_or(&raw).to_string();

    // Verify the current DID matches the configured attached_account_did
    let sql = crate::db::adapt_sql(
        "SELECT attached_account_did FROM happyview_service_identity WHERE id = 1",
        state.db_backend,
    );
    let row: Option<(Option<String>,)> = crate::db::query_as(&sql)
        .fetch_optional(&state.db)
        .await
        .map_err(|e| AppError::Internal(format!("failed to fetch identity: {e}")))?;
    let attached_did = row
        .and_then(|(did,)| did)
        .ok_or_else(|| AppError::BadRequest("no attached account configured".into()))?;

    if current_did != attached_did {
        return Err(AppError::Auth(format!(
            "current session DID '{}' does not match attached account DID '{}'",
            current_did, attached_did
        )));
    }

    let asked = body.original_did.trim();
    let now = chrono::Utc::now().timestamp();
    let note = jar
        .get(ATTACH_SIGNER_COOKIE)
        .and_then(|c| read_attach_signer_note(c.value(), &attached_did, now));
    let Some(signer) = note else {
        // The operator verified their own account: the session is already
        // theirs, and there is nothing to return to.
        if asked.is_empty() || asked == attached_did {
            return Ok((clear_attach_signer(jar), StatusCode::NO_CONTENT));
        }
        return Err(AppError::Forbidden(
            "start verifying the attached account from the dashboard, signed in as a user who can manage settings".into(),
        ));
    };
    // Restore the session of the user who began verifying the account, as
    // noted at its sign-in.
    if !asked.is_empty() && asked != signer {
        return Err(AppError::Forbidden(
            "original_did is not the user who began verifying the attached account".into(),
        ));
    }
    if !crate::admin::auth::user_holds(&state, &signer, Permission::SettingsManage).await? {
        return Err(AppError::Forbidden(
            "the user who began verifying the attached account can no longer manage settings"
                .into(),
        ));
    }

    let jar = clear_attach_signer(jar).add(crate::auth::session_cookie(
        signer,
        &state.config.public_url,
    ));

    Ok((jar, StatusCode::NO_CONTENT))
}

pub(crate) async fn export_rotation_key(
    auth: UserAuth,
    State(state): State<AppState>,
) -> Result<impl IntoResponse, AppError> {
    auth.require(Permission::SettingsManage).await?;
    require_setup_incomplete(&state).await?;
    use base64::Engine;

    let identity = service_identity::get_identity(&state.db, state.db_backend).await?;
    let identity = identity.ok_or_else(|| AppError::BadRequest("no identity configured".into()))?;

    if identity.mode != IdentityMode::DidPlc {
        return Err(AppError::BadRequest(
            "rotation key export only supported for did_plc mode".into(),
        ));
    }

    let sql = crate::db::adapt_sql(
        "SELECT rotation_key_enc FROM happyview_service_identity WHERE id = 1",
        state.db_backend,
    );
    let row: Option<(Option<String>,)> = crate::db::query_as(&sql)
        .fetch_optional(&state.db)
        .await
        .map_err(|e| AppError::Internal(format!("failed to fetch rotation key: {e}")))?;

    let enc_b64 = row
        .and_then(|(k,)| k)
        .ok_or_else(|| AppError::Internal("no rotation key stored".into()))?;

    let encrypted = base64::engine::general_purpose::STANDARD
        .decode(&enc_b64)
        .map_err(|e| AppError::Internal(format!("failed to decode rotation key: {e}")))?;

    let encryption_key = state
        .config
        .keyring()
        .ok_or_else(|| AppError::Internal("TOKEN_ENCRYPTION_KEY not configured".into()))?;

    let key_bytes = encryption_key
        .decrypt(&encrypted)
        .map_err(|e| AppError::Internal(format!("failed to decrypt rotation key: {e}")))?;

    Ok((
        [
            (header::CONTENT_TYPE, "application/octet-stream"),
            (
                header::CONTENT_DISPOSITION,
                "attachment; filename=\"rotation-key.bin\"",
            ),
        ],
        key_bytes,
    ))
}

pub(crate) async fn complete(
    auth: UserAuth,
    State(state): State<AppState>,
) -> Result<StatusCode, AppError> {
    auth.require(Permission::SettingsManage).await?;
    require_setup_incomplete(&state).await?;
    service_identity::mark_setup_complete(&state.db, state.db_backend).await?;

    // A database created by this version already has incremental auto-vacuum and
    // has nothing stranded, so it must never be prompted to vacuum.
    if let Err(e) = crate::maintenance::vacuum::mark_not_needed(&state.db, state.db_backend).await {
        tracing::warn!(error = %e, "failed to mark vacuum as not needed");
    }

    log_event(
        &state.db,
        EventLog {
            event_type: "setup.completed".to_string(),
            severity: Severity::Info,
            actor_did: None,
            subject: None,
            detail: serde_json::json!({}),
        },
        state.db_backend,
    )
    .await;

    Ok(StatusCode::NO_CONTENT)
}

#[derive(Debug, Deserialize)]
struct ResolveQuery {
    q: String,
}

#[derive(Debug, serde::Serialize)]
struct ResolveResult {
    did: String,
    handle: Option<String>,
    display_name: Option<String>,
    avatar: Option<String>,
}

async fn resolve_identity(
    _auth: UserAuth,
    State(state): State<AppState>,
    Query(query): Query<ResolveQuery>,
) -> Result<Json<Vec<ResolveResult>>, AppError> {
    let q = query.q.trim().to_string();
    if q.is_empty() {
        return Ok(Json(vec![]));
    }

    let Ok(resolved) = crate::identity::resolve_identifier(&q).await else {
        return Ok(Json(vec![]));
    };

    match crate::profile::resolve_profile(&state.http, &state.config.plc_url, &resolved.did).await {
        Ok(profile) => Ok(Json(vec![ResolveResult {
            did: profile.did,
            handle: Some(profile.handle),
            display_name: profile.display_name,
            avatar: profile.avatar_url,
        }])),
        Err(_) => Ok(Json(vec![ResolveResult {
            did: resolved.did,
            handle: resolved.handle,
            display_name: None,
            avatar: None,
        }])),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Unencodable;

    impl serde::Serialize for Unencodable {
        fn serialize<S: serde::Serializer>(&self, _: S) -> Result<S::Ok, S::Error> {
            Err(serde::ser::Error::custom("no"))
        }
    }

    async fn user(state: &AppState, did: &str, is_super: bool, permissions: &[&str]) {
        let id = uuid::Uuid::new_v4().to_string();
        crate::db::query(&crate::db::adapt_sql(
            "INSERT INTO happyview_users (id, did, is_super, created_at) VALUES (?, ?, ?, ?)",
            state.db_backend,
        ))
        .bind(&id)
        .bind(did)
        .bind(i32::from(is_super))
        .bind(crate::db::now_rfc3339())
        .execute(&state.db)
        .await
        .unwrap();
        for permission in permissions {
            crate::db::query(&crate::db::adapt_sql(
                "INSERT INTO happyview_user_permissions (user_id, permission, granted_at) VALUES (?, ?, ?)",
                state.db_backend,
            ))
            .bind(&id)
            .bind(*permission)
            .bind(crate::db::now_rfc3339())
            .execute(&state.db)
            .await
            .unwrap();
        }
    }

    fn jar_with_session(state: &AppState, did: &str) -> SignedCookieJar<Key> {
        let jar = SignedCookieJar::new(state.cookie_key.clone());
        jar.add(axum_extra::extract::cookie::Cookie::new(
            COOKIE_NAME,
            did.to_string(),
        ))
    }

    /// Only the attached account's sign-in, over the session of someone who
    /// may manage settings, notes who to return to.
    #[tokio::test]
    async fn only_a_settings_manager_is_noted_at_the_attached_accounts_sign_in() {
        let Some(state) = crate::test_support::test_state_from_env().await else {
            return;
        };
        let attached = format!("did:plc:attached{}", uuid::Uuid::new_v4().simple());
        service_identity::upsert_identity(
            &state.db,
            state.db_backend,
            &IdentityMode::AttachAccount,
            None,
            None,
            None,
            Some(&attached),
        )
        .await
        .unwrap();
        let manager = format!("did:plc:manager{}", uuid::Uuid::new_v4().simple());
        let viewer = format!("did:plc:viewer{}", uuid::Uuid::new_v4().simple());
        let owner = format!("did:plc:super{}", uuid::Uuid::new_v4().simple());
        user(&state, &manager, false, &["settings:manage"]).await;
        user(&state, &viewer, false, &["lexicons:read"]).await;
        user(&state, &owner, true, &[]).await;

        let noted = |jar: &SignedCookieJar<Key>| {
            jar.get(ATTACH_SIGNER_COOKIE).and_then(|c| {
                read_attach_signer_note(c.value(), &attached, chrono::Utc::now().timestamp())
            })
        };
        for (signer, expected) in [
            (&manager, Some(manager.clone())),
            (&owner, Some(owner.clone())),
            (&viewer, None),
        ] {
            let jar = note_attach_signer(&state, jar_with_session(&state, signer), &attached).await;
            assert_eq!(noted(&jar), expected, "{signer}");
        }
        // Any other account's sign-in notes nothing.
        let jar = note_attach_signer(&state, jar_with_session(&state, &manager), &viewer).await;
        assert_eq!(noted(&jar), None);
        // Any other sign-in clears a note an earlier one left.
        let noted_jar =
            jar_with_session(&state, &manager).add(axum_extra::extract::cookie::Cookie::new(
                ATTACH_SIGNER_COOKIE,
                attach_signer_note(&manager, &attached, chrono::Utc::now().timestamp() + 60),
            ));
        let jar = note_attach_signer(&state, noted_jar, &viewer).await;
        assert!(jar.get(ATTACH_SIGNER_COOKIE).is_none());
        // Nor does a sign-in with no session behind it.
        let jar = note_attach_signer(
            &state,
            SignedCookieJar::new(state.cookie_key.clone()),
            &attached,
        )
        .await;
        assert_eq!(noted(&jar), None);
    }

    #[test]
    fn an_input_that_cannot_be_encoded_is_an_error_before_the_call() {
        assert!(encode_input(&Unencodable).is_err());
        assert!(encode_input(&serde_json::json!({ "operation": {} })).is_ok());
    }

    #[test]
    fn only_a_decode_error_after_a_response_reads_as_success() {
        let decode: Result<(), atrium_xrpc::Error<()>> = Err(atrium_xrpc::Error::SerdeJson(
            serde_json::from_str::<()>("{}").unwrap_err(),
        ));
        assert!(ignore_unexpected_output(decode).is_ok());
        let unexpected: Result<(), atrium_xrpc::Error<()>> =
            Err(atrium_xrpc::Error::UnexpectedResponseType);
        assert!(ignore_unexpected_output(unexpected).is_ok());
        let refused: Result<(), atrium_xrpc::Error<()>> = Err(atrium_xrpc::Error::XrpcResponse(
            atrium_xrpc::error::XrpcError {
                status: atrium_xrpc::http::StatusCode::BAD_REQUEST,
                error: None,
            },
        ));
        assert!(ignore_unexpected_output(refused).is_err());
    }
}
