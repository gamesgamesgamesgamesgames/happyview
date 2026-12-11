use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use p256::ecdsa::{Signature as P256Signature, VerifyingKey as P256Key, signature::Verifier};
use serde::Deserialize;

use crate::AppState;
use crate::error::AppError;

/// Maximum accepted `exp - now` for a service-auth JWT (1 hour). atproto tokens
/// are typically valid for ~60s; this generous cap bounds the replay window of a
/// captured token without breaking well-behaved clients.
const MAX_SERVICE_JWT_LIFETIME_SECS: u64 = 3600;

/// Authenticated ATProto user identity extracted from a service auth JWT.
///
/// Used for XRPC endpoints that receive proxied requests from PDSes.
/// The JWT is signed by the caller's signing key and validated by
/// resolving their DID document.
#[derive(Debug, Clone)]
pub struct ServiceAuth {
    /// The authenticated user's DID (from `iss`).
    pub did: String,
}

// JWT types
#[derive(Deserialize)]
struct JwtHeader {
    alg: String,
    #[serde(default)]
    typ: Option<String>,
}

#[derive(Deserialize)]
struct JwtPayload {
    iss: String,
    aud: String,
    exp: u64,
}

// DID document types
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct DidDocument {
    #[serde(default)]
    verification_method: Vec<VerificationMethod>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct VerificationMethod {
    id: String,
    #[serde(rename = "type")]
    method_type: String,
    #[serde(default)]
    public_key_multibase: Option<String>,
}

impl ServiceAuth {
    /// Checks a Bearer token's signature and expiry only. Its audience and
    /// method binding are not checked here: authenticate a request through
    /// `auth::middleware`, whose `try_parse_service_auth` checks all of them.
    pub(crate) async fn from_bearer(token: &str, state: &AppState) -> Result<Self, AppError> {
        let payload = verify_service_jwt(token, state, false).await?;
        Ok(ServiceAuth { did: payload.iss })
    }
}

// JWT verification (boxed future to allow recursion for retry)
fn verify_service_jwt<'a>(
    token: &'a str,
    state: &'a AppState,
    is_retry: bool,
) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<JwtPayload, AppError>> + Send + 'a>>
{
    Box::pin(async move {
        let parts: Vec<&str> = token.split('.').collect();
        if parts.len() != 3 {
            return Err(AppError::Auth("invalid JWT structure".into()));
        }

        let header_bytes = URL_SAFE_NO_PAD
            .decode(parts[0])
            .map_err(|_| AppError::Auth("invalid JWT header".into()))?;
        let payload_bytes = URL_SAFE_NO_PAD
            .decode(parts[1])
            .map_err(|_| AppError::Auth("invalid JWT payload".into()))?;
        let sig_bytes = URL_SAFE_NO_PAD
            .decode(parts[2])
            .map_err(|_| AppError::Auth("invalid JWT signature".into()))?;

        let header: JwtHeader = serde_json::from_slice(&header_bytes)
            .map_err(|_| AppError::Auth("invalid JWT header".into()))?;
        let payload: JwtPayload = serde_json::from_slice(&payload_bytes)
            .map_err(|_| AppError::Auth("invalid JWT payload".into()))?;

        // Reject forbidden typ values.
        if let Some(ref typ) = header.typ {
            let t = typ.to_lowercase();
            if t == "at+jwt" || t == "refresh+jwt" || t == "dpop+jwt" {
                return Err(AppError::Auth("forbidden JWT typ".into()));
            }
        }

        // Only support ES256 and ES256K.
        if header.alg != "ES256" && header.alg != "ES256K" {
            tracing::warn!(alg = %header.alg, "unsupported JWT algorithm");
            return Err(AppError::Auth("unsupported JWT algorithm".into()));
        }

        // Check expiration.
        let now = chrono::Utc::now().timestamp() as u64;
        if now > payload.exp {
            tracing::warn!(exp = payload.exp, now = now, "service auth JWT expired");
            return Err(AppError::Auth("JWT expired".into()));
        }

        // Bound the acceptance window: atproto service-auth tokens are short-lived
        // (~60s). Reject tokens valid absurdly far into the future so a captured
        // token isn't replayable for months/years.
        if payload.exp > now.saturating_add(MAX_SERVICE_JWT_LIFETIME_SECS) {
            tracing::warn!(
                exp = payload.exp,
                now,
                "service auth JWT lifetime exceeds maximum"
            );
            return Err(AppError::Auth("JWT lifetime exceeds maximum".into()));
        }

        // Audience is validated by the caller against this instance's service DID
        // (see `try_parse_service_auth`) — every service-auth entry point routes
        // through that check, so a token minted for a different audience is
        // rejected rather than trusted here.
        let _ = &payload.aud;

        // `lxm` is likewise checked by the caller, which knows the method being
        // called.

        // Resolve the issuer's DID document to get their signing key.
        // A cached key the first time; a fresh one on the retry, so a rotated
        // key is picked up.
        let signing_key = resolve_signing_key(&payload.iss, state, is_retry).await?;

        // Verify signature: message is "header.payload" as UTF-8 bytes.
        let msg = format!("{}.{}", parts[0], parts[1]);

        let valid = match header.alg.as_str() {
            "ES256" => verify_es256(msg.as_bytes(), &sig_bytes, &signing_key),
            "ES256K" => verify_es256k(msg.as_bytes(), &sig_bytes, &signing_key),
            _ => false,
        };

        if !valid && !is_retry {
            tracing::debug!(iss = %payload.iss, "signature failed, retrying with fresh DID doc");
            return verify_service_jwt(token, state, true).await;
        }
        if !valid {
            tracing::warn!(iss = %payload.iss, "service auth JWT signature verification failed");
            return Err(AppError::Auth("JWT signature verification failed".into()));
        }

        Ok(payload)
    })
}

