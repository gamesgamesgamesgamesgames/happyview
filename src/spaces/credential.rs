use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use k256::ecdsa::{
    Signature as K256Signature, SigningKey as K256SigningKey, VerifyingKey as K256VerifyingKey,
    signature::Signer as K256Signer, signature::Verifier as K256Verifier,
};
use p256::ecdsa::{Signature, SigningKey, VerifyingKey};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::error::AppError;
use crate::profile;
use crate::spaces::commit::SpaceVerifyingKey;

/// The lifetime of a credential this instance issues.
pub const DEFAULT_CREDENTIAL_TTL_SECS: u64 = 10 * 60;
pub const DELEGATION_TOKEN_TTL_SECS: u64 = 60; // 60 seconds

pub const DELEGATION_TOKEN_TYP: &str = "atproto-space-delegation+jwt";

/// The only `kid` a delegation token may carry: Proposal 0016 binds it to the
/// account's own signing key.
pub const DELEGATION_TOKEN_KID: &str = "#atproto";
pub const SPACE_CREDENTIAL_TYP: &str = "atproto-space-credential+jwt";

/// Peek at a JWT's header to check its `typ` field without verifying the signature.
pub fn peek_jwt_typ(token: &str) -> Option<String> {
    let header_b64 = token.split('.').next()?;
    let header_bytes = URL_SAFE_NO_PAD.decode(header_b64).ok()?;
    let header: serde_json::Value = serde_json::from_slice(&header_bytes).ok()?;
    header["typ"].as_str().map(|s| s.to_string())
}

/// Peek at a delegation token's payload to extract the `sub` (space URI) without verifying.
pub fn peek_delegation_sub(token: &str) -> Option<String> {
    let parts: Vec<&str> = token.split('.').collect();
    if parts.len() != 3 {
        return None;
    }
    let payload_bytes = URL_SAFE_NO_PAD.decode(parts[1]).ok()?;
    let claims: DelegationTokenClaims = serde_json::from_slice(&payload_bytes).ok()?;
    Some(claims.sub)
}

/// The key an unverified credential is bound to, if any.
pub fn peek_bound_key(token: &str) -> Option<String> {
    let (_, claims) = peek_jwt::<SpaceCredentialClaims>(token)?;
    claims.cnf.map(|cnf| cnf.kid)
}

