use hickory_resolver::Resolver;
use hickory_resolver::proto::rr::RData;

use crate::error::AppError;
use crate::profile::{find_service_endpoint, resolve_did_document};
use crate::record_proof::RepoKey;

/// The most a lexicon record's proof may weigh.
const MAX_PROOF_BYTES: usize = 2 * 1024 * 1024;

/// The longest fetching a lexicon record, body included, may take.
pub const LEXICON_FETCH_LIMIT: std::time::Duration = std::time::Duration::from_secs(45);

/// An NSID's authority: its DID, the PDS hosting its repo, and the key its
/// repo is signed with, when its DID document has a usable one.
#[derive(Debug, Clone)]
pub struct Authority {
    pub did: String,
    pub pds: String,
    pub key: Option<RepoKey>,
}

/// Why an NSID's authority couldn't be resolved.
#[derive(Debug)]
pub enum AuthorityLookup {
    /// DNS answers that the NSID has no authority: no `_lexicon` record, or
    /// none with a `did=` value.
    Missing(String),
    /// Anything else, such as a timeout or a server failure, which may pass.
    Failed(AppError),
}

impl From<AuthorityLookup> for AppError {
    fn from(e: AuthorityLookup) -> Self {
        match e {
            AuthorityLookup::Missing(message) => AppError::BadRequest(message),
            AuthorityLookup::Failed(e) => e,
        }
    }
}

/// Resolve the authority DID and PDS endpoint for the given NSID.
///
/// 1. Extract the authority from the NSID (all segments except the last).
/// 2. Reverse the authority segments to form a domain name.
/// 3. Look up `_lexicon.{domain}` TXT record for a `did=<DID>` value.
/// 4. Resolve the DID's document for its PDS endpoint and signing key.
pub async fn resolve_nsid_authority(
    http: &reqwest::Client,
    plc_url: &str,
    nsid: &str,
) -> Result<Authority, AppError> {
    Ok(lookup_nsid_authority(http, plc_url, nsid, LEXICON_FETCH_LIMIT).await?)
}

/// [`resolve_nsid_authority`], telling an NSID with no authority apart from
/// a lookup that failed, with `limit` on fetching the DID document.
pub async fn lookup_nsid_authority(
    http: &reqwest::Client,
    plc_url: &str,
    nsid: &str,
    limit: std::time::Duration,
) -> Result<Authority, AuthorityLookup> {
    let failed = AuthorityLookup::Failed;
    let domain = happyview_nsid::nsid_authority(nsid)
        .map_err(|e| failed(AppError::BadRequest(e.to_string())))?;

    let lookup_name = format!("_lexicon.{domain}.");

    let resolver = Resolver::builder_tokio()
        .map_err(|e| {
            failed(AppError::Internal(format!(
                "failed to create DNS resolver: {e}"
            )))
        })?
        .build()
        .map_err(|e| {
            failed(AppError::Internal(format!(
                "failed to build DNS resolver: {e}"
            )))
        })?;

    let txt_lookup = resolver.txt_lookup(&lookup_name).await.map_err(|e| {
        let message = format!("DNS TXT lookup failed for {lookup_name}: {e}");
        if e.is_nx_domain() || e.is_no_records_found() {
            AuthorityLookup::Missing(message)
        } else {
            failed(AppError::BadRequest(message))
        }
    })?;

    let did = txt_lookup
        .answers()
        .iter()
        .filter_map(|r| match &r.data {
            RData::TXT(txt) => Some(txt),
            _ => None,
        })
        .flat_map(|txt| txt.txt_data.iter())
        .filter_map(|data| {
            let s = std::str::from_utf8(data).ok()?;
            s.strip_prefix("did=")
        })
        .next()
        .ok_or_else(|| {
            AuthorityLookup::Missing(format!("no did= TXT record found at {lookup_name}"))
        })?
        .to_string();
    if !crate::xrpc::validate::is_did(&did) {
        return Err(AuthorityLookup::Missing(format!(
            "the did= TXT record at {lookup_name} isn't a DID"
        )));
    }

    authority_of(http, plc_url, did, limit)
        .await
        .map_err(failed)
}

/// `did` as an authority: its PDS and repo key, from its DID document, which
/// must arrive within `limit`.
pub async fn authority_of(
    http: &reqwest::Client,
    plc_url: &str,
    did: String,
    limit: std::time::Duration,
) -> Result<Authority, AppError> {
    let doc = tokio::time::timeout(limit, resolve_did_document(http, plc_url, &did))
        .await
        .map_err(|_| {
            AppError::BadGateway(format!("{did}'s DID document took too long to fetch"))
        })??;
    let pds = find_service_endpoint(&doc, "atproto_pds")
        .ok_or_else(|| AppError::NotFound("no PDS endpoint in DID document".into()))?;
    let key = RepoKey::of(&doc, &did)
        .inspect_err(|e| tracing::debug!(did, "no usable repo key: {e}"))
        .ok();
    Ok(Authority { did, pds, key })
}