/// How long a resolved signing key is reused before its DID document is
/// fetched again.
const SIGNING_KEY_TTL: std::time::Duration = std::time::Duration::from_secs(300);

/// The most signing keys held at once. Past it, expired entries go first,
/// then the rest.
const SIGNING_KEY_CACHE_MAX: usize = 10_000;

/// Signing keys by the URL their DID document was fetched from and the DID
/// they were resolved for, with when. The URL keeps instances pointed at
/// different PLC directories apart; the DID keeps a document from answering
/// for any DID but the one it was checked against.
#[derive(Default)]
pub struct SigningKeyCache(dashmap::DashMap<(String, String), (Vec<u8>, std::time::Instant)>);

impl SigningKeyCache {
    fn get(&self, url: &str, did: &str) -> Option<Vec<u8>> {
        let entry = self.0.get(&(url.to_string(), did.to_string()))?;
        (entry.1.elapsed() < SIGNING_KEY_TTL).then(|| entry.0.clone())
    }

    fn remember(&self, url: String, did: String, key: Vec<u8>) {
        if self.0.len() >= SIGNING_KEY_CACHE_MAX {
            self.0.retain(|_, (_, at)| at.elapsed() < SIGNING_KEY_TTL);
            if self.0.len() >= SIGNING_KEY_CACHE_MAX {
                self.0.clear();
            }
        }
        self.0.insert((url, did), (key, std::time::Instant::now()));
    }
}

// DID resolution
async fn resolve_signing_key(
    did: &str,
    state: &AppState,
    fresh: bool,
) -> Result<Vec<u8>, AppError> {
    let url = if did.starts_with("did:plc:") {
        format!("{}/{did}", state.config.plc_url.trim_end_matches('/'))
    } else if did.starts_with("did:web:") {
        let identifier = did.strip_prefix("did:web:").unwrap();
        let mut segments = identifier.split(':');
        let host = segments.next().unwrap();
        let host = urlencoding::decode(host).unwrap_or_else(|_| host.into());
        let path_segments: Vec<&str> = segments.collect();
        if path_segments.is_empty() {
            format!("https://{host}/.well-known/did.json")
        } else {
            format!("https://{host}/{}/did.json", path_segments.join("/"))
        }
    } else {
        return Err(AppError::BadRequest(format!(
            "unsupported DID method: {did}"
        )));
    };

    if !fresh && let Some(key) = state.signing_keys.get(&url, did) {
        return Ok(key);
    }

    let resp = state
        .http
        .get(&url)
        .send()
        .await
        .map_err(|e| AppError::Internal(format!("DID resolution failed for {did}: {e}")))?;

    if !resp.status().is_success() {
        return Err(AppError::Internal(format!(
            "DID resolution returned {} for {did}",
            resp.status()
        )));
    }

    let doc: DidDocument = resp
        .json()
        .await
        .map_err(|e| AppError::Internal(format!("invalid DID document for {did}: {e}")))?;

    let vm = doc
        .verification_method
        .iter()
        .find(|vm| vm.id == format!("{did}#atproto") || vm.id == "#atproto")
        .ok_or_else(|| {
            AppError::Internal(format!(
                "no #atproto verification method in DID doc for {did}"
            ))
        })?;

    let multibase = vm.public_key_multibase.as_deref().ok_or_else(|| {
        AppError::Internal(format!("no publicKeyMultibase on #atproto key for {did}"))
    })?;

    let key = decode_multibase_key(multibase, &vm.method_type)?;
    state
        .signing_keys
        .remember(url, did.to_string(), key.clone());
    Ok(key)
}

