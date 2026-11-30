//! Proposal 0016's commit and record MACs, from the repo host's side.
//!
//! A syncer asks for a MAC with an ephemeral key share. The host derives the
//! same shared secret from the share and the author's `#atproto_kem` private
//! key, and answers with an HMAC over the commit or record it returned. See
//! [`crate::spaces::space_mac`] for the syncer's side, which this mirrors.
//!
//! Both revisions of the exchange are answered:
//!
//! - From the Nov 12 text, an RFC 9421 `Accept-Signature` request. The answer
//!   is a covered header (`Atproto-Space-Commit` or `Atproto-Space-Record`)
//!   and an `hmac-sha256` signature over it, keyed by the HPKE exported secret.
//! - The Oct 29 text's `Atproto-Space-Want-Mac`, answered with
//!   `Atproto-Space-Mac`, keyed by the DHKEM secret.
//!
//! A host can MAC only the repos whose KEM key it holds: on HappyView, the
//! repo of a space DID it created. A request it can't answer is refused with
//! `InvalidSpaceMac`, as is any malformed request.

use axum::http::{HeaderMap, HeaderName, HeaderValue, StatusCode};
use hmac::{Hmac, KeyInit, Mac};
use p256::{PublicKey, SecretKey};
use sha2::Sha256;

use crate::AppState;
use crate::error::AppError;
use crate::spaces::space_mac::{
    self, ACCEPT_SIGNATURE_HEADER, COMMIT_MAC_HEADER, COMMIT_MAC_PROFILE, COMMIT_MAC_TYPE,
    COMMIT_MAC_VERSION, Commit, MAC_ALG, MAC_HEADER, SIGNATURE_HEADER, SIGNATURE_INPUT_HEADER,
    WANT_MAC_HEADER,
};

/// The profile a record MAC is requested and answered under, and the header
/// it covers.
pub const RECORD_MAC_PROFILE: &str = "atproto-space-record";
pub const RECORD_MAC_HEADER: &str = "atproto-space-record";
/// The Oct 29 type and version of a record MAC.
const RECORD_MAC_TYPE: &str = "atproto-space-record";
const RECORD_MAC_VERSION: i64 = 1;
/// The commit profile's tag in a draft of the Nov 12 exchange. A request
/// tagged with it is answered as one tagged `atproto-space-commit`.
const COMMIT_TAG_ALIAS: &str = "atproto-space-repo";
/// The parameters a host fulfills. A syncer uses a new key share for each
/// request, so `created`, `expires` and `nonce` would add nothing.
const REQUEST_PARAMS: [&str; 3] = ["keyid", "tag", "alg"];

/// What a MAC covers.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Profile {
    /// A commit, on `getLatestCommit`, `getRepo` and `listRepoOps`.
    Commit,
    /// A single record, on `getRecord`.
    Record,
}

impl Profile {
    /// The tags a request for this profile may carry.
    fn tags(self) -> &'static [&'static str] {
        match self {
            Profile::Commit => &[COMMIT_MAC_PROFILE, COMMIT_TAG_ALIAS],
            Profile::Record => &[RECORD_MAC_PROFILE],
        }
    }

    fn covered_header(self) -> &'static str {
        match self {
            Profile::Commit => COMMIT_MAC_HEADER,
            Profile::Record => RECORD_MAC_HEADER,
        }
    }

    fn legacy_type(self) -> (&'static str, i64) {
        match self {
            Profile::Commit => (COMMIT_MAC_TYPE, COMMIT_MAC_VERSION),
            Profile::Record => (RECORD_MAC_TYPE, RECORD_MAC_VERSION),
        }
    }

    /// The components a MAC covers: the profile's header, flagged `sf`.
    fn components(self) -> Vec<sfv::Item> {
        let mut sf = sfv::Parameters::new();
        sf.insert(sfv::key_ref("sf").to_owned(), sfv::BareItem::Boolean(true));
        vec![sfv::Item::with_params(
            sfv::string_ref(self.covered_header()).to_owned(),
            sf,
        )]
    }
}

fn invalid_mac(message: impl Into<String>) -> AppError {
    AppError::XrpcError {
        status: StatusCode::BAD_REQUEST,
        code: "InvalidSpaceMac",
        message: message.into(),
    }
}

/// A Nov 12 MAC request, as `Accept-Signature` carried it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SignatureRequest {
    /// The label to answer under.
    pub label: String,
    /// The syncer's ephemeral key, a P-256 `did:key`.
    pub key_share: String,
    /// The requested parameters, serialized. The MAC is made under them as given.
    pub signature_params: String,
}

/// The MACs a request asked for, in either revision.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Requests {
    pub signature: Option<SignatureRequest>,
    /// The key share of an Oct 29 `Atproto-Space-Want-Mac` request.
    pub legacy: Option<String>,
}

impl Requests {
    pub fn is_empty(&self) -> bool {
        self.signature.is_none() && self.legacy.is_none()
    }
}

/// A header's value, with repeated lines joined as one field.
fn header_text(headers: &HeaderMap, name: &str) -> Result<Option<String>, AppError> {
    let values = headers
        .get_all(name)
        .iter()
        .map(|v| {
            v.to_str()
                .map_err(|_| invalid_mac(format!("malformed {name} header")))
        })
        .collect::<Result<Vec<_>, _>>()?;
    Ok((!values.is_empty()).then(|| values.join(", ")))
}