/// Peek at a space credential JWT's payload to extract the `sub` (space URI) without verifying.
pub fn peek_credential_sub(token: &str) -> Option<String> {
    let parts: Vec<&str> = token.split('.').collect();
    if parts.len() != 3 {
        return None;
    }
    let payload_bytes = URL_SAFE_NO_PAD.decode(parts[1]).ok()?;
    let claims: SpaceCredentialClaims = serde_json::from_slice(&payload_bytes).ok()?;
    Some(claims.sub)
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DelegationTokenClaims {
    pub iss: String, // User DID
    pub sub: String, // Space URI (at://...)
    pub aud: String, // Space host (did#atproto_space_host)
    pub iat: u64,
    pub exp: u64,
    pub jti: String, // Random nonce
}

pub fn sign_delegation_token(
    claims: &DelegationTokenClaims,
    signing_key: &K256SigningKey,
) -> Result<String, AppError> {
    let header = serde_json::json!({
        "alg": "ES256K",
        "typ": DELEGATION_TOKEN_TYP,
        "kid": DELEGATION_TOKEN_KID,
    });

    let header_b64 = URL_SAFE_NO_PAD.encode(serde_json::to_vec(&header).unwrap());
    let payload_b64 = URL_SAFE_NO_PAD.encode(serde_json::to_vec(claims).unwrap());

    let message = format!("{}.{}", header_b64, payload_b64);
    let signature: K256Signature = signing_key.sign(message.as_bytes());
    let sig_b64 = URL_SAFE_NO_PAD.encode(signature.to_bytes());

    Ok(format!("{}.{}.{}", header_b64, payload_b64, sig_b64))
}

/// Verify a delegation token, accepting any of `accepted_aud`.
///
/// Callers pass both `{did}#atproto_space_host` and `{did}#atproto_pds`: proposal
/// 0016 makes the dedicated service entry optional, and an authority that
/// publishes none is addressed at its PDS endpoint instead.
pub fn verify_delegation_token(
    token: &str,
    verifying_key: &K256VerifyingKey,
    accepted_aud: &[&str],
) -> Result<DelegationTokenClaims, AppError> {
    verify_delegation_token_with_key(
        token,
        &SpaceVerifyingKey::K256(*verifying_key),
        accepted_aud,
    )
}

/// Verify a delegation token minted by the account itself, as a PDS that serves
/// spaces does, against the account's `#atproto` key in its DID document.
pub async fn verify_account_delegation_token(
    token: &str,
    http: &reqwest::Client,
    plc_url: &str,
    accepted_aud: &[&str],
) -> Result<DelegationTokenClaims, AppError> {
    let (_, claims) = peek_jwt::<DelegationTokenClaims>(token)
        .ok_or_else(|| AppError::Auth("invalid delegation token format".into()))?;
    let did_doc = profile::resolve_did_document(http, plc_url, &claims.iss).await?;
    let key = delegation_signing_key(&did_doc, &claims.iss)?;
    verify_delegation_token_with_key(token, &key, accepted_aud)
}

/// The account's `#atproto` key: the only one a delegation token may be signed
/// with, whatever other keys the DID document lists.
fn delegation_signing_key(
    did_doc: &profile::DidDocument,
    iss: &str,
) -> Result<SpaceVerifyingKey, AppError> {
    let qualified = format!("{iss}{DELEGATION_TOKEN_KID}");
    let method = did_doc
        .verification_method
        .iter()
        .find(|v| v.id == DELEGATION_TOKEN_KID || v.id == qualified)
        .ok_or_else(|| {
            AppError::Auth(format!(
                "delegation token signer has no {DELEGATION_TOKEN_KID} key"
            ))
        })?;
    let multibase = method.public_key_multibase.as_deref().ok_or_else(|| {
        AppError::Auth(format!(
            "{DELEGATION_TOKEN_KID} verification method missing publicKeyMultibase"
        ))
    })?;
    multikey_to_space_key(multibase)
}

/// An unverified JWT's header and claims.
fn peek_jwt<T: serde::de::DeserializeOwned>(token: &str) -> Option<(serde_json::Value, T)> {
    let mut parts = token.split('.');
    let header = serde_json::from_slice(&URL_SAFE_NO_PAD.decode(parts.next()?).ok()?).ok()?;
    let claims = serde_json::from_slice(&URL_SAFE_NO_PAD.decode(parts.next()?).ok()?).ok()?;
    Some((header, claims))
}

/// Verify a delegation token against a known key of either curve.
pub fn verify_delegation_token_with_key(
    token: &str,
    verifying_key: &SpaceVerifyingKey,
    accepted_aud: &[&str],
) -> Result<DelegationTokenClaims, AppError> {
    let parts: Vec<&str> = token.split('.').collect();
    if parts.len() != 3 {
        return Err(AppError::Auth("invalid delegation token format".into()));
    }

    let header_bytes = URL_SAFE_NO_PAD
        .decode(parts[0])
        .map_err(|_| AppError::Auth("invalid delegation token header encoding".into()))?;
    let header: serde_json::Value = serde_json::from_slice(&header_bytes)
        .map_err(|_| AppError::Auth("invalid delegation token header".into()))?;

    let expected_alg = match verifying_key {
        SpaceVerifyingKey::P256(_) => "ES256",
        SpaceVerifyingKey::K256(_) => "ES256K",
    };
    if header["alg"].as_str() != Some(expected_alg) {
        return Err(AppError::Auth(format!(
            "delegation token alg must be {expected_alg} for the signer's key"
        )));
    }

    if header["typ"].as_str() != Some(DELEGATION_TOKEN_TYP) {
        return Err(AppError::Auth(format!(
            "delegation token typ must be {DELEGATION_TOKEN_TYP}"
        )));
    }

    if header["kid"].as_str() != Some(DELEGATION_TOKEN_KID) {
        return Err(AppError::Auth(format!(
            "delegation token kid must be {DELEGATION_TOKEN_KID}"
        )));
    }

    let message = format!("{}.{}", parts[0], parts[1]);
    let sig_bytes = URL_SAFE_NO_PAD
        .decode(parts[2])
        .map_err(|_| AppError::Auth("invalid delegation token signature encoding".into()))?;
    verifying_key
        .verify(message.as_bytes(), &sig_bytes)
        .map_err(|_| AppError::Auth("delegation token signature verification failed".into()))?;

    let payload_bytes = URL_SAFE_NO_PAD
        .decode(parts[1])
        .map_err(|_| AppError::Auth("invalid delegation token payload encoding".into()))?;
    let claims: DelegationTokenClaims = serde_json::from_slice(&payload_bytes)
        .map_err(|_| AppError::Auth("invalid delegation token payload".into()))?;

    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs();

    if now >= claims.exp {
        return Err(AppError::Auth("delegation token has expired".into()));
    }

    if !accepted_aud.iter().any(|a| *a == claims.aud) {
        return Err(AppError::Auth(
            "delegation token audience does not match this host".into(),
        ));
    }

    Ok(claims)
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SpaceCredentialClaims {
    pub iss: String, // Space authority DID
    pub sub: String, // Space URI (at://...)
    pub iat: u64,
    pub exp: u64,
    pub jti: String, // Random nonce
    /// The key the credential is bound to. Requests using the credential must be
    /// signed by it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cnf: Option<Confirmation>,
}

/// An RFC 7800 confirmation claim naming the bound key.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Confirmation {
    /// A P-256 `did:key`.
    pub kid: String,
}

pub fn sign_credential(
    claims: &SpaceCredentialClaims,
    private_jwk: &serde_json::Value,
) -> Result<String, AppError> {
    let d_b64 = private_jwk["d"]
        .as_str()
        .ok_or_else(|| AppError::Internal("signing key missing d parameter".into()))?;

    let d_bytes = URL_SAFE_NO_PAD
        .decode(d_b64)
        .map_err(|_| AppError::Internal("invalid signing key d parameter".into()))?;

    let signing_key = SigningKey::from_slice(&d_bytes[..])
        .map_err(|e| AppError::Internal(format!("invalid signing key: {e}")))?;

    sign_credential_with_key(claims, &signing_key)
}

/// Sign a credential with a P-256 key published as `#atproto_space`.
pub fn sign_credential_with_key(
    claims: &SpaceCredentialClaims,
    signing_key: &SigningKey,
) -> Result<String, AppError> {
    sign_credential_with_kid(claims, signing_key, "#atproto_space")
}

/// Sign a credential with a P-256 key, naming it `kid` in the header. A space
/// on its own DID names `#atproto`, as Proposal 0016 requires.
pub fn sign_credential_with_kid(
    claims: &SpaceCredentialClaims,
    signing_key: &SigningKey,
    kid: &str,
) -> Result<String, AppError> {
    let header = serde_json::json!({
        "alg": "ES256",
        "typ": SPACE_CREDENTIAL_TYP,
        "kid": kid,
    });

    let header_b64 = URL_SAFE_NO_PAD.encode(serde_json::to_vec(&header).unwrap());
    let payload_b64 = URL_SAFE_NO_PAD.encode(serde_json::to_vec(claims).unwrap());

    let message = format!("{}.{}", header_b64, payload_b64);
    // @atproto/crypto refuses high-S signatures, and peers verify with it.
    let signature: Signature = signing_key.sign(message.as_bytes());
    let signature = signature.normalize_s();
    let sig_b64 = URL_SAFE_NO_PAD.encode(signature.to_bytes());

    Ok(format!("{}.{}.{}", header_b64, payload_b64, sig_b64))
}

/// How far ahead of this clock a credential's `iat` may be.
pub const CREDENTIAL_CLOCK_SKEW_SECS: u64 = 5;

/// The longest lifetime a space credential may have.
pub const MAX_CREDENTIAL_TTL_SECS: u64 = 60 * 60;

/// Proposal 0016's limits on a credential beyond its expiry: issued no later
/// than now, give or take clock skew, for at most an hour, and revocable by a
/// non-empty `jti`.
fn check_credential_lifetime(claims: &SpaceCredentialClaims, now: u64) -> Result<(), AppError> {
    if claims.jti.is_empty() {
        return Err(AppError::Auth("credential has no jti".into()));
    }
    if claims.iat > now + CREDENTIAL_CLOCK_SKEW_SECS {
        return Err(AppError::Auth("credential was issued in the future".into()));
    }
    if claims.exp <= claims.iat || claims.exp - claims.iat > MAX_CREDENTIAL_TTL_SECS {
        return Err(AppError::Auth("credential lifetime is invalid".into()));
    }
    Ok(())
}

/// Verify a space credential against a key resolved from a DID document.
///
/// Accepts `ES256` or `ES256K` according to the curve of the key. An authority
/// on a stock PDS signs with its secp256k1 `#atproto` key, so accepting only
/// `ES256` would reject every such credential.
/// Why a credential failed: before its signature verified, when nothing in it
/// can be trusted, or after, when it is the issuer's own.
#[derive(Debug)]
pub enum CredentialFailure {
    Unverified(AppError),
    Verified(AppError),
}

impl From<CredentialFailure> for AppError {
    fn from(failure: CredentialFailure) -> Self {
        match failure {
            CredentialFailure::Unverified(e) | CredentialFailure::Verified(e) => e,
        }
    }
}

pub fn verify_credential_with_key(
    token: &str,
    key: &SpaceVerifyingKey,
) -> Result<SpaceCredentialClaims, AppError> {
    Ok(verify_credential_staged(token, key)?)
}

/// [`verify_credential_with_key`], telling a failure before the signature
/// verified from one after.
pub fn verify_credential_staged(
    token: &str,
    key: &SpaceVerifyingKey,
) -> Result<SpaceCredentialClaims, CredentialFailure> {
    let unverified = CredentialFailure::Unverified;
    let verified = CredentialFailure::Verified;
    let parts: Vec<&str> = token.split('.').collect();
    if parts.len() != 3 {
        return Err(unverified(AppError::Auth(
            "invalid credential format".into(),
        )));
    }

    let header_bytes = URL_SAFE_NO_PAD
        .decode(parts[0])
        .map_err(|_| unverified(AppError::Auth("invalid credential header encoding".into())))?;
    let header: serde_json::Value = serde_json::from_slice(&header_bytes)
        .map_err(|_| unverified(AppError::Auth("invalid credential header".into())))?;

    let expected_alg = match key {
        SpaceVerifyingKey::P256(_) => "ES256",
        SpaceVerifyingKey::K256(_) => "ES256K",
    };
    if header["alg"].as_str() != Some(expected_alg) {
        return Err(unverified(AppError::Auth(format!(
            "credential alg must be {expected_alg} for the issuer's signing key"
        ))));
    }

    if header["typ"].as_str() != Some(SPACE_CREDENTIAL_TYP) {
        return Err(unverified(AppError::Auth(format!(
            "credential typ must be {SPACE_CREDENTIAL_TYP}"
        ))));
    }

    let message = format!("{}.{}", parts[0], parts[1]);
    let sig_bytes = URL_SAFE_NO_PAD.decode(parts[2]).map_err(|_| {
        unverified(AppError::Auth(
            "invalid credential signature encoding".into(),
        ))
    })?;
    key.verify(message.as_bytes(), &sig_bytes).map_err(|_| {
        unverified(AppError::Auth(
            "credential signature verification failed".into(),
        ))
    })?;

    let payload_bytes = URL_SAFE_NO_PAD
        .decode(parts[1])
        .map_err(|_| verified(AppError::Auth("invalid credential payload encoding".into())))?;
    let claims: SpaceCredentialClaims = serde_json::from_slice(&payload_bytes)
        .map_err(|_| verified(AppError::Auth("invalid credential payload".into())))?;

    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs();
    if now >= claims.exp {
        return Err(verified(AppError::Auth("credential has expired".into())));
    }
    check_credential_lifetime(&claims, now).map_err(verified)?;

    Ok(claims)
}

pub fn verify_credential(
    token: &str,
    public_jwk: &serde_json::Value,
) -> Result<SpaceCredentialClaims, AppError> {
    let parts: Vec<&str> = token.split('.').collect();
    if parts.len() != 3 {
        return Err(AppError::Auth("invalid credential format".into()));
    }

    let header_bytes = URL_SAFE_NO_PAD
        .decode(parts[0])
        .map_err(|_| AppError::Auth("invalid credential header encoding".into()))?;
    let header: serde_json::Value = serde_json::from_slice(&header_bytes)
        .map_err(|_| AppError::Auth("invalid credential header".into()))?;

    if header["alg"].as_str() != Some("ES256") {
        return Err(AppError::Auth("credential alg must be ES256".into()));
    }

    if header["typ"].as_str() != Some(SPACE_CREDENTIAL_TYP) {
        return Err(AppError::Auth(format!(
            "credential typ must be {SPACE_CREDENTIAL_TYP}"
        )));
    }

    let verifying_key = p256_jwk_to_verifying_key(public_jwk)?;

    let message = format!("{}.{}", parts[0], parts[1]);
    let sig_bytes = URL_SAFE_NO_PAD
        .decode(parts[2])
        .map_err(|_| AppError::Auth("invalid credential signature encoding".into()))?;
    let signature = Signature::from_slice(sig_bytes.as_slice())
        .map_err(|_| AppError::Auth("invalid credential signature format".into()))?;

    verifying_key
        .verify(message.as_bytes(), &signature)
        .map_err(|_| AppError::Auth("credential signature verification failed".into()))?;

    let payload_bytes = URL_SAFE_NO_PAD
        .decode(parts[1])
        .map_err(|_| AppError::Auth("invalid credential payload encoding".into()))?;
    let claims: SpaceCredentialClaims = serde_json::from_slice(&payload_bytes)
        .map_err(|_| AppError::Auth("invalid credential payload".into()))?;

    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs();

    if now >= claims.exp {
        return Err(AppError::Auth("credential has expired".into()));
    }
    check_credential_lifetime(&claims, now)?;

    Ok(claims)
}

/// Extract a P-256 verifying key from a JWK.
pub fn p256_jwk_to_verifying_key(jwk: &serde_json::Value) -> Result<VerifyingKey, AppError> {
    let x_b64 = jwk["x"]
        .as_str()
        .ok_or_else(|| AppError::Auth("JWK missing x".into()))?;
    let y_b64 = jwk["y"]
        .as_str()
        .ok_or_else(|| AppError::Auth("JWK missing y".into()))?;

    let x_bytes = URL_SAFE_NO_PAD
        .decode(x_b64)
        .map_err(|_| AppError::Auth("invalid JWK x".into()))?;
    let y_bytes = URL_SAFE_NO_PAD
        .decode(y_b64)
        .map_err(|_| AppError::Auth("invalid JWK y".into()))?;

    let mut sec1 = Vec::with_capacity(65);
    sec1.push(0x04);
    sec1.extend_from_slice(&x_bytes);
    sec1.extend_from_slice(&y_bytes);

    VerifyingKey::from_sec1_bytes(&sec1)
        .map_err(|_| AppError::Auth("invalid P-256 public key".into()))
}

/// Decode a `publicKeyMultibase` into a verifying key, accepting both curves
/// atproto accounts use.
///
/// Multicodec prefixes: P-256 is `0x1200` (varint `80 24`), secp256k1 is `0xe7`
/// (varint `e7 01`).
pub fn multikey_to_space_key(public_key_multibase: &str) -> Result<SpaceVerifyingKey, AppError> {
    let (_base, key_bytes) = multibase::decode(public_key_multibase)
        .map_err(|e| AppError::Auth(format!("invalid multibase encoding: {e}")))?;

    if key_bytes.len() < 2 {
        return Err(AppError::Auth("multikey is too short".into()));
    }

    match (key_bytes[0], key_bytes[1]) {
        (0x80, 0x24) => {
            let key = VerifyingKey::from_sec1_bytes(&key_bytes[2..])
                .map_err(|_| AppError::Auth("invalid P-256 public key bytes".into()))?;
            Ok(SpaceVerifyingKey::P256(key))
        }
        (0xe7, 0x01) => {
            let key = K256VerifyingKey::from_sec1_bytes(&key_bytes[2..])
                .map_err(|_| AppError::Auth("invalid secp256k1 public key bytes".into()))?;
            Ok(SpaceVerifyingKey::K256(key))
        }
        _ => Err(AppError::Auth(
            "public key is neither a P-256 nor a secp256k1 multicodec key".into(),
        )),
    }
}

/// Resolve the key a space authority's credentials verify against.
///
/// Proposal 0016 makes `#atproto_space` optional: when it is absent the space
/// signing key is the account's `#atproto` key, which is the case for every
/// authority hosted on a stock PDS. A dedicated entry that is present but
/// malformed is an error, not a reason to fall back, so a misconfigured
/// authority is never verified against a key it did not nominate.
pub fn resolve_space_key(did_doc: &profile::DidDocument) -> Result<SpaceVerifyingKey, AppError> {
    // `ends_with("#atproto")` cannot match "#atproto_space", so these are disjoint.
    if let Some(vm) = did_doc
        .verification_method
        .iter()
        .find(|v| v.id.ends_with("#atproto_space"))
    {
        let mb = vm.public_key_multibase.as_deref().ok_or_else(|| {
            AppError::Auth("#atproto_space verification method missing publicKeyMultibase".into())
        })?;
        return multikey_to_space_key(mb);
    }

    let vm = did_doc
        .verification_method
        .iter()
        .find(|v| v.id.ends_with("#atproto"))
        .ok_or_else(|| {
            AppError::Auth(
                "issuer DID has neither an #atproto_space nor an #atproto verification method"
                    .into(),
            )
        })?;
    let mb = vm.public_key_multibase.as_deref().ok_or_else(|| {
        AppError::Auth("#atproto verification method missing publicKeyMultibase".into())
    })?;
    multikey_to_space_key(mb)
}

/// Convert a multibase-encoded P-256 public key (from a DID doc `publicKeyMultibase`)
/// into a JWK suitable for `verify_credential`.
pub fn multikey_to_p256_jwk(public_key_multibase: &str) -> Result<serde_json::Value, AppError> {
    let (_base, key_bytes) = multibase::decode(public_key_multibase)
        .map_err(|e| AppError::Auth(format!("invalid multibase encoding: {e}")))?;

    // P-256 multicodec prefix: varint 0x1200 → bytes [0x80, 0x24]
    if key_bytes.len() < 2 || key_bytes[0] != 0x80 || key_bytes[1] != 0x24 {
        return Err(AppError::Auth(
            "public key is not a P-256 multicodec key".into(),
        ));
    }

    let compressed = &key_bytes[2..];
    let verifying_key = VerifyingKey::from_sec1_bytes(compressed)
        .map_err(|_| AppError::Auth("invalid P-256 public key bytes".into()))?;

    let point = verifying_key.to_sec1_point(false);
    let x = point
        .x()
        .ok_or_else(|| AppError::Auth("failed to extract x coordinate".into()))?;
    let y = point
        .y()
        .ok_or_else(|| AppError::Auth("failed to extract y coordinate".into()))?;

    Ok(serde_json::json!({
        "kty": "EC",
        "crv": "P-256",
        "x": URL_SAFE_NO_PAD.encode(x),
        "y": URL_SAFE_NO_PAD.encode(y),
    }))
}

/// Verify a space credential JWT issued by an external space host.
///
/// Resolves the issuer's DID document, extracts the `#atproto_space` signing key,
/// and verifies the JWT signature and expiry.
pub async fn verify_external_credential(
    token: &str,
    http: &reqwest::Client,
    plc_url: &str,
) -> Result<SpaceCredentialClaims, AppError> {
    let parts: Vec<&str> = token.split('.').collect();
    if parts.len() != 3 {
        return Err(AppError::Auth("invalid credential format".into()));
    }

    let payload_bytes = URL_SAFE_NO_PAD
        .decode(parts[1])
        .map_err(|_| AppError::Auth("invalid credential payload encoding".into()))?;
    let peek: SpaceCredentialClaims = serde_json::from_slice(&payload_bytes)
        .map_err(|_| AppError::Auth("invalid credential payload".into()))?;

    let did_doc = profile::resolve_did_document(http, plc_url, &peek.iss).await?;

    let key = resolve_space_key(&did_doc)?;
    verify_credential_with_key(token, &key)
}

pub fn make_jti() -> String {
    Uuid::new_v4().to_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::oauth::keys::generate_dpop_keypair;

    fn make_claims() -> SpaceCredentialClaims {
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_secs();
        SpaceCredentialClaims {
            cnf: None,
            iss: "did:plc:spaceowner".into(),
            sub: "at://did:plc:spaceowner/space/com.example.forum/main".into(),
            iat: now,
            exp: now + DEFAULT_CREDENTIAL_TTL_SECS,
            jti: make_jti(),
        }
    }

    /// @atproto/crypto refuses high-S signatures unless a caller opts out,
    /// and the reference PDS verifies credentials without opting out.
    #[test]
    fn credential_signatures_are_low_s() {
        let keypair = generate_dpop_keypair().unwrap();
        for _ in 0..64 {
            let token = sign_credential(&make_claims(), &keypair.private_jwk).unwrap();
            let sig_bytes = URL_SAFE_NO_PAD
                .decode(token.rsplit('.').next().unwrap())
                .unwrap();
            let sig = Signature::from_slice(&sig_bytes).unwrap();
            assert_eq!(
                sig.normalize_s().to_bytes(),
                sig.to_bytes(),
                "high-S signature"
            );
        }
    }

    #[test]
    fn sign_and_verify_roundtrip() {
        let keypair = generate_dpop_keypair().unwrap();
        let claims = make_claims();

        let token = sign_credential(&claims, &keypair.private_jwk).unwrap();
        let verified = verify_credential(&token, &keypair.public_jwk).unwrap();

        assert_eq!(verified.iss, claims.iss);
        assert_eq!(verified.sub, claims.sub);
        assert_eq!(verified.iat, claims.iat);
        assert_eq!(verified.exp, claims.exp);
        assert_eq!(verified.jti, claims.jti);
    }

    #[test]
    fn verify_rejects_tampered_payload() {
        let keypair = generate_dpop_keypair().unwrap();
        let claims = make_claims();
        let token = sign_credential(&claims, &keypair.private_jwk).unwrap();

        let parts: Vec<&str> = token.split('.').collect();
        let mut payload_bytes = URL_SAFE_NO_PAD.decode(parts[1]).unwrap();
        payload_bytes[0] ^= 0xFF;
        let tampered_payload = URL_SAFE_NO_PAD.encode(&payload_bytes);
        let tampered = format!("{}.{}.{}", parts[0], tampered_payload, parts[2]);

        let result = verify_credential(&tampered, &keypair.public_jwk);
        assert!(result.is_err());
    }

    #[test]
    fn verify_rejects_wrong_key() {
        let keypair1 = generate_dpop_keypair().unwrap();
        let keypair2 = generate_dpop_keypair().unwrap();
        let claims = make_claims();
        let token = sign_credential(&claims, &keypair1.private_jwk).unwrap();

        let result = verify_credential(&token, &keypair2.public_jwk);
        assert!(result.is_err());
    }

    #[test]
    fn verify_rejects_expired() {
        let keypair = generate_dpop_keypair().unwrap();
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_secs();
        let claims = SpaceCredentialClaims {
            cnf: None,
            iss: "did:plc:owner".into(),
            sub: "at://did:plc:owner/space/com.example.test/main".into(),
            iat: now - 7200,
            exp: now - 3600,
            jti: make_jti(),
        };

        let token = sign_credential(&claims, &keypair.private_jwk).unwrap();
        let result = verify_credential(&token, &keypair.public_jwk);
        assert!(result.is_err());
        assert!(result.unwrap_err().to_string().contains("expired"));
    }

    #[test]
    fn a_failure_after_the_signature_is_told_from_one_before() {
        let key = p256::ecdsa::SigningKey::from_slice(&[3u8; 32]).unwrap();
        let other = p256::ecdsa::SigningKey::from_slice(&[4u8; 32]).unwrap();
        let verifying = SpaceVerifyingKey::P256(*key.verifying_key());
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_secs();
        let expired = SpaceCredentialClaims {
            cnf: None,
            iss: "did:plc:owner".into(),
            sub: "at://did:plc:owner/space/com.example.test/main".into(),
            iat: now - 7200,
            exp: now - 3600,
            jti: make_jti(),
        };
        let genuine = sign_credential_with_key(&expired, &key).unwrap();
        assert!(matches!(
            verify_credential_staged(&genuine, &verifying),
            Err(CredentialFailure::Verified(e)) if e.to_string().contains("expired")
        ));
        let forged = sign_credential_with_key(&expired, &other).unwrap();
        assert!(matches!(
            verify_credential_staged(&forged, &verifying),
            Err(CredentialFailure::Unverified(_))
        ));
    }

    fn verify_with_times(
        iat_offset: i64,
        lifetime: i64,
        jti: &str,
    ) -> Result<SpaceCredentialClaims, AppError> {
        let keypair = generate_dpop_keypair().unwrap();
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_secs() as i64;
        let iat = now + iat_offset;
        let claims = SpaceCredentialClaims {
            cnf: None,
            iss: "did:plc:owner".into(),
            sub: "at://did:plc:owner/space/com.example.test/main".into(),
            iat: iat as u64,
            exp: (iat + lifetime) as u64,
            jti: jti.into(),
        };
        let token = sign_credential(&claims, &keypair.private_jwk).unwrap();
        verify_credential(&token, &keypair.public_jwk)
    }

    #[test]
    fn verify_accepts_an_hour_long_credential() {
        assert!(verify_with_times(0, 3600, "jti").is_ok());
    }

    #[test]
    fn verify_rejects_a_credential_longer_than_an_hour() {
        assert!(verify_with_times(0, 3601, "jti").is_err());
    }

    #[test]
    fn verify_rejects_a_credential_that_expires_before_it_is_issued() {
        assert!(verify_with_times(2, 0, "jti").is_err());
    }

    #[test]
    fn verify_rejects_a_credential_issued_in_the_future() {
        assert!(verify_with_times(60, 600, "jti").is_err());
        assert!(
            verify_with_times(3, 600, "jti").is_ok(),
            "within clock skew"
        );
    }

    #[test]
    fn verify_rejects_a_credential_without_a_jti() {
        assert!(verify_with_times(0, 600, "").is_err());
    }

    #[test]
    fn verify_rejects_invalid_format() {
        let keypair = generate_dpop_keypair().unwrap();
        let result = verify_credential("not-a-jwt", &keypair.public_jwk);
        assert!(result.is_err());
    }

    fn make_k256_signing_key() -> K256SigningKey {
        let key_bytes = [0x42u8; 32];
        K256SigningKey::from_slice(&key_bytes[..]).expect("valid key")
    }

    fn make_delegation_claims() -> DelegationTokenClaims {
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_secs();
        DelegationTokenClaims {
            iss: "did:plc:member".into(),
            sub: "at://did:plc:space/space/com.example.forum/main".into(),
            aud: "did:plc:space#atproto_space_host".into(),
            iat: now,
            exp: now + DELEGATION_TOKEN_TTL_SECS,
            jti: make_jti(),
        }
    }

    #[test]
    fn delegation_sign_and_verify_roundtrip() {
        let signing_key = make_k256_signing_key();
        let verifying_key = K256VerifyingKey::from(&signing_key);
        let claims = make_delegation_claims();

        let token = sign_delegation_token(&claims, &signing_key).unwrap();
        let verified =
            verify_delegation_token(&token, &verifying_key, &[claims.aud.as_str()]).unwrap();

        assert_eq!(verified.iss, claims.iss);
        assert_eq!(verified.sub, claims.sub);
        assert_eq!(verified.aud, claims.aud);
        assert_eq!(verified.jti, claims.jti);
    }

    #[test]
    fn delegation_rejects_wrong_key() {
        let signing_key = make_k256_signing_key();
        let other_key = K256SigningKey::from_slice(&[0x99u8; 32][..]).unwrap();
        let verifying_key = K256VerifyingKey::from(&other_key);
        let claims = make_delegation_claims();

        let token = sign_delegation_token(&claims, &signing_key).unwrap();
        let result = verify_delegation_token(&token, &verifying_key, &[claims.aud.as_str()]);
        assert!(result.is_err());
    }

    #[test]
    fn delegation_rejects_wrong_aud() {
        let signing_key = make_k256_signing_key();
        let verifying_key = K256VerifyingKey::from(&signing_key);
        let claims = make_delegation_claims();

        let token = sign_delegation_token(&claims, &signing_key).unwrap();
        let result = verify_delegation_token(
            &token,
            &verifying_key,
            &["did:plc:wrong#atproto_space_host"],
        );
        assert!(result.is_err());
        assert!(result.unwrap_err().to_string().contains("audience"));
    }

    #[test]
    fn delegation_rejects_expired() {
        let signing_key = make_k256_signing_key();
        let verifying_key = K256VerifyingKey::from(&signing_key);
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_secs();
        let claims = DelegationTokenClaims {
            iss: "did:plc:member".into(),
            sub: "at://did:plc:space/space/com.example.forum/main".into(),
            aud: "did:plc:space#atproto_space_host".into(),
            iat: now - 120,
            exp: now - 60,
            jti: make_jti(),
        };

        let token = sign_delegation_token(&claims, &signing_key).unwrap();
        let result = verify_delegation_token(&token, &verifying_key, &[claims.aud.as_str()]);
        assert!(result.is_err());
        assert!(result.unwrap_err().to_string().contains("expired"));
    }

    #[test]
    fn delegation_rejects_wrong_typ() {
        let signing_key = make_k256_signing_key();
        let verifying_key = K256VerifyingKey::from(&signing_key);
        let claims = make_delegation_claims();

        // Craft a token with wrong typ
        let header = serde_json::json!({ "alg": "ES256K", "typ": "wrong-typ", "kid": "#atproto" });
        let header_b64 = URL_SAFE_NO_PAD.encode(serde_json::to_vec(&header).unwrap());
        let payload_b64 = URL_SAFE_NO_PAD.encode(serde_json::to_vec(&claims).unwrap());
        let message = format!("{}.{}", header_b64, payload_b64);
        let sig: K256Signature = signing_key.sign(message.as_bytes());
        let token = format!(
            "{}.{}.{}",
            header_b64,
            payload_b64,
            URL_SAFE_NO_PAD.encode(sig.to_bytes())
        );

        let result = verify_delegation_token(&token, &verifying_key, &[claims.aud.as_str()]);
        assert!(result.is_err());
        assert!(result.unwrap_err().to_string().contains("typ"));
    }

    /// A delegation token for `claims` signed by `key`, with `header` as given.
    fn sign_with_header(
        header: serde_json::Value,
        claims: &DelegationTokenClaims,
        key: &K256SigningKey,
    ) -> String {
        let header_b64 = URL_SAFE_NO_PAD.encode(serde_json::to_vec(&header).unwrap());
        let payload_b64 = URL_SAFE_NO_PAD.encode(serde_json::to_vec(claims).unwrap());
        let message = format!("{header_b64}.{payload_b64}");
        let sig: K256Signature = key.sign(message.as_bytes());
        format!(
            "{header_b64}.{payload_b64}.{}",
            URL_SAFE_NO_PAD.encode(sig.to_bytes())
        )
    }

    /// `key` as a secp256k1 `publicKeyMultibase`.
    fn k256_multikey(key: &K256SigningKey) -> String {
        let mut bytes = vec![0xe7, 0x01];
        bytes.extend_from_slice(K256VerifyingKey::from(key).to_sec1_point(true).as_bytes());
        multibase::encode(multibase::Base::Base58Btc, bytes)
    }

    /// A DID document listing `methods` as (id, key) pairs.
    fn did_doc(methods: &[(&str, &K256SigningKey)]) -> profile::DidDocument {
        serde_json::from_value(serde_json::json!({
            "verificationMethod": methods
                .iter()
                .map(|(id, key)| serde_json::json!({
                    "id": id,
                    "type": "Multikey",
                    "publicKeyMultibase": k256_multikey(key),
                }))
                .collect::<Vec<_>>(),
        }))
        .unwrap()
    }

    #[test]
    fn delegation_requires_the_atproto_kid() {
        let key = make_k256_signing_key();
        let vk = SpaceVerifyingKey::K256(K256VerifyingKey::from(&key));
        let claims = make_delegation_claims();
        let aud = [claims.aud.as_str()];

        let good = sign_with_header(
            serde_json::json!({ "alg": "ES256K", "typ": DELEGATION_TOKEN_TYP, "kid": "#atproto" }),
            &claims,
            &key,
        );
        assert!(verify_delegation_token_with_key(&good, &vk, &aud).is_ok());

        // Signed by the right key, but naming anything else, or nothing.
        for header in [
            serde_json::json!({ "alg": "ES256K", "typ": DELEGATION_TOKEN_TYP }),
            serde_json::json!({ "alg": "ES256K", "typ": DELEGATION_TOKEN_TYP, "kid": "atproto" }),
            serde_json::json!({ "alg": "ES256K", "typ": DELEGATION_TOKEN_TYP, "kid": "#atproto_label" }),
            serde_json::json!({ "alg": "ES256K", "typ": DELEGATION_TOKEN_TYP, "kid": "did:plc:member#atproto" }),
        ] {
            let token = sign_with_header(header.clone(), &claims, &key);
            let err = verify_delegation_token_with_key(&token, &vk, &aud)
                .expect_err(&format!("must refuse {header}"));
            assert!(err.to_string().contains("kid"), "{err}");
        }
    }

    #[test]
    fn delegation_verifies_only_against_the_accounts_atproto_key() {
        let atproto = make_k256_signing_key();
        let other = K256SigningKey::from_slice(&[0x77u8; 32][..]).unwrap();
        let claims = make_delegation_claims();
        let aud = [claims.aud.as_str()];
        let doc = did_doc(&[("#atproto", &atproto), ("#atproto_label", &other)]);
        let key = delegation_signing_key(&doc, &claims.iss).unwrap();

        let header = |kid: &str| serde_json::json!({ "alg": "ES256K", "typ": DELEGATION_TOKEN_TYP, "kid": kid });
        let by_atproto = sign_with_header(header("#atproto"), &claims, &atproto);
        assert!(verify_delegation_token_with_key(&by_atproto, &key, &aud).is_ok());

        // Another key the account lists is not the account's delegation key,
        // whether the token names it or claims to be `#atproto`.
        let named = sign_with_header(header("#atproto_label"), &claims, &other);
        assert!(verify_delegation_token_with_key(&named, &key, &aud).is_err());
        let claimed = sign_with_header(header("#atproto"), &claims, &other);
        assert!(verify_delegation_token_with_key(&claimed, &key, &aud).is_err());
    }

    #[test]
    fn delegation_key_is_found_by_either_id_form_and_only_for_atproto() {
        let atproto = make_k256_signing_key();
        let other = K256SigningKey::from_slice(&[0x77u8; 32][..]).unwrap();
        let iss = "did:plc:member";

        assert!(delegation_signing_key(&did_doc(&[("#atproto", &atproto)]), iss).is_ok());
        assert!(
            delegation_signing_key(&did_doc(&[("did:plc:member#atproto", &atproto)]), iss).is_ok()
        );
        // A document with no `#atproto` key has no delegation key, even when it
        // lists others.
        let err = delegation_signing_key(&did_doc(&[("#atproto_label", &other)]), iss)
            .err()
            .expect("no #atproto key");
        assert!(err.to_string().contains("#atproto"), "{err}");
        // Another DID's `#atproto` key is not this account's.
        assert!(
            delegation_signing_key(&did_doc(&[("did:plc:someoneelse#atproto", &atproto)]), iss)
                .is_err()
        );
    }

    #[test]
    fn credential_has_space_credential_typ() {
        let keypair = generate_dpop_keypair().unwrap();
        let claims = make_claims();
        let token = sign_credential(&claims, &keypair.private_jwk).unwrap();
        assert_eq!(peek_jwt_typ(&token).as_deref(), Some(SPACE_CREDENTIAL_TYP));
    }

    #[test]
    fn delegation_has_delegation_typ() {
        let signing_key = make_k256_signing_key();
        let claims = make_delegation_claims();
        let token = sign_delegation_token(&claims, &signing_key).unwrap();
        assert_eq!(peek_jwt_typ(&token).as_deref(), Some(DELEGATION_TOKEN_TYP));
    }

    #[test]
    fn peek_jwt_typ_returns_none_for_garbage() {
        assert_eq!(peek_jwt_typ("not-a-jwt"), None);
        assert_eq!(peek_jwt_typ(""), None);
    }

    #[test]
    fn peek_credential_sub_extracts_space_uri() {
        let keypair = generate_dpop_keypair().unwrap();
        let claims = make_claims();
        let token = sign_credential(&claims, &keypair.private_jwk).unwrap();
        assert_eq!(
            peek_credential_sub(&token).as_deref(),
            Some("at://did:plc:spaceowner/space/com.example.forum/main")
        );
    }

    #[test]
    fn peek_credential_sub_returns_none_for_garbage() {
        assert_eq!(peek_credential_sub("not-a-jwt"), None);
    }

    #[test]
    fn verify_rejects_wrong_typ() {
        let keypair = generate_dpop_keypair().unwrap();
        let claims = make_claims();

        let d_b64 = keypair.private_jwk["d"].as_str().unwrap();
        let d_bytes = URL_SAFE_NO_PAD.decode(d_b64).unwrap();
        let signing_key = p256::ecdsa::SigningKey::from_slice(&d_bytes[..]).unwrap();

        let header = serde_json::json!({ "alg": "ES256", "typ": "JWT" });
        let header_b64 = URL_SAFE_NO_PAD.encode(serde_json::to_vec(&header).unwrap());
        let payload_b64 = URL_SAFE_NO_PAD.encode(serde_json::to_vec(&claims).unwrap());
        let message = format!("{}.{}", header_b64, payload_b64);
        let sig: p256::ecdsa::Signature =
            p256::ecdsa::signature::Signer::sign(&signing_key, message.as_bytes());
        let token = format!(
            "{}.{}.{}",
            header_b64,
            payload_b64,
            URL_SAFE_NO_PAD.encode(sig.to_bytes())
        );

        let result = verify_credential(&token, &keypair.public_jwk);
        assert!(result.is_err());
        assert!(result.unwrap_err().to_string().contains("typ"));
    }

    #[test]
    fn multikey_to_p256_jwk_invalid_multibase() {
        let result = multikey_to_p256_jwk("xabc123");
        assert!(result.is_err());
        assert!(result.unwrap_err().to_string().contains("multibase"));
    }

    #[test]
    fn multikey_to_p256_jwk_wrong_codec() {
        let mut bytes = vec![0x99u8, 0x99];
        bytes.extend_from_slice(&[0u8; 33]);
        let encoded = multibase::encode(multibase::Base::Base58Btc, &bytes);
        let result = multikey_to_p256_jwk(&encoded);
        assert!(result.is_err());
        assert!(result.unwrap_err().to_string().contains("P-256"));
    }
}

#[cfg(test)]
mod audience_tests {
    use super::*;

    fn signed(aud: &str) -> (String, K256VerifyingKey) {
        let sk = K256SigningKey::from_slice(&[0x55u8; 32]).unwrap();
        let vk = *sk.verifying_key();
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_secs();
        let claims = DelegationTokenClaims {
            iss: "did:plc:user".into(),
            sub: "at://did:plc:auth/space/com.example.forum/main".into(),
            aud: aud.to_string(),
            iat: now,
            exp: now + 60,
            jti: "nonce".into(),
        };
        (sign_delegation_token(&claims, &sk).unwrap(), vk)
    }

    const ACCEPTED: [&str; 2] = [
        "did:plc:auth#atproto_space_host",
        "did:plc:auth#atproto_pds",
    ];

    #[test]
    fn accepts_the_dedicated_space_host_audience() {
        let (token, vk) = signed("did:plc:auth#atproto_space_host");
        assert!(verify_delegation_token(&token, &vk, &ACCEPTED).is_ok());
    }

    #[test]
    fn accepts_the_pds_audience_when_no_space_host_is_published() {
        // See `verify_delegation_token` for why the PDS audience is accepted.
        let (token, vk) = signed("did:plc:auth#atproto_pds");
        assert!(verify_delegation_token(&token, &vk, &ACCEPTED).is_ok());
    }

    #[test]
    fn still_rejects_an_audience_for_a_different_host() {
        let (token, vk) = signed("did:plc:someoneelse#atproto_space_host");
        assert!(verify_delegation_token(&token, &vk, &ACCEPTED).is_err());
    }
}

#[cfg(test)]
mod key_resolution_tests {
    use super::*;

    fn doc_with(methods: &[(&str, &str)]) -> profile::DidDocument {
        profile::DidDocument {
            also_known_as: vec![],
            verification_method: methods
                .iter()
                .map(|(id, mb)| profile::DidVerificationMethod {
                    id: (*id).to_string(),
                    method_type: "Multikey".into(),
                    public_key_multibase: Some((*mb).to_string()),
                })
                .collect(),
            service: vec![],
        }
    }

    /// Real multibase keys, generated below, so the decoder is exercised rather
    /// than mocked.
    fn p256_multibase() -> String {
        let sk = SigningKey::from_slice(&[0x22u8; 32]).unwrap();
        let point = sk.verifying_key().to_sec1_point(true);
        let mut bytes = vec![0x80, 0x24];
        bytes.extend_from_slice(point.as_bytes());
        multibase::encode(multibase::Base::Base58Btc, bytes)
    }

    fn k256_multibase() -> String {
        let sk = K256SigningKey::from_slice(&[0x11u8; 32]).unwrap();
        let point = sk.verifying_key().to_sec1_point(true);
        let mut bytes = vec![0xe7, 0x01];
        bytes.extend_from_slice(point.as_bytes());
        multibase::encode(multibase::Base::Base58Btc, bytes)
    }

    #[test]
    fn prefers_the_dedicated_space_key_when_present() {
        let doc = doc_with(&[
            ("did:plc:test#atproto", &k256_multibase()),
            ("did:plc:test#atproto_space", &p256_multibase()),
        ]);
        assert!(matches!(
            resolve_space_key(&doc).expect("resolves"),
            SpaceVerifyingKey::P256(_)
        ));
    }

    #[test]
    fn falls_back_to_the_atproto_key_when_the_space_key_is_absent() {
        // The shape of every authority hosted on a stock PDS.
        let doc = doc_with(&[("did:plc:test#atproto", &k256_multibase())]);
        assert!(matches!(
            resolve_space_key(&doc).expect("falls back"),
            SpaceVerifyingKey::K256(_)
        ));
    }

    #[test]
    fn errors_when_the_dedicated_key_is_present_but_malformed() {
        let doc = doc_with(&[
            ("did:plc:test#atproto", &k256_multibase()),
            ("did:plc:test#atproto_space", "zNOTAVALIDMULTIBASE!!"),
        ]);
        assert!(resolve_space_key(&doc).is_err());
    }

    #[test]
    fn errors_when_no_usable_key_exists() {
        assert!(resolve_space_key(&doc_with(&[])).is_err());
    }

    #[test]
    fn atproto_suffix_match_does_not_capture_the_space_key() {
        // "...#atproto_space".ends_with("#atproto") is false, so a document with
        // only a space key must not be found by the fallback branch.
        let doc = doc_with(&[("did:plc:test#atproto_space", &p256_multibase())]);
        assert!(matches!(
            resolve_space_key(&doc).expect("resolves via the dedicated branch"),
            SpaceVerifyingKey::P256(_)
        ));
    }
}