/// Decode a multibase-encoded public key from a DID document.
fn decode_multibase_key(multibase_str: &str, method_type: &str) -> Result<Vec<u8>, AppError> {
    let (_, decoded) = multibase::decode(multibase_str)
        .map_err(|e| AppError::Internal(format!("multibase decode failed: {e}")))?;

    match method_type {
        "Multikey" => {
            if decoded.len() < 2 {
                return Err(AppError::Internal("multikey too short".into()));
            }
            Ok(decoded[2..].to_vec())
        }
        "EcdsaSecp256r1VerificationKey2019" | "EcdsaSecp256k1VerificationKey2019" => Ok(decoded),
        other => Err(AppError::Internal(format!(
            "unsupported verification method type: {other}"
        ))),
    }
}

// Signature verification
fn verify_es256(msg: &[u8], sig_bytes: &[u8], key_bytes: &[u8]) -> bool {
    let Ok(verifying_key) = P256Key::from_sec1_bytes(key_bytes) else {
        tracing::warn!("failed to parse P-256 public key");
        return false;
    };

    if let Ok(sig) = P256Signature::from_slice(sig_bytes)
        && verifying_key.verify(msg, &sig).is_ok()
    {
        return true;
    }

    if let Ok(sig) = P256Signature::from_slice(sig_bytes)
        && verifying_key.verify(msg, &sig.normalize_s()).is_ok()
    {
        return true;
    }

    false
}

/// Minimal JWT payload for extracting fields after signature verification.
#[derive(Debug, serde::Deserialize)]
pub struct PublicJwtPayload {
    pub iss: String,
    pub aud: Option<String>,
    pub exp: u64,
    pub lxm: Option<String>,
}

// ---------------------------------------------------------------------------
// Outbound service auth
// ---------------------------------------------------------------------------

/// Default lifetime for a minted service-auth token.
///
/// A service-auth token authorizes one call to one method on one audience, so
/// it needs only enough life to cross the network.
pub const OUTBOUND_SERVICE_JWT_TTL_SECS: u64 = 60;

/// The DID this instance signs as.
///
/// `did:web` derives from the public URL rather than a request Host header,
/// because outbound calls have no inbound request to read one from.
/// The `did:web` an instance at `public_url` is named by: its host, with a
/// port's colon percent-encoded. `None` for an empty URL.
pub fn did_web_for(public_url: &str) -> Option<String> {
    let host = public_url
        .trim()
        .trim_end_matches('/')
        .rsplit("://")
        .next()
        .filter(|h| !h.is_empty())?;
    Some(format!("did:web:{}", host.replace(':', "%3A")))
}

pub async fn instance_did(
    pool: &sqlx::AnyPool,
    backend: crate::db::DatabaseBackend,
    public_url: &str,
) -> Result<String, AppError> {
    let identity = crate::service_identity::get_identity(pool, backend)
        .await?
        .ok_or_else(|| AppError::Internal("no service identity configured".into()))?;

    if identity.mode == crate::service_identity::IdentityMode::NotExposed {
        return Err(AppError::Internal(
            "service identity is not exposed, so this instance cannot sign service auth".into(),
        ));
    }

    match identity.mode {
        crate::service_identity::IdentityMode::DidWeb => match identity.did {
            Some(did) => Ok(did),
            None => did_web_for(public_url).ok_or_else(|| {
                AppError::Internal("PUBLIC_URL is required to derive a did:web".into())
            }),
        },
        _ => identity
            .did
            .ok_or_else(|| AppError::Internal("service identity has no DID".into())),
    }
}