/// The MACs requested for `profile`, checked as far as the headers alone
/// allow. A malformed request is `InvalidSpaceMac`; requests for other
/// profiles are ignored.
pub fn parse_requests(headers: &HeaderMap, profile: Profile) -> Result<Requests, AppError> {
    let signature = match header_text(headers, ACCEPT_SIGNATURE_HEADER)? {
        Some(value) => parse_accept_signature(&value, profile)?,
        None => None,
    };
    let legacy = match header_text(headers, WANT_MAC_HEADER)? {
        Some(value) => Some(parse_want_mac(&value, profile)?),
        None => None,
    };
    // A key share that isn't a P-256 key is refused whether or not this host
    // can answer the request.
    for key_share in signature
        .as_ref()
        .map(|r| r.key_share.as_str())
        .into_iter()
        .chain(legacy.as_deref())
    {
        key_share_key(key_share)?;
    }
    Ok(Requests { signature, legacy })
}

/// The request tagged for `profile` in an `Accept-Signature` field, as the
/// reference's `parseMacRequest` reads it.
fn parse_accept_signature(
    value: &str,
    profile: Profile,
) -> Result<Option<SignatureRequest>, AppError> {
    let requests: sfv::Dictionary = sfv::Parser::new(value)
        .parse()
        .map_err(|_| invalid_mac("malformed Accept-Signature header"))?;
    let tagged: Vec<(&sfv::Key, &sfv::InnerList)> = requests
        .iter()
        .filter_map(|(label, entry)| match entry {
            sfv::ListEntry::InnerList(list)
                if list
                    .params
                    .get("tag")
                    .and_then(|t| t.as_string())
                    .is_some_and(|t| profile.tags().contains(&t.as_str())) =>
            {
                Some((label, list))
            }
            _ => None,
        })
        .collect();
    let (label, request) = match tagged.as_slice() {
        [] => return Ok(None),
        [one] => *one,
        _ => {
            return Err(invalid_mac(format!(
                "more than one MAC requested with tag {}",
                profile
                    .tags()
                    .iter()
                    .map(|t| format!("\"{t}\""))
                    .collect::<Vec<_>>()
                    .join(" or ")
            )));
        }
    };

    if request.items != profile.components() {
        return Err(invalid_mac(format!(
            "MAC must cover exactly (\"{}\";sf)",
            profile.covered_header()
        )));
    }
    if let Some(name) = request
        .params
        .keys()
        .find(|k| !REQUEST_PARAMS.contains(&k.as_str()))
    {
        return Err(invalid_mac(format!(
            "unsupported MAC parameter: {}",
            name.as_str()
        )));
    }
    if let Some(alg) = request.params.get("alg")
        && alg.as_string().map(|s| s.as_str()) != Some(MAC_ALG)
    {
        return Err(invalid_mac(format!("MAC algorithm must be {MAC_ALG}")));
    }
    let key_share = request
        .params
        .get("keyid")
        .and_then(|k| k.as_string())
        .map(|k| k.as_str().to_string())
        .filter(|k| k.starts_with("did:"))
        .ok_or_else(|| invalid_mac("missing or malformed keyid"))?;
    let signature_params =
        space_mac::serialize_inner_list(request).ok_or_else(|| invalid_mac("empty MAC request"))?;
    Ok(Some(SignatureRequest {
        label: label.as_str().to_string(),
        key_share,
        signature_params,
    }))
}

/// The key share of an `Atproto-Space-Want-Mac` request, which must name the
/// profile's type and version.
fn parse_want_mac(value: &str, profile: Profile) -> Result<String, AppError> {
    let dict: sfv::Dictionary = sfv::Parser::new(value)
        .parse()
        .map_err(|_| invalid_mac(format!("malformed {WANT_MAC_HEADER} header")))?;
    let item = |name: &str| -> Result<Option<sfv::BareItem>, AppError> {
        match dict.get(name) {
            None => Ok(None),
            Some(sfv::ListEntry::Item(item)) => Ok(Some(item.bare_item.clone())),
            Some(sfv::ListEntry::InnerList(_)) => Err(invalid_mac(format!(
                "malformed {WANT_MAC_HEADER} header field: {name}"
            ))),
        }
    };
    let (mac_type, version) = profile.legacy_type();
    if item("type")?
        .as_ref()
        .and_then(|v| v.as_string())
        .map(|s| s.as_str())
        != Some(mac_type)
    {
        return Err(invalid_mac(format!(
            "unsupported MAC type, expected {mac_type}"
        )));
    }
    if item("ver")?.as_ref().and_then(|v| v.as_integer()) != Some(sfv::integer(version)) {
        return Err(invalid_mac(format!(
            "unsupported MAC version for {mac_type}"
        )));
    }
    let key_share = item("key_share")?
        .as_ref()
        .and_then(|k| k.as_string())
        .map(|k| k.as_str().to_string())
        .filter(|k| k.starts_with("did:"))
        .ok_or_else(|| invalid_mac("missing or malformed key_share"))?;
    Ok(key_share)
}

/// A syncer's ephemeral key from its `did:key`, which must be P-256.
fn key_share_key(key_share: &str) -> Result<PublicKey, AppError> {
    let invalid = || invalid_mac("MAC key share must be a P-256 did:key");
    let encoded = key_share.strip_prefix("did:key:").ok_or_else(invalid)?;
    if !encoded.starts_with('z') {
        return Err(invalid());
    }
    let (_, bytes) = multibase::decode(encoded).map_err(|_| invalid())?;
    match bytes.as_slice() {
        [0x80, 0x24, point @ ..] if point.len() == 33 => {
            PublicKey::from_sec1_bytes(point).map_err(|_| invalid())
        }
        _ => Err(invalid()),
    }
}