/// Looks up NSID authorities through DNS, unless one has been given a fixed
/// answer, as tests do.
#[derive(Debug, Default)]
pub struct LexiconAuthorities {
    fixed: std::sync::RwLock<std::collections::HashMap<String, Authority>>,
    fixed_dids: std::sync::RwLock<std::collections::HashMap<String, String>>,
    limit: std::sync::RwLock<Option<std::time::Duration>>,
}

impl LexiconAuthorities {
    /// The longest resolving an authority and fetching its record may take
    /// together: [`LEXICON_FETCH_LIMIT`] unless tests set another.
    pub fn fetch_limit(&self) -> std::time::Duration {
        self.limit
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .unwrap_or(LEXICON_FETCH_LIMIT)
    }

    pub fn limit_fetches(&self, limit: std::time::Duration) {
        *self
            .limit
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(limit);
    }

    /// Answers `nsid` with `authority` from now on.
    pub fn fix(&self, nsid: &str, authority: Authority) {
        self.fixed
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .insert(nsid.to_string(), authority);
    }

    /// Answers `nsid`'s DNS lookup with `did` from now on; its DID document
    /// is still fetched.
    pub fn fix_did(&self, nsid: &str, did: &str) {
        self.fixed_dids
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .insert(nsid.to_string(), did.to_string());
    }

    pub async fn lookup(
        &self,
        http: &reqwest::Client,
        plc_url: &str,
        nsid: &str,
    ) -> Result<Authority, AuthorityLookup> {
        let fixed = self
            .fixed
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(nsid)
            .cloned();
        if let Some(answer) = fixed {
            return Ok(answer);
        }
        let fixed_did = self
            .fixed_dids
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(nsid)
            .cloned();
        match fixed_did {
            Some(did) => authority_of(http, plc_url, did, self.fetch_limit())
                .await
                .map_err(AuthorityLookup::Failed),
            None => lookup_nsid_authority(http, plc_url, nsid, self.fetch_limit()).await,
        }
    }

    /// The authority `did`: one of the fixed answers when one is `did`,
    /// otherwise from its DID document.
    pub async fn of_did(
        &self,
        http: &reqwest::Client,
        plc_url: &str,
        did: &str,
    ) -> Result<Authority, AppError> {
        let fixed = self
            .fixed
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .values()
            .find(|a| a.did == did)
            .cloned();
        match fixed {
            Some(answer) => Ok(answer),
            None => authority_of(http, plc_url, did.to_string(), self.fetch_limit()).await,
        }
    }
}

/// Fetch a lexicon record from its authority's repo.
///
/// Calls `com.atproto.sync.getRecord` with collection
/// `com.atproto.lexicon.schema` and the NSID as the rkey, and returns the
/// record only once its proof checks out against the authority's key.
pub async fn fetch_lexicon_from_pds(
    http: &reqwest::Client,
    authority: &Authority,
    nsid: &str,
) -> Result<serde_json::Value, AppError> {
    fetch_lexicon_state(http, authority, nsid)
        .await?
        .ok_or_else(|| {
            AppError::NotFound(format!(
                "lexicon record not found for {nsid} in {}'s repo",
                authority.did
            ))
        })
}

/// [`fetch_lexicon_from_pds`], with `None` when the authority's repo doesn't
/// hold the record: proven absent, or answered `RecordNotFound` by its PDS,
/// which carries no proof.
pub async fn fetch_lexicon_state(
    http: &reqwest::Client,
    authority: &Authority,
    nsid: &str,
) -> Result<Option<serde_json::Value>, AppError> {
    let Authority { did, pds, key } = authority;
    let key = key.as_ref().ok_or_else(|| {
        AppError::BadRequest(format!(
            "{did}'s DID document has no usable #atproto key to check the lexicon record for {nsid} against"
        ))
    })?;
    let url = format!(
        "{}/xrpc/com.atproto.sync.getRecord?did={}&collection={SCHEMA_COLLECTION}&rkey={}",
        pds.trim_end_matches('/'),
        urlencoding::encode(did),
        urlencoding::encode(nsid),
    );

    let resp = http
        .get(&url)
        .timeout(LEXICON_FETCH_LIMIT)
        .send()
        .await
        .map_err(|e| AppError::Internal(format!("PDS request failed: {e}")))?;

    if !resp.status().is_success() {
        let status = resp.status();
        let body = crate::http_retry::read_limited(resp, 4096)
            .await
            .unwrap_or_default();
        let error = serde_json::from_slice::<serde_json::Value>(&body)
            .ok()
            .and_then(|b| b.get("error")?.as_str().map(String::from));
        if matches!(status.as_u16(), 400 | 404) && error.as_deref() == Some("RecordNotFound") {
            return Ok(None);
        }
        return Err(AppError::NotFound(format!(
            "lexicon record for {nsid} in {did}'s repo can't be fetched: {status}"
        )));
    }

    let car = crate::http_retry::read_limited(resp, MAX_PROOF_BYTES)
        .await
        .map_err(|e| match e {
            crate::http_retry::BodyReadError::TooLarge(_) => {
                AppError::BadRequest(format!("the lexicon record for {nsid}: {e}"))
            }
            crate::http_retry::BodyReadError::Failed(_) => {
                AppError::BadGateway(format!("the lexicon record for {nsid}: {e}"))
            }
        })?;
    let value = match crate::record_proof::verify_record(&car, did, key, SCHEMA_COLLECTION, nsid) {
        Ok(value) => value,
        Err(crate::record_proof::ProofError::Absent) => return Ok(None),
        Err(e) => {
            return Err(AppError::BadRequest(format!(
                "the lexicon record for {nsid} in {did}'s repo couldn't be verified: {e}"
            )));
        }
    };
    match value.get("id").and_then(serde_json::Value::as_str) {
        Some(id) if id == nsid => Ok(Some(value)),
        Some(id) => Err(AppError::BadRequest(format!(
            "the lexicon record for {nsid} in {did}'s repo declares the id '{id}'"
        ))),
        None => Err(AppError::BadRequest(format!(
            "the lexicon record for {nsid} in {did}'s repo has no id"
        ))),
    }
}

