use hickory_resolver::Resolver;
use hickory_resolver::proto::rr::RData;

use crate::error::AppError;
use crate::profile::resolve_pds_endpoint;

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
/// 4. Resolve the DID → PDS endpoint via the PLC directory.
pub async fn resolve_nsid_authority(
    http: &reqwest::Client,
    plc_url: &str,
    nsid: &str,
) -> Result<(String, String), AppError> {
    Ok(lookup_nsid_authority(http, plc_url, nsid).await?)
}

/// [`resolve_nsid_authority`], telling an NSID with no authority apart from
/// a lookup that failed.
pub async fn lookup_nsid_authority(
    http: &reqwest::Client,
    plc_url: &str,
    nsid: &str,
) -> Result<(String, String), AuthorityLookup> {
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

    let pds_endpoint = resolve_pds_endpoint(http, plc_url, &did)
        .await
        .map_err(failed)?;

    Ok((did, pds_endpoint))
}

/// Looks up NSID authorities through DNS, unless one has been given a fixed
/// answer, as tests do.
#[derive(Debug, Default)]
pub struct LexiconAuthorities {
    fixed: std::sync::RwLock<std::collections::HashMap<String, (String, String)>>,
}

impl LexiconAuthorities {
    /// Answers `nsid` with `did` and `pds` from now on.
    pub fn fix(&self, nsid: &str, did: &str, pds: &str) {
        self.fixed
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .insert(nsid.to_string(), (did.to_string(), pds.to_string()));
    }

    pub async fn lookup(
        &self,
        http: &reqwest::Client,
        plc_url: &str,
        nsid: &str,
    ) -> Result<(String, String), AuthorityLookup> {
        let fixed = self
            .fixed
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(nsid)
            .cloned();
        match fixed {
            Some(answer) => Ok(answer),
            None => lookup_nsid_authority(http, plc_url, nsid).await,
        }
    }
}

/// Fetch a lexicon record from a PDS.
///
/// Calls `com.atproto.repo.getRecord` with collection `com.atproto.lexicon.schema`
/// and the NSID as the rkey. Returns the `value` field (the raw lexicon JSON).
pub async fn fetch_lexicon_from_pds(
    http: &reqwest::Client,
    pds_endpoint: &str,
    did: &str,
    nsid: &str,
) -> Result<serde_json::Value, AppError> {
    let url = format!(
        "{}/xrpc/com.atproto.repo.getRecord?repo={}&collection=com.atproto.lexicon.schema&rkey={}",
        pds_endpoint.trim_end_matches('/'),
        did,
        nsid,
    );

    let resp = http
        .get(&url)
        .send()
        .await
        .map_err(|e| AppError::Internal(format!("PDS request failed: {e}")))?;

    if !resp.status().is_success() {
        return Err(AppError::NotFound(format!(
            "lexicon record not found for {nsid} in {did}'s repo"
        )));
    }

    let body: serde_json::Value = resp
        .json()
        .await
        .map_err(|e| AppError::Internal(format!("invalid PDS response: {e}")))?;

    let value = body
        .get("value")
        .cloned()
        .ok_or_else(|| AppError::Internal("PDS response missing 'value' field".into()))?;
    match value.get("id").and_then(serde_json::Value::as_str) {
        Some(id) if id == nsid => Ok(value),
        Some(id) => Err(AppError::BadRequest(format!(
            "the lexicon record for {nsid} in {did}'s repo declares the id '{id}'"
        ))),
        None => Err(AppError::BadRequest(format!(
            "the lexicon record for {nsid} in {did}'s repo has no id"
        ))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn a_lexicon_record_must_declare_the_nsid_it_was_fetched_as() {
        use wiremock::matchers::{method, path};
        use wiremock::{Mock, MockServer, ResponseTemplate};

        let pds = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/xrpc/com.atproto.repo.getRecord"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "value": { "lexicon": 1, "id": "com.example.other", "defs": {} },
            })))
            .mount(&pds)
            .await;
        let http = reqwest::Client::new();
        let fetched =
            fetch_lexicon_from_pds(&http, &pds.uri(), "did:plc:authority", "com.example.thing")
                .await;
        assert!(
            matches!(fetched, Err(AppError::BadRequest(_))),
            "{fetched:?}"
        );
        let fetched =
            fetch_lexicon_from_pds(&http, &pds.uri(), "did:plc:authority", "com.example.other")
                .await;
        assert!(fetched.is_ok(), "{fetched:?}");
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