/// The DHKEM shared secret for a syncer's key share, derived with the author's
/// KEM private key: the repo host's side of `encapsulate`.
pub fn decapsulate(author_kem: &SecretKey, key_share: &str) -> Result<[u8; 32], AppError> {
    let syncer = key_share_key(key_share)?;
    let dh = p256::ecdh::diffie_hellman(author_kem.to_nonzero_scalar(), syncer.as_affine());
    Ok(space_mac::derive_shared_secret(
        dh.raw_secret_bytes().as_slice(),
        &syncer,
        &author_kem.public_key(),
    ))
}

/// The secrets to answer a request's MACs with.
pub struct Answer {
    /// The Nov 12 request, with the HPKE exported secret.
    signature: Option<(SignatureRequest, [u8; 32])>,
    /// The Oct 29 DHKEM secret.
    legacy: Option<[u8; 32]>,
}

impl Answer {
    /// Derive the secrets for `requests` with the author's KEM key.
    pub fn new(author_kem: &SecretKey, requests: Requests) -> Result<Self, AppError> {
        let signature = match requests.signature {
            Some(request) => {
                let secret = decapsulate(author_kem, &request.key_share)?;
                Some((request, space_mac::export_secret(&secret)))
            }
            None => None,
        };
        let legacy = match requests.legacy {
            Some(key_share) => Some(decapsulate(author_kem, &key_share)?),
            None => None,
        };
        Ok(Self { signature, legacy })
    }
}

/// The secrets to answer the MACs `requests` asks for on `repo`, or `None`
/// when there's nothing to answer.
///
/// A host holds KEM keys only for its own space DIDs. A credential read that
/// asks for a MAC on any other repo is refused with `InvalidSpaceMac`, since
/// the reader would refuse the answer without one. An account reading with
/// its own session needs no MAC, so its read is served without one.
pub async fn answer(
    state: &AppState,
    requests: Requests,
    repo: &str,
    has_credential: bool,
) -> Result<Option<Answer>, AppError> {
    if requests.is_empty() {
        return Ok(None);
    }
    let keyring = state.config.keyring();
    let kem =
        crate::spaces::authority::kem_key(&state.db, state.db_backend, keyring.as_ref(), repo)
            .await?;
    match kem {
        Some(kem) => Answer::new(&kem, requests).map(Some),
        None if has_credential => Err(invalid_mac(format!(
            "this host can't MAC {repo}'s repo: it doesn't hold the repo's #atproto_kem key"
        ))),
        None => Ok(None),
    }
}

type Headers = Vec<(HeaderName, HeaderValue)>;

fn header_value(value: String) -> Result<HeaderValue, AppError> {
    HeaderValue::from_str(&value)
        .map_err(|_| AppError::Internal("a MAC header is not a valid header value".into()))
}

fn sf_string(value: &str) -> Result<&sfv::StringRef, AppError> {
    sfv::StringRef::from_str(value)
        .map_err(|_| AppError::Internal(format!("{value:?} can't be sent in a MAC header")))
}

fn hmac(secret: &[u8; 32], message: &[u8]) -> [u8; 32] {
    let mut mac =
        <Hmac<Sha256> as KeyInit>::new_from_slice(secret).expect("HMAC takes a key of any length");
    mac.update(message);
    mac.finalize().into_bytes().into()
}

impl Answer {
    /// The headers answering a Nov 12 request: the covered header, and the
    /// MAC over it under the requested label and parameters.
    fn signature_headers(
        &self,
        profile: Profile,
        covered: String,
        out: &mut Headers,
    ) -> Result<(), AppError> {
        let Some((request, secret)) = &self.signature else {
            return Ok(());
        };
        use base64::Engine;
        let base = space_mac::signature_base(
            profile.covered_header(),
            &covered,
            &request.signature_params,
        );
        let mac = base64::engine::general_purpose::STANDARD.encode(hmac(secret, base.as_bytes()));
        out.push((
            HeaderName::from_static(profile.covered_header()),
            header_value(covered)?,
        ));
        out.push((
            HeaderName::from_static(SIGNATURE_INPUT_HEADER),
            header_value(format!("{}={}", request.label, request.signature_params))?,
        ));
        out.push((
            HeaderName::from_static(SIGNATURE_HEADER),
            header_value(format!("{}=:{mac}:", request.label))?,
        ));
        Ok(())
    }

    /// The `Atproto-Space-Mac` header answering an Oct 29 request.
    fn legacy_header(
        &self,
        profile: Profile,
        mac: impl Fn(&[u8; 32]) -> Result<[u8; 32], AppError>,
        out: &mut Headers,
    ) -> Result<(), AppError> {
        let Some(secret) = &self.legacy else {
            return Ok(());
        };
        let (mac_type, version) = profile.legacy_type();
        let mac = mac(secret)?;
        let mut dict = sfv::DictSerializer::new();
        _ = dict.bare_item(sfv::key_ref("type"), sf_string(mac_type)?);
        _ = dict.bare_item(sfv::key_ref("ver"), sfv::integer(version));
        _ = dict.bare_item(sfv::key_ref("mac"), mac.as_slice());
        let value = dict
            .finish()
            .ok_or_else(|| AppError::Internal("empty MAC header".into()))?;
        out.push((HeaderName::from_static(MAC_HEADER), header_value(value)?));
        Ok(())
    }