const SCHEMA_COLLECTION: &str = "com.atproto.lexicon.schema";

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn a_lexicon_record_must_declare_the_nsid_it_was_fetched_as() {
        use wiremock::matchers::{method, path};
        use wiremock::{Mock, MockServer, ResponseTemplate};

        let signer = crate::record_proof::fixture::Signer::new(3);
        let did = "did:plc:authority";
        let pds = MockServer::start().await;
        let other = serde_json::json!({ "lexicon": 1, "id": "com.example.other", "defs": {} });
        let car = signer.lexicon_car(did, &other);
        let misfiled = signer.record_car(did, SCHEMA_COLLECTION, "com.example.thing", &other);
        Mock::given(method("GET"))
            .and(path("/xrpc/com.atproto.sync.getRecord"))
            .and(wiremock::matchers::query_param("rkey", "com.example.thing"))
            .respond_with(ResponseTemplate::new(200).set_body_bytes(misfiled))
            .mount(&pds)
            .await;
        Mock::given(method("GET"))
            .and(path("/xrpc/com.atproto.sync.getRecord"))
            .and(wiremock::matchers::query_param("rkey", "com.example.other"))
            .respond_with(ResponseTemplate::new(200).set_body_bytes(car))
            .mount(&pds)
            .await;
        let http = reqwest::Client::new();
        let authority = signer.authority(did, &pds.uri());
        let fetched = fetch_lexicon_from_pds(&http, &authority, "com.example.thing").await;
        assert!(
            matches!(fetched, Err(AppError::BadRequest(_))),
            "{fetched:?}"
        );
        let fetched = fetch_lexicon_from_pds(&http, &authority, "com.example.other").await;
        assert!(fetched.is_ok(), "{fetched:?}");
    }

    #[tokio::test]
    async fn a_lexicon_record_is_used_only_when_its_proof_verifies() {
        use crate::record_proof::fixture::Signer;
        use wiremock::matchers::{method, path};
        use wiremock::{Mock, MockServer, ResponseTemplate};

        let did = "did:plc:authority";
        let lexicon = serde_json::json!({ "lexicon": 1, "id": "com.example.thing", "defs": {} });
        let pds = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/xrpc/com.atproto.sync.getRecord"))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_bytes(Signer::new(4).lexicon_car(did, &lexicon)),
            )
            .mount(&pds)
            .await;
        let http = reqwest::Client::new();

        let signed_by_another = Signer::new(3).authority(did, &pds.uri());
        let fetched = fetch_lexicon_from_pds(&http, &signed_by_another, "com.example.thing").await;
        assert!(
            matches!(&fetched, Err(AppError::BadRequest(m)) if m.contains("couldn't be verified")),
            "{fetched:?}"
        );

        let keyless = Authority {
            key: None,
            ..signed_by_another
        };
        let fetched = fetch_lexicon_from_pds(&http, &keyless, "com.example.thing").await;
        assert!(
            matches!(fetched, Err(AppError::BadRequest(_))),
            "{fetched:?}"
        );

        let signer = Signer::new(4).authority(did, &pds.uri());
        let fetched = fetch_lexicon_from_pds(&http, &signer, "com.example.thing").await;
        assert_eq!(fetched.unwrap()["id"], "com.example.thing");
    }

    #[test]
    fn nsid_too_few_segments_is_error() {
        let rt = tokio::runtime::Runtime::new().unwrap();
        let http = reqwest::Client::new();
        let result = rt.block_on(resolve_nsid_authority(&http, "http://localhost", "single"));
        assert!(result.is_err());
    }

    #[test]
    fn nsid_with_digit_leading_authority_resolves_domain() {
        // Regression guard: this NSID must reach DNS lookup rather than being
        // rejected as malformed.
        assert_eq!(
            happyview_nsid::nsid_authority("pics.2bit.feed.getPhotos").unwrap(),
            "feed.2bit.pics"
        );
    }
}