/// Mint a service-auth JWT signed by this instance's `#atproto` key.
///
/// The instance key is P-256 (see `generate_encrypted_signing_key`), and the DID
/// document publishes it under `#atproto`, so the token is `ES256`. Delegation
/// tokens are `ES256K` because an account key signs them.
///
/// `lxm` binds the token to a single method, so a captured token cannot be
/// replayed against a different endpoint on the same audience.
pub async fn mint_service_auth(
    pool: &sqlx::AnyPool,
    backend: crate::db::DatabaseBackend,
    encryption_key: &crate::plugin::encryption::Keyring,
    public_url: &str,
    aud: &str,
    lxm: &str,
) -> Result<String, AppError> {
    use p256::ecdsa::SigningKey;

    let iss = instance_did(pool, backend, public_url).await?;

    let identity = crate::service_identity::get_identity(pool, backend)
        .await?
        .ok_or_else(|| AppError::Internal("no service identity configured".into()))?;
    let enc_b64 = identity
        .signing_key_enc
        .ok_or_else(|| AppError::Internal("service identity has no signing key".into()))?;
    let encrypted = base64::engine::general_purpose::STANDARD
        .decode(&enc_b64)
        .map_err(|e| AppError::Internal(format!("invalid signing key encoding: {e}")))?;
    let private_bytes = encryption_key
        .decrypt(&encrypted)
        .map_err(|e| AppError::Internal(format!("failed to decrypt signing key: {e}")))?;
    let signing_key = SigningKey::from_slice(&private_bytes)
        .map_err(|e| AppError::Internal(format!("invalid service signing key: {e}")))?;

    sign_service_auth(&signing_key, &iss, aud, lxm)
}

/// Sign a service auth token as `iss` with its `#atproto` key.
pub fn sign_service_auth(
    signing_key: &p256::ecdsa::SigningKey,
    iss: &str,
    aud: &str,
    lxm: &str,
) -> Result<String, AppError> {
    use p256::ecdsa::{Signature, signature::Signer};

    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_err(|e| AppError::Internal(format!("clock error: {e}")))?
        .as_secs();

    let header = serde_json::json!({
        "alg": "ES256",
        "typ": "JWT",
        "kid": format!("{iss}#atproto"),
    });
    let payload = serde_json::json!({
        "iss": iss,
        "aud": aud,
        "lxm": lxm,
        "iat": now,
        "exp": now + OUTBOUND_SERVICE_JWT_TTL_SECS,
        "jti": uuid::Uuid::new_v4().to_string(),
    });

    let header_b64 = URL_SAFE_NO_PAD.encode(serde_json::to_vec(&header).unwrap());
    let payload_b64 = URL_SAFE_NO_PAD.encode(serde_json::to_vec(&payload).unwrap());
    let message = format!("{header_b64}.{payload_b64}");
    // @atproto/crypto refuses high-S signatures, and peers verify with it.
    let sig: Signature = signing_key.sign(message.as_bytes());
    let sig = sig.normalize_s();

    Ok(format!(
        "{message}.{}",
        URL_SAFE_NO_PAD.encode(sig.to_bytes())
    ))
}

/// Decode the JWT payload without verification.
///
/// Call this *after* `ServiceAuth::from_bearer` has already validated the
/// signature. This is used to extract the `aud` field for service auth
/// fragment matching.
pub fn decode_jwt_payload(token: &str) -> Result<PublicJwtPayload, AppError> {
    let parts: Vec<&str> = token.split('.').collect();
    if parts.len() != 3 {
        return Err(AppError::Auth("invalid JWT format".into()));
    }
    let payload_bytes = URL_SAFE_NO_PAD
        .decode(parts[1])
        .map_err(|_| AppError::Auth("invalid JWT payload encoding".into()))?;
    serde_json::from_slice(&payload_bytes).map_err(|_| AppError::Auth("invalid JWT payload".into()))
}

fn verify_es256k(msg: &[u8], sig_bytes: &[u8], key_bytes: &[u8]) -> bool {
    use k256::ecdsa::{Signature as K256Signature, VerifyingKey as K256Key, signature::Verifier};

    let Ok(verifying_key) = K256Key::from_sec1_bytes(key_bytes) else {
        tracing::warn!("failed to parse secp256k1 public key");
        return false;
    };

    if let Ok(sig) = K256Signature::from_slice(sig_bytes)
        && verifying_key.verify(msg, &sig).is_ok()
    {
        return true;
    }

    if let Ok(sig) = K256Signature::from_slice(sig_bytes)
        && verifying_key.verify(msg, &sig.normalize_s()).is_ok()
    {
        return true;
    }

    false
}

#[cfg(test)]
mod tests {
    use super::*;

