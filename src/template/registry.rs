//! A template package fetched from the registry's copy by the blob CID its
//! version names, and checked against that CID.

use crate::plugin::registry_source::RegistrySource;

/// The package `cid` names, from `source`. Bytes that don't hash to `cid`
/// are refused, as is an empty `cid`, which nothing hashes to.
pub async fn fetch_package(
    http: &reqwest::Client,
    source: &RegistrySource,
    cid: &str,
) -> Result<Vec<u8>, String> {
    if cid.is_empty() {
        return Err("the version names no package".into());
    }
    let bytes = super::local::fetch(http, &source.artifact_url(cid), None).await?;
    match crate::cid_verify::raw_cid(&bytes).map(|c| c.to_string()) {
        Some(actual) if actual == cid => Ok(bytes),
        actual => Err(format!(
            "the registry served a package that is {}, not {cid}",
            actual.as_deref().unwrap_or("unhashable bytes")
        )),
    }
}

#[cfg(test)]
mod tests {
    use wiremock::matchers::{method, path, query_param};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    use super::*;

    fn cid(bytes: &[u8]) -> String {
        crate::cid_verify::raw_cid(bytes).unwrap().to_string()
    }

    async fn registry(cid: &str, bytes: Vec<u8>) -> (MockServer, RegistrySource) {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/xrpc/at.happyproto.registry.getArtifact"))
            .and(query_param("cid", cid))
            .respond_with(ResponseTemplate::new(200).set_body_bytes(bytes))
            .mount(&server)
            .await;
        let source = RegistrySource {
            base_url: server.uri(),
            limit: 100,
        };
        (server, source)
    }

    #[tokio::test]
    async fn a_package_whose_bytes_match_its_cid_is_fetched() {
        let bytes = b"a package".to_vec();
        let (_server, source) = registry(&cid(&bytes), bytes.clone()).await;
        let fetched = fetch_package(&reqwest::Client::new(), &source, &cid(&bytes))
            .await
            .unwrap();
        assert_eq!(fetched, bytes);
    }

    #[tokio::test]
    async fn a_package_whose_bytes_do_not_match_its_cid_is_refused_naming_both() {
        let named = cid(b"the package");
        let (_server, source) = registry(&named, b"other bytes".to_vec()).await;
        let e = fetch_package(&reqwest::Client::new(), &source, &named)
            .await
            .unwrap_err();
        assert!(e.contains(&named), "{e}");
        assert!(e.contains(&cid(b"other bytes")), "{e}");
    }

    #[tokio::test]
    async fn an_empty_cid_is_refused_without_fetching() {
        let server = MockServer::start().await;
        let source = RegistrySource {
            base_url: server.uri(),
            limit: 100,
        };
        let e = fetch_package(&reqwest::Client::new(), &source, "")
            .await
            .unwrap_err();
        assert!(e.contains("names no package"), "{e}");
        assert!(server.received_requests().await.unwrap().is_empty());
    }
}