    /// The response headers MACing `commit`, the commit in the response body.
    pub fn commit_headers(&self, commit: &Commit) -> Result<Headers, AppError> {
        let mut out = Vec::new();
        if self.signature.is_some() {
            self.signature_headers(Profile::Commit, commit_header(commit)?, &mut out)?;
        }
        self.legacy_header(
            Profile::Commit,
            |secret| space_mac::commit_mac(secret, commit),
            &mut out,
        )?;
        Ok(out)
    }

    /// The response headers MACing the record at `uri` with `cid`, as the
    /// response body names them.
    pub fn record_headers(&self, uri: &str, cid: &str) -> Result<Headers, AppError> {
        let mut out = Vec::new();
        if self.signature.is_some() {
            self.signature_headers(Profile::Record, record_header(uri, cid)?, &mut out)?;
        }
        self.legacy_header(
            Profile::Record,
            |secret| record_mac(secret, uri, cid),
            &mut out,
        )?;
        Ok(out)
    }
}

/// The `Atproto-Space-Commit` header describing a commit, e.g.
/// `ver=1, repo="did:example:alice", space="at:space/...", rev="3mwcj3b6uak2f", data=:q3J0...=:`
pub fn commit_header(commit: &Commit) -> Result<String, AppError> {
    let mut dict = sfv::DictSerializer::new();
    _ = dict.bare_item(sfv::key_ref("ver"), sfv::integer(i64::from(commit.ver)));
    _ = dict.bare_item(sfv::key_ref("repo"), sf_string(&commit.repo)?);
    _ = dict.bare_item(sfv::key_ref("space"), sf_string(&commit.space)?);
    _ = dict.bare_item(sfv::key_ref("rev"), sf_string(&commit.rev)?);
    _ = dict.bare_item(sfv::key_ref("data"), commit.data.as_slice());
    dict.finish()
        .ok_or_else(|| AppError::Internal("empty commit header".into()))
}

/// The `Atproto-Space-Record` header naming a record, e.g.
/// `uri="at:space/...", cid="bafyrei..."`
pub fn record_header(uri: &str, cid: &str) -> Result<String, AppError> {
    let mut dict = sfv::DictSerializer::new();
    _ = dict.bare_item(sfv::key_ref("uri"), sf_string(uri)?);
    _ = dict.bare_item(sfv::key_ref("cid"), sf_string(cid)?);
    dict.finish()
        .ok_or_else(|| AppError::Internal("empty record header".into()))
}

/// The Oct 29 record MAC:
///
/// ```text
/// context = "atproto-space-record-v1" || uint16be(len(uri)) || uri
/// mac = HMAC-SHA256(shared_secret, context || record_cid_bytes)
/// ```
pub fn record_mac(shared_secret: &[u8; 32], uri: &str, cid: &str) -> Result<[u8; 32], AppError> {
    let cid = cid::Cid::try_from(cid)
        .map_err(|e| AppError::Internal(format!("stored record has an invalid CID: {e}")))?;
    let len = u16::try_from(uri.len())
        .map_err(|_| AppError::Internal("record URI is too long to authenticate".into()))?;
    let mut message = format!("{RECORD_MAC_TYPE}-v{RECORD_MAC_VERSION}").into_bytes();
    message.extend_from_slice(&len.to_be_bytes());
    message.extend_from_slice(uri.as_bytes());
    message.extend_from_slice(&cid.to_bytes());
    Ok(hmac(shared_secret, &message))
}

/// The request headers a MAC answer varies with.
const VARY: [&str; 2] = ["Accept-Signature", "Atproto-Space-Want-Mac"];

/// List the MAC request headers in `Vary` on a read's answer, whether it
/// carries a MAC, carries none, or refuses the read.
pub fn vary(response: Result<axum::response::Response, AppError>) -> axum::response::Response {
    use axum::response::IntoResponse;
    let mut response = response.unwrap_or_else(IntoResponse::into_response);
    for vary in VARY {
        response
            .headers_mut()
            .append(axum::http::header::VARY, HeaderValue::from_static(vary));
    }
    response
}