    fn make_test_jwt(payload_json: &str) -> String {
        let header = base64::engine::general_purpose::URL_SAFE_NO_PAD
            .encode(r#"{"alg":"ES256","typ":"JWT"}"#);
        let payload = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(payload_json);
        let signature = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode("fake_sig");
        format!("{}.{}.{}", header, payload, signature)
    }

    #[test]
    fn decode_valid_payload() {
        let jwt = make_test_jwt(
            r#"{"iss":"did:plc:abc","aud":"did:web:example.com#svc","exp":9999999999}"#,
        );
        let payload = decode_jwt_payload(&jwt).unwrap();
        assert_eq!(payload.iss, "did:plc:abc");
        assert_eq!(payload.aud.unwrap(), "did:web:example.com#svc");
        assert_eq!(payload.exp, 9999999999);
    }

    #[test]
    fn decode_payload_without_aud() {
        let jwt = make_test_jwt(r#"{"iss":"did:plc:abc","exp":9999999999}"#);
        let payload = decode_jwt_payload(&jwt).unwrap();
        assert!(payload.aud.is_none());
    }

    #[test]
    fn decode_rejects_invalid_format() {
        assert!(decode_jwt_payload("not.a.valid.jwt.with.too.many.parts").is_err());
        assert!(decode_jwt_payload("onlyonepart").is_err());
        assert!(decode_jwt_payload("two.parts").is_err());
    }

    #[test]
    fn decode_jwt_payload_rejects_not_three_parts() {
        assert!(decode_jwt_payload("notenoughparts").is_err());
        assert!(decode_jwt_payload("two.parts").is_err());
        assert!(decode_jwt_payload("a.b.c.d").is_err());
    }

    #[test]
    fn decode_jwt_payload_rejects_invalid_base64() {
        let jwt = "validheader.!!!invalid-base64!!!.sig";
        let result = decode_jwt_payload(jwt);
        assert!(result.is_err());
    }

    #[test]
    fn verify_es256_rejects_invalid_key_bytes() {
        assert!(!verify_es256(b"test message", &[0u8; 64], &[0xFF; 5]));
    }

    #[test]
    fn verify_es256k_rejects_invalid_key_bytes() {
        assert!(!verify_es256k(b"test message", &[0u8; 64], &[0xFF; 5]));
    }

    #[test]
    fn decode_multibase_key_rejects_invalid_multibase() {
        let result = decode_multibase_key("not-a-valid-multibase-string!!!", "Multikey");
        assert!(result.is_err());
        let msg = format!("{}", result.unwrap_err());
        assert!(
            msg.contains("multibase"),
            "error should mention multibase: {msg}"
        );
    }

    #[test]
    fn decode_multibase_key_secp256r1_returns_raw_bytes() {
        let raw_bytes = vec![0x04, 0xAA, 0xBB, 0xCC, 0xDD];
        let encoded = multibase::encode(multibase::Base::Base58Btc, &raw_bytes);
        let result = decode_multibase_key(&encoded, "EcdsaSecp256r1VerificationKey2019").unwrap();
        assert_eq!(result, raw_bytes);
    }

    #[test]
    fn decode_multibase_key_secp256k1_returns_raw_bytes() {
        let raw_bytes = vec![0x02, 0x11, 0x22, 0x33];
        let encoded = multibase::encode(multibase::Base::Base58Btc, &raw_bytes);
        let result = decode_multibase_key(&encoded, "EcdsaSecp256k1VerificationKey2019").unwrap();
        assert_eq!(result, raw_bytes);
    }

    #[test]
    fn decode_multibase_key_unknown_type_rejected() {
        let raw_bytes = vec![0x80, 0x24, 0x01, 0x02, 0x03];
        let encoded = multibase::encode(multibase::Base::Base58Btc, &raw_bytes);
        let result = decode_multibase_key(&encoded, "UnknownKeyType2099");
        assert!(result.is_err());
        let msg = format!("{}", result.unwrap_err());
        assert!(
            msg.contains("unsupported"),
            "error should mention unsupported: {msg}"
        );
    }

    #[test]
    fn decode_multibase_key_multikey_too_short() {
        let short_bytes = vec![0x80];
        let encoded = multibase::encode(multibase::Base::Base58Btc, &short_bytes);
        let result = decode_multibase_key(&encoded, "Multikey");
        assert!(result.is_err());
        let msg = format!("{}", result.unwrap_err());
        assert!(
            msg.contains("too short"),
            "error should mention too short: {msg}"
        );
    }

    #[test]
    fn decode_multibase_key_multikey_strips_prefix() {
        let mut bytes = vec![0x80, 0x24];
        bytes.extend_from_slice(&[0xAA, 0xBB, 0xCC]);
        let encoded = multibase::encode(multibase::Base::Base58Btc, &bytes);
        let result = decode_multibase_key(&encoded, "Multikey").unwrap();
        assert_eq!(result, vec![0xAA, 0xBB, 0xCC]);
    }
}

#[cfg(test)]
mod outbound_tests {
    use super::*;

    fn decode_part(part: &str) -> serde_json::Value {
        serde_json::from_slice(&URL_SAFE_NO_PAD.decode(part).expect("b64")).expect("json")
    }

    async fn seeded_pool() -> (sqlx::AnyPool, crate::db::DatabaseBackend, [u8; 32]) {
        let pool = crate::test_support::migrated_memory_pool().await;
        let backend = crate::db::DatabaseBackend::Sqlite;
        let key = crate::test_support::TEST_ENCRYPTION_KEY;

        // Store a P-256 key the way setup does: encrypted, base64 STANDARD.
        let private = [0x33u8; 32];
        let encrypted = crate::plugin::encryption::encrypt(&key, &private).expect("encrypt");
        let enc_b64 = base64::engine::general_purpose::STANDARD.encode(&encrypted);

        crate::service_identity::upsert_identity(
            &pool,
            backend,
            &crate::service_identity::IdentityMode::DidPlc,
            Some("did:plc:instance"),
            Some(&enc_b64),
            None,
            None,
        )
        .await
        .expect("seed identity");

        (pool, backend, key)
    }

    #[tokio::test]
    async fn minted_token_is_es256_and_binds_aud_and_lxm() {
        let (pool, backend, key) = seeded_pool().await;

        let token = mint_service_auth(
            &pool,
            backend,
            &crate::plugin::encryption::Keyring::from(key),
            "https://hv.example",
            "did:web:app.example.com#forum",
            "com.atproto.managedspace.checkUserAccess",
        )
        .await
        .expect("mint");

        let parts: Vec<&str> = token.split('.').collect();
        assert_eq!(parts.len(), 3);

        let header = decode_part(parts[0]);
        assert_eq!(header["alg"], "ES256");
        assert_eq!(header["kid"], "did:plc:instance#atproto");

        let payload = decode_part(parts[1]);
        assert_eq!(payload["iss"], "did:plc:instance");
        assert_eq!(payload["aud"], "did:web:app.example.com#forum");
        assert_eq!(payload["lxm"], "com.atproto.managedspace.checkUserAccess");
        assert!(payload["exp"].as_u64().unwrap() > payload["iat"].as_u64().unwrap());
        assert!(!payload["jti"].as_str().unwrap().is_empty());
    }

    /// Peers verify service auth with @atproto/crypto, which refuses
    /// high-S signatures.
    #[tokio::test]
    async fn minted_signatures_are_low_s() {
        let (pool, backend, key) = seeded_pool().await;
        for _ in 0..64 {
            let token = mint_service_auth(
                &pool,
                backend,
                &crate::plugin::encryption::Keyring::from(key),
                "https://hv.example",
                "did:web:app.example.com#forum",
                "com.atproto.space.notifyWrite",
            )
            .await
            .expect("mint");
            let sig_bytes = URL_SAFE_NO_PAD
                .decode(token.rsplit('.').next().unwrap())
                .unwrap();
            let sig = p256::ecdsa::Signature::from_slice(&sig_bytes).unwrap();
            assert_eq!(
                sig.normalize_s().to_bytes(),
                sig.to_bytes(),
                "high-S signature"
            );
        }
    }

    #[tokio::test]
    async fn minted_signature_verifies_against_the_published_key() {
        let (pool, backend, key) = seeded_pool().await;

        let token = mint_service_auth(
            &pool,
            backend,
            &crate::plugin::encryption::Keyring::from(key),
            "https://hv.example",
            "did:web:app#f",
            "com.atproto.managedspace.checkUserAccess",
        )
        .await
        .expect("mint");

        let parts: Vec<&str> = token.split('.').collect();
        let message = format!("{}.{}", parts[0], parts[1]);
        let sig_bytes = URL_SAFE_NO_PAD.decode(parts[2]).expect("sig b64");

        let signing = p256::ecdsa::SigningKey::from_slice(&[0x33u8; 32]).unwrap();
        let verifying = signing.verifying_key();
        let sig = P256Signature::from_slice(&sig_bytes).expect("sig");
        verifying
            .verify(message.as_bytes(), &sig)
            .expect("a managing app must be able to verify this against our DID doc key");
    }

    #[tokio::test]
    async fn did_web_instances_derive_their_did_from_the_public_url() {
        let pool = crate::test_support::migrated_memory_pool().await;
        let backend = crate::db::DatabaseBackend::Sqlite;
        crate::service_identity::upsert_identity(
            &pool,
            backend,
            &crate::service_identity::IdentityMode::DidWeb,
            None,
            Some("x"),
            None,
            None,
        )
        .await
        .expect("seed");

        let did = instance_did(&pool, backend, "https://hv.example.com/")
            .await
            .unwrap();
        assert_eq!(did, "did:web:hv.example.com");

        let did = instance_did(&pool, backend, "https://hv.example.com:8443")
            .await
            .unwrap();
        assert_eq!(did, "did:web:hv.example.com%3A8443");
    }

    #[tokio::test]
    async fn a_not_exposed_identity_refuses_to_sign() {
        let pool = crate::test_support::migrated_memory_pool().await;
        let backend = crate::db::DatabaseBackend::Sqlite;
        crate::service_identity::upsert_identity(
            &pool,
            backend,
            &crate::service_identity::IdentityMode::NotExposed,
            None,
            None,
            None,
            None,
        )
        .await
        .expect("seed");

        // An instance with no published DID document has no key anyone could
        // verify a token against.
        assert!(
            instance_did(&pool, backend, "https://hv.example")
                .await
                .is_err()
        );
    }
}

#[cfg(test)]
mod signing_key_cache_tests {
    use super::*;
    use p256::ecdsa::{SigningKey, signature::Signer};
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    fn multikey(key: &SigningKey) -> String {
        let point = key.verifying_key().to_sec1_point(true);
        let mut bytes = vec![0x80, 0x24];
        bytes.extend_from_slice(point.as_bytes());
        multibase::encode(multibase::Base::Base58Btc, bytes)
    }

    fn did_doc(did: &str, key: &SigningKey) -> serde_json::Value {
        serde_json::json!({
            "id": did,
            "verificationMethod": [{
                "id": format!("{did}#atproto"),
                "type": "Multikey",
                "controller": did,
                "publicKeyMultibase": multikey(key),
            }],
        })
    }

    fn token(did: &str, key: &SigningKey) -> String {
        let now = chrono::Utc::now().timestamp() as u64;
        let header = URL_SAFE_NO_PAD.encode(br#"{"alg":"ES256","typ":"JWT"}"#);
        let payload = URL_SAFE_NO_PAD.encode(
            serde_json::json!({ "iss": did, "aud": "did:web:hv.test", "exp": now + 60 })
                .to_string(),
        );
        let msg = format!("{header}.{payload}");
        let sig: p256::ecdsa::Signature = key.sign(msg.as_bytes());
        format!("{msg}.{}", URL_SAFE_NO_PAD.encode(sig.to_bytes()))
    }

    async fn state_with_plc(plc: &MockServer) -> AppState {
        let mut state = crate::test_support::test_state_with_pool(
            crate::test_support::migrated_memory_pool().await,
        );
        state.config.plc_url = plc.uri();
        state
    }

    async fn fetches(plc: &MockServer) -> usize {
        plc.received_requests().await.unwrap_or_default().len()
    }

    #[tokio::test]
    async fn a_second_call_within_the_ttl_reuses_the_key() {
        let plc = MockServer::start().await;
        let did = "did:plc:cachereuse";
        let key = SigningKey::from_slice(&[0x11; 32]).unwrap();
        Mock::given(method("GET"))
            .and(path(format!("/{did}")))
            .respond_with(ResponseTemplate::new(200).set_body_json(did_doc(did, &key)))
            .mount(&plc)
            .await;
        let state = state_with_plc(&plc).await;

        ServiceAuth::from_bearer(&token(did, &key), &state)
            .await
            .unwrap();
        ServiceAuth::from_bearer(&token(did, &key), &state)
            .await
            .unwrap();
        assert_eq!(fetches(&plc).await, 1);
    }

    #[tokio::test]
    async fn a_rotated_key_is_picked_up_after_a_signature_failure() {
        let plc = MockServer::start().await;
        let did = "did:plc:cacherotate";
        let old = SigningKey::from_slice(&[0x22; 32]).unwrap();
        let new = SigningKey::from_slice(&[0x23; 32]).unwrap();
        Mock::given(method("GET"))
            .and(path(format!("/{did}")))
            .respond_with(ResponseTemplate::new(200).set_body_json(did_doc(did, &old)))
            .up_to_n_times(1)
            .mount(&plc)
            .await;
        Mock::given(method("GET"))
            .and(path(format!("/{did}")))
            .respond_with(ResponseTemplate::new(200).set_body_json(did_doc(did, &new)))
            .mount(&plc)
            .await;
        let state = state_with_plc(&plc).await;

        ServiceAuth::from_bearer(&token(did, &old), &state)
            .await
            .unwrap();
        // Signed by the rotated key: the cached one fails, a fresh fetch
        // verifies it.
        ServiceAuth::from_bearer(&token(did, &new), &state)
            .await
            .unwrap();
        assert_eq!(fetches(&plc).await, 2);
        // And the fresh key is what's cached now.
        ServiceAuth::from_bearer(&token(did, &new), &state)
            .await
            .unwrap();
        assert_eq!(fetches(&plc).await, 2);
    }

    #[tokio::test]
    async fn an_expired_entry_is_fetched_again() {
        let plc = MockServer::start().await;
        let did = "did:plc:cacheexpiry";
        let key = SigningKey::from_slice(&[0x33; 32]).unwrap();
        Mock::given(method("GET"))
            .and(path(format!("/{did}")))
            .respond_with(ResponseTemplate::new(200).set_body_json(did_doc(did, &key)))
            .mount(&plc)
            .await;
        let state = state_with_plc(&plc).await;

        ServiceAuth::from_bearer(&token(did, &key), &state)
            .await
            .unwrap();
        let url = format!("{}/{did}", plc.uri());
        if let Some(mut entry) = state.signing_keys.0.get_mut(&(url, did.to_string())) {
            entry.1 = std::time::Instant::now()
                .checked_sub(SIGNING_KEY_TTL + std::time::Duration::from_secs(1))
                .unwrap();
        }
        ServiceAuth::from_bearer(&token(did, &key), &state)
            .await
            .unwrap();
        assert_eq!(fetches(&plc).await, 2);
    }

    #[tokio::test]
    async fn a_forged_signature_is_refused_after_one_fresh_fetch() {
        let plc = MockServer::start().await;
        let did = "did:plc:cacheforged";
        let real = SigningKey::from_slice(&[0x44; 32]).unwrap();
        let forger = SigningKey::from_slice(&[0x45; 32]).unwrap();
        Mock::given(method("GET"))
            .and(path(format!("/{did}")))
            .respond_with(ResponseTemplate::new(200).set_body_json(did_doc(did, &real)))
            .mount(&plc)
            .await;
        let state = state_with_plc(&plc).await;

        ServiceAuth::from_bearer(&token(did, &real), &state)
            .await
            .unwrap();
        assert!(
            ServiceAuth::from_bearer(&token(did, &forger), &state)
                .await
                .is_err()
        );
        assert_eq!(fetches(&plc).await, 2);
        // The real key is still what's cached.
        ServiceAuth::from_bearer(&token(did, &real), &state)
            .await
            .unwrap();
        assert_eq!(fetches(&plc).await, 2);
    }

    #[tokio::test]
    async fn a_failed_fresh_fetch_refuses_the_token_and_keeps_the_cached_key() {
        let plc = MockServer::start().await;
        let did = "did:plc:cacherefetchfails";
        let real = SigningKey::from_slice(&[0x55; 32]).unwrap();
        let other = SigningKey::from_slice(&[0x56; 32]).unwrap();
        Mock::given(method("GET"))
            .and(path(format!("/{did}")))
            .respond_with(ResponseTemplate::new(200).set_body_json(did_doc(did, &real)))
            .up_to_n_times(1)
            .mount(&plc)
            .await;
        Mock::given(method("GET"))
            .and(path(format!("/{did}")))
            .respond_with(ResponseTemplate::new(500))
            .mount(&plc)
            .await;
        let state = state_with_plc(&plc).await;

        ServiceAuth::from_bearer(&token(did, &real), &state)
            .await
            .unwrap();
        assert!(
            ServiceAuth::from_bearer(&token(did, &other), &state)
                .await
                .is_err()
        );
        // The cached key still answers for the DID.
        ServiceAuth::from_bearer(&token(did, &real), &state)
            .await
            .unwrap();
        assert_eq!(fetches(&plc).await, 2);
    }

    #[test]
    fn a_cached_key_answers_only_for_its_own_did() {
        let cache = SigningKeyCache::default();
        cache.remember(
            "https://example.com/.well-known/did.json".into(),
            "did:web:example.com".into(),
            vec![1],
        );
        assert_eq!(
            cache.get(
                "https://example.com/.well-known/did.json",
                "did:web:example.com"
            ),
            Some(vec![1])
        );
        assert_eq!(
            cache.get(
                "https://example.com/.well-known/did.json",
                "did:web:example%2Ecom"
            ),
            None
        );
    }
}