/// Add a read's MAC headers to its response.
pub fn finish(mut response: axum::response::Response, mac: Headers) -> axum::response::Response {
    let headers = response.headers_mut();
    if !mac.is_empty() {
        // So that a browser app can read the MAC from a cross-origin response.
        let exposed = mac
            .iter()
            .map(|(name, _)| name.as_str())
            .collect::<Vec<_>>()
            .join(", ");
        if let Ok(exposed) = HeaderValue::from_str(&exposed) {
            headers.append(axum::http::header::ACCESS_CONTROL_EXPOSE_HEADERS, exposed);
        }
    }
    for (name, value) in mac {
        headers.append(name, value);
    }
    response
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::spaces::space_mac::Encapsulation;

    fn from_hex(s: &str) -> Vec<u8> {
        (0..s.len())
            .step_by(2)
            .map(|i| u8::from_str_radix(&s[i..i + 2], 16).expect("valid hex"))
            .collect()
    }

    fn headers(pairs: &[(&'static str, &str)]) -> HeaderMap {
        let mut map = HeaderMap::new();
        for (name, value) in pairs {
            map.append(*name, HeaderValue::from_str(value).unwrap());
        }
        map
    }

    fn header_map(answer: Headers) -> HeaderMap {
        let mut map = HeaderMap::new();
        for (name, value) in answer {
            map.append(name, value);
        }
        map
    }

    fn author() -> SecretKey {
        SecretKey::from_slice(&[0x5c; 32]).unwrap()
    }

    fn commit() -> Commit {
        Commit {
            ver: 1,
            repo: "did:plc:spaceauthority".into(),
            space: "at:space/did:plc:spaceauthority/com.example.forum/general".into(),
            rev: "3kbcq3p7ad400".into(),
            data: [3; 32],
        }
    }

    /// What a syncer sends for `profile`, keyed by `exchange`.
    fn request_headers(exchange: &Encapsulation) -> HeaderMap {
        let mut map = HeaderMap::new();
        for (name, value) in space_mac::commit_mac_request_headers(exchange).unwrap() {
            map.append(name, value);
        }
        map
    }

    fn answer_for(requests: &HeaderMap, profile: Profile) -> Answer {
        Answer::new(&author(), parse_requests(requests, profile).unwrap()).unwrap()
    }

    #[test]
    fn decapsulation_agrees_with_the_reference() {
        #[derive(serde::Deserialize)]
        struct File {
            vectors: Vec<Vector>,
        }
        #[derive(serde::Deserialize)]
        struct Vector {
            author_kem_private_hex: String,
            ephemeral_did: String,
            shared_secret_hex: String,
        }
        let file: File =
            serde_json::from_str(include_str!("../../tests/fixtures/space_mac_vectors.json"))
                .unwrap();
        for v in file.vectors {
            let author = SecretKey::from_slice(&from_hex(&v.author_kem_private_hex)).unwrap();
            assert_eq!(
                decapsulate(&author, &v.ephemeral_did).unwrap().to_vec(),
                from_hex(&v.shared_secret_hex)
            );
        }
    }

    #[test]
    fn a_syncers_encapsulation_decapsulates_to_the_same_secrets() {
        let exchange = space_mac::encapsulate(&author().public_key());
        let shared = decapsulate(&author(), &exchange.key_share).unwrap();
        assert_eq!(shared, exchange.shared_secret);
        assert_eq!(space_mac::export_secret(&shared), exchange.export_secret);
    }

    /// HappyView's own syncer asks in both revisions, and checks the Nov 12
    /// answer.
    #[test]
    fn a_commit_answer_verifies_as_the_syncer_checks_it() {
        let exchange = space_mac::encapsulate(&author().public_key());
        let answer = answer_for(&request_headers(&exchange), Profile::Commit);
        let response = header_map(answer.commit_headers(&commit()).unwrap());
        assert!(response.contains_key(COMMIT_MAC_HEADER));
        assert!(response.contains_key(MAC_HEADER), "both revisions answered");
        let c = commit();
        space_mac::verify_commit_response(&c, &c.space, &c.repo, &exchange, &response)
            .expect("the Nov 12 MAC verifies");

        // Under another syncer's key, it doesn't.
        let other = space_mac::encapsulate(&author().public_key());
        assert!(
            space_mac::verify_commit_response(&c, &c.space, &c.repo, &other, &response).is_err()
        );
    }

    #[test]
    fn an_oct_29_commit_answer_verifies_as_the_syncer_checks_it() {
        let exchange = space_mac::encapsulate(&author().public_key());
        let request = space_mac::want_mac_header(&exchange.key_share).unwrap();
        let answer = answer_for(&headers(&[(WANT_MAC_HEADER, &request)]), Profile::Commit);
        let response = header_map(answer.commit_headers(&commit()).unwrap());
        assert!(
            !response.contains_key(COMMIT_MAC_HEADER),
            "no Nov 12 answer unasked"
        );
        let c = commit();
        space_mac::verify_commit_response(&c, &c.space, &c.repo, &exchange, &response)
            .expect("the Oct 29 MAC verifies");
    }

    #[derive(serde::Deserialize)]
    struct HostVectors {
        secret_hex: String,
        legacy_secret_hex: String,
        commit: VectorCommit,
        record: VectorRecord,
        commit_answers: Vec<VectorAnswer>,
        record_answers: Vec<VectorAnswer>,
        legacy_record_mac_header: String,
    }
    #[derive(serde::Deserialize)]
    struct VectorCommit {
        ver: u32,
        repo: String,
        space: String,
        rev: String,
        data_hex: String,
    }
    #[derive(serde::Deserialize)]
    struct VectorRecord {
        uri: String,
        cid: String,
    }
    #[derive(serde::Deserialize)]
    struct VectorAnswer {
        request: String,
        covered: String,
        signature_input: String,
        signature: String,
    }

    fn host_vectors() -> HostVectors {
        serde_json::from_str(include_str!(
            "../../tests/fixtures/space_host_mac_vectors.json"
        ))
        .unwrap()
    }

    /// An answer under fixed secrets rather than derived ones: the vectors'
    /// key share isn't a real key.
    fn fixed_answer(v: &HostVectors, request: &str, profile: Profile) -> Answer {
        let request = parse_accept_signature(request, profile).unwrap().unwrap();
        Answer {
            signature: Some((request, from_hex(&v.secret_hex).try_into().unwrap())),
            legacy: None,
        }
    }

    fn named<'a>(answer: &'a Headers, name: &str) -> &'a str {
        answer
            .iter()
            .find(|(n, _)| n.as_str() == name)
            .map(|(_, v)| v.to_str().unwrap())
            .unwrap_or_else(|| panic!("no {name} header"))
    }

    /// Answers computed by the reference's header library from the same
    /// requests and secrets: the headers must match it byte for byte.
    #[test]
    fn answers_match_the_reference_byte_for_byte() {
        let v = host_vectors();
        let c = Commit {
            ver: v.commit.ver,
            repo: v.commit.repo.clone(),
            space: v.commit.space.clone(),
            rev: v.commit.rev.clone(),
            data: from_hex(&v.commit.data_hex).try_into().unwrap(),
        };
        for a in &v.commit_answers {
            let answer = fixed_answer(&v, &a.request, Profile::Commit)
                .commit_headers(&c)
                .unwrap();
            assert_eq!(named(&answer, COMMIT_MAC_HEADER), a.covered);
            assert_eq!(named(&answer, SIGNATURE_INPUT_HEADER), a.signature_input);
            assert_eq!(named(&answer, SIGNATURE_HEADER), a.signature);
        }
        for a in &v.record_answers {
            let answer = fixed_answer(&v, &a.request, Profile::Record)
                .record_headers(&v.record.uri, &v.record.cid)
                .unwrap();
            assert_eq!(named(&answer, RECORD_MAC_HEADER), a.covered);
            assert_eq!(named(&answer, SIGNATURE_INPUT_HEADER), a.signature_input);
            assert_eq!(named(&answer, SIGNATURE_HEADER), a.signature);
            assert!(answer.iter().all(|(n, _)| n.as_str() != COMMIT_MAC_HEADER));
        }

        let legacy = Answer {
            signature: None,
            legacy: Some(from_hex(&v.legacy_secret_hex).try_into().unwrap()),
        }
        .record_headers(&v.record.uri, &v.record.cid)
        .unwrap();
        assert_eq!(named(&legacy, MAC_HEADER), v.legacy_record_mac_header);
    }

    #[test]
    fn an_oct_29_commit_answer_matches_the_reference() {
        #[derive(serde::Deserialize)]
        struct File {
            vectors: Vec<Vector>,
        }
        #[derive(serde::Deserialize)]
        struct Vector {
            shared_secret_hex: String,
            commit: VectorCommit,
            mac_header: String,
        }
        let file: File =
            serde_json::from_str(include_str!("../../tests/fixtures/space_mac_vectors.json"))
                .unwrap();
        for v in file.vectors {
            let c = Commit {
                ver: v.commit.ver,
                repo: v.commit.repo,
                space: v.commit.space,
                rev: v.commit.rev,
                data: from_hex(&v.commit.data_hex).try_into().unwrap(),
            };
            let answer = Answer {
                signature: None,
                legacy: Some(from_hex(&v.shared_secret_hex).try_into().unwrap()),
            }
            .commit_headers(&c)
            .unwrap();
            assert_eq!(named(&answer, MAC_HEADER), v.mac_header);
        }
    }

    const KEY_SHARE: &str = "did:key:zDnaExample";
    const COMMIT_PARAMS: &str =
        r#"("atproto-space-commit";sf);keyid="did:key:zDnaExample";tag="atproto-space-commit""#;

    #[test]
    fn a_request_is_found_by_its_tag() {
        let parsed = |header: &str| parse_accept_signature(header, Profile::Commit).unwrap();
        assert_eq!(
            parsed(&format!("mac={COMMIT_PARAMS}")),
            Some(SignatureRequest {
                label: "mac".into(),
                key_share: KEY_SHARE.into(),
                signature_params: COMMIT_PARAMS.into(),
            })
        );
        let under_another_label = parsed(&format!(
            r#"other=("content-digest");tag="other", m={COMMIT_PARAMS}"#
        ))
        .unwrap();
        assert_eq!(under_another_label.label, "m");
        assert!(
            parsed(&format!(
                r#"other=("content-digest");tag="other", mac=("atproto-space-record";sf);keyid="{KEY_SHARE}";tag="atproto-space-record""#
            ))
            .is_none(),
            "a request for another profile is ignored"
        );
        assert!(parsed(&format!(r#"mac={COMMIT_PARAMS};alg="hmac-sha256""#)).is_some());
        // The draft's tag for the commit profile.
        let alias = parsed(&format!(
            r#"mac=("atproto-space-commit";sf);keyid="{KEY_SHARE}";tag="atproto-space-repo""#
        ))
        .unwrap();
        assert!(
            alias
                .signature_params
                .ends_with(r#"tag="atproto-space-repo""#)
        );
        assert!(
            parse_accept_signature(&format!("mac={COMMIT_PARAMS}"), Profile::Record)
                .unwrap()
                .is_none()
        );
    }

    #[test]
    fn a_malformed_request_is_refused() {
        let k = KEY_SHARE;
        for (note, header, message) in [
            (
                "a malformed header",
                "???".to_string(),
                "malformed Accept-Signature header",
            ),
            (
                "more than one request with the profile tag",
                format!("a={COMMIT_PARAMS}, b={COMMIT_PARAMS}"),
                "more than one MAC requested",
            ),
            (
                "the tag and its alias both",
                format!(
                    r#"a={COMMIT_PARAMS}, b=("atproto-space-commit";sf);keyid="{k}";tag="atproto-space-repo""#
                ),
                "more than one MAC requested",
            ),
            (
                "a parameter the host does not fulfill",
                format!("mac={COMMIT_PARAMS};created=1700000000"),
                "unsupported MAC parameter: created",
            ),
            (
                "a nonce",
                format!(r#"mac={COMMIT_PARAMS};nonce="x""#),
                "unsupported MAC parameter: nonce",
            ),
            (
                "another alg",
                format!(r#"mac={COMMIT_PARAMS};alg="ecdsa-p256-sha256""#),
                "MAC algorithm must be hmac-sha256",
            ),
            (
                "an alg as a token",
                format!("mac={COMMIT_PARAMS};alg=hmac-sha256"),
                "MAC algorithm must be hmac-sha256",
            ),
            (
                "a request covering another header",
                format!(
                    r#"mac=("atproto-space-record";sf);keyid="{k}";tag="atproto-space-commit""#
                ),
                "must cover exactly",
            ),
            (
                "a request covering the header without sf",
                format!(r#"mac=("atproto-space-commit");keyid="{k}";tag="atproto-space-commit""#),
                "must cover exactly",
            ),
            (
                "a request covering an additional header",
                format!(
                    r#"mac=("atproto-space-commit";sf "authorization");keyid="{k}";tag="atproto-space-commit""#
                ),
                "must cover exactly",
            ),
            (
                "a request without a keyid",
                r#"mac=("atproto-space-commit";sf);tag="atproto-space-commit""#.to_string(),
                "missing or malformed keyid",
            ),
            (
                "a keyid that is not a DID",
                r#"mac=("atproto-space-commit";sf);keyid="key-1";tag="atproto-space-commit""#
                    .to_string(),
                "missing or malformed keyid",
            ),
        ] {
            let e = parse_accept_signature(&header, Profile::Commit)
                .expect_err(note)
                .to_string();
            assert!(e.contains("InvalidSpaceMac"), "{note}: {e}");
            assert!(
                e.contains(message),
                "{note}: expected {message:?}, got {e:?}"
            );
        }
    }

    #[test]
    fn a_key_share_must_be_a_p256_did_key() {
        let p256 = space_mac::encapsulate(&author().public_key()).key_share;
        let k256 = {
            let key = k256::SecretKey::from_slice(&[0x5c; 32])
                .unwrap()
                .public_key();
            let mut bytes = vec![0xe7, 0x01];
            bytes.extend_from_slice(
                k256::elliptic_curve::sec1::ToSec1Point::to_sec1_point(&key, true).as_bytes(),
            );
            format!(
                "did:key:{}",
                multibase::encode(multibase::Base::Base58Btc, bytes)
            )
        };
        let request = |key: &str| {
            headers(&[(
                ACCEPT_SIGNATURE_HEADER,
                &format!(
                    r#"mac=("atproto-space-commit";sf);keyid="{key}";tag="atproto-space-commit""#
                ),
            )])
        };
        assert!(parse_requests(&request(&p256), Profile::Commit).is_ok());
        for bad in [
            k256.as_str(),
            "did:key:znotakey",
            "did:plc:abc",
            "did:key:zDnaExample",
        ] {
            let e = parse_requests(&request(bad), Profile::Commit)
                .expect_err(bad)
                .to_string();
            assert!(
                e.contains("InvalidSpaceMac") && e.contains("P-256 did:key"),
                "{bad}: {e}"
            );
            let legacy = headers(&[(
                WANT_MAC_HEADER,
                &format!(r#"type="atproto-space-repo", ver=1, key_share="{bad}""#),
            )]);
            assert!(parse_requests(&legacy, Profile::Commit).is_err(), "{bad}");
        }
    }

    #[test]
    fn an_oct_29_request_must_name_the_profiles_type_and_version() {
        let key = space_mac::encapsulate(&author().public_key()).key_share;
        let want =
            |value: String| parse_requests(&headers(&[(WANT_MAC_HEADER, &value)]), Profile::Commit);
        assert_eq!(
            want(format!(
                r#"type="atproto-space-repo", ver=1, key_share="{key}""#
            ))
            .unwrap()
            .legacy,
            Some(key.clone())
        );
        let record = parse_requests(
            &headers(&[(
                WANT_MAC_HEADER,
                &format!(r#"type="atproto-space-record", ver=1, key_share="{key}""#),
            )]),
            Profile::Record,
        )
        .unwrap();
        assert_eq!(record.legacy, Some(key.clone()));
        for (value, message) in [
            (
                format!(r#"type="atproto-space-record", ver=1, key_share="{key}""#),
                "unsupported MAC type",
            ),
            (
                format!(r#"ver=1, key_share="{key}""#),
                "unsupported MAC type",
            ),
            (
                format!(r#"type="atproto-space-repo", ver=2, key_share="{key}""#),
                "unsupported MAC version",
            ),
            (
                r#"type="atproto-space-repo", ver=1"#.to_string(),
                "missing or malformed key_share",
            ),
            (
                format!(r#"type="atproto-space-repo", ver=1, key_share=("{key}")"#),
                "malformed",
            ),
            ("type=".to_string(), "malformed"),
        ] {
            let e = want(value.clone()).expect_err(&value).to_string();
            assert!(
                e.contains("InvalidSpaceMac") && e.contains(message),
                "{value}: {e}"
            );
        }
    }

    #[test]
    fn no_request_is_no_request() {
        let requests = parse_requests(&HeaderMap::new(), Profile::Commit).unwrap();
        assert!(requests.is_empty());
        let other = headers(&[(
            ACCEPT_SIGNATURE_HEADER,
            r#"sig=("content-digest");tag="other""#,
        )]);
        assert!(parse_requests(&other, Profile::Commit).unwrap().is_empty());
    }

    #[test]
    fn an_oct_29_request_split_across_lines_is_one_field() {
        let key = space_mac::encapsulate(&author().public_key()).key_share;
        let split = headers(&[
            (WANT_MAC_HEADER, r#"type="atproto-space-repo", ver=1"#),
            (WANT_MAC_HEADER, &format!(r#"key_share="{key}""#)),
        ]);
        assert_eq!(
            parse_requests(&split, Profile::Commit).unwrap().legacy,
            Some(key)
        );
    }

    #[test]
    fn a_request_written_differently_is_answered_as_written() {
        let key = space_mac::encapsulate(&author().public_key()).key_share;
        // `sf=?1` is `sf`, and whitespace around members isn't part of them.
        let request = format!(
            r#"  mac=("atproto-space-commit";sf=?1);keyid="{key}";tag="atproto-space-commit"  "#
        );
        let parsed = parse_accept_signature(&request, Profile::Commit)
            .unwrap()
            .unwrap();
        assert_eq!(
            parsed.signature_params,
            format!(r#"("atproto-space-commit";sf);keyid="{key}";tag="atproto-space-commit""#)
        );
    }

    #[test]
    fn a_request_split_across_lines_is_one_field() {
        let key = space_mac::encapsulate(&author().public_key()).key_share;
        let split = headers(&[
            (
                ACCEPT_SIGNATURE_HEADER,
                r#"sig=("content-digest");tag="other""#,
            ),
            (
                ACCEPT_SIGNATURE_HEADER,
                &format!(
                    r#"mac=("atproto-space-commit";sf);keyid="{key}";tag="atproto-space-commit""#
                ),
            ),
        ]);
        let parsed = parse_requests(&split, Profile::Commit).unwrap();
        assert_eq!(parsed.signature.unwrap().key_share, key);
    }

    #[test]
    fn every_answer_lists_the_vary_headers_and_a_mac_is_exposed() {
        use axum::response::IntoResponse;
        let plain = vary(Ok(finish(
            axum::http::StatusCode::OK.into_response(),
            Vec::new(),
        )));
        let listed: Vec<_> = plain.headers().get_all("vary").iter().collect();
        assert_eq!(listed, ["Accept-Signature", "Atproto-Space-Want-Mac"]);
        // A refusal varies with the request too.
        let refused = vary(Err(invalid_mac("refused")));
        assert_eq!(refused.status(), StatusCode::BAD_REQUEST);
        let listed: Vec<_> = refused.headers().get_all("vary").iter().collect();
        assert_eq!(listed, ["Accept-Signature", "Atproto-Space-Want-Mac"]);
        assert!(
            !plain
                .headers()
                .contains_key("access-control-expose-headers")
        );

        let exchange = space_mac::encapsulate(&author().public_key());
        let answer = answer_for(&request_headers(&exchange), Profile::Commit);
        let mac = answer.commit_headers(&commit()).unwrap();
        let answered = finish(axum::http::StatusCode::OK.into_response(), mac);
        assert_eq!(
            answered.headers()["access-control-expose-headers"],
            "atproto-space-commit, signature-input, signature, atproto-space-mac"
        );
        assert!(answered.headers().contains_key(SIGNATURE_HEADER));
    }

    #[test]
    fn a_record_answer_verifies_against_its_header() {
        // The syncer's check, written out: the HMAC over the base of the
        // covered header, under the requested parameters.
        let exchange = space_mac::encapsulate(&author().public_key());
        let request = format!(
            r#"mac=("atproto-space-record";sf);keyid="{}";tag="atproto-space-record""#,
            exchange.key_share
        );
        let answer = answer_for(
            &headers(&[(ACCEPT_SIGNATURE_HEADER, &request)]),
            Profile::Record,
        );
        let uri =
            "at:space/did:plc:a/com.example.forum/general/did:plc:a/com.example.note/3kbcq3p7ad400";
        let cid = "bafyreidefdycgbfy3oglcb6ism3eqhyp5llsrpzxjsuac2gsy4mtrtx244";
        let out = answer.record_headers(uri, cid).unwrap();
        let params = request.strip_prefix("mac=").unwrap();
        assert_eq!(named(&out, SIGNATURE_INPUT_HEADER), request);
        let base =
            space_mac::signature_base(RECORD_MAC_HEADER, named(&out, RECORD_MAC_HEADER), params);
        use base64::Engine;
        let expected = base64::engine::general_purpose::STANDARD
            .encode(hmac(&exchange.export_secret, base.as_bytes()));
        assert_eq!(named(&out, SIGNATURE_HEADER), format!("mac=:{expected}:"));
        // The Oct 29 secret is not the Nov 12 one.
        assert_ne!(
            named(&out, SIGNATURE_HEADER),
            format!(
                "mac=:{}:",
                base64::engine::general_purpose::STANDARD
                    .encode(hmac(&exchange.shared_secret, base.as_bytes()))
            )
        );
    }

    #[test]
    fn a_record_mac_covers_the_uri_and_the_cid() {
        let cid = "bafyreidefdycgbfy3oglcb6ism3eqhyp5llsrpzxjsuac2gsy4mtrtx244";
        let other_cid = "bafyreidpw4cbv6gr4ukh33z23pvvrpr3wi4gnpmi4doamlsl3sa4rgri2a";
        let a = record_mac(&[7; 32], "at:space/x/y/z/did:plc:a/c.o.l/1", cid).unwrap();
        assert_ne!(
            a,
            record_mac(&[7; 32], "at:space/x/y/z/did:plc:a/c.o.l/2", cid).unwrap()
        );
        assert_ne!(
            a,
            record_mac(&[7; 32], "at:space/x/y/z/did:plc:a/c.o.l/1", other_cid).unwrap()
        );
        assert_ne!(
            a,
            record_mac(&[8; 32], "at:space/x/y/z/did:plc:a/c.o.l/1", cid).unwrap()
        );
        assert!(record_mac(&[7; 32], "u", "not-a-cid").is_err());
    }
}
