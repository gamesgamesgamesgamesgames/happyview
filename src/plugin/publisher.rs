//! A plugin publisher's own records and blobs, read from its PDS with no
//! registry in between. Records are followed by the strong references that
//! pin them, and each is checked against the CID it is pinned by.

use serde::Deserialize;
use serde_json::Value;

use super::RegistryInstall;
use super::registry_source::{
    PluginArtifact, ReadError, StrongRef, VersionLifecycle, VersionView, read_capped,
};

const VERSION: &str = "software.release.version";
const CHANNEL: &str = "software.release.channel";
const MANIFEST: &str = "software.release.manifest";
const PROJECT: &str = "software.release.project";
const PLUGIN_ARTIFACT: &str = "at.happyproto.plugin.v1";

/// A release record is a few kilobytes; its artifact's sections are the
/// largest part.
const MAX_RECORD_BYTES: usize = 256 * 1024;

const MAX_DID_DOC_BYTES: usize = 64 * 1024;

/// Which of a project's versions.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Pick {
    Version(String),
    Channel(String),
}

impl Pick {
    pub fn channel(&self) -> Option<String> {
        match self {
            Pick::Channel(channel) => Some(channel.clone()),
            Pick::Version(_) => None,
        }
    }
}

#[derive(Debug, thiserror::Error)]
pub enum PublisherError {
    #[error("could not resolve {did}'s PDS: {reason}")]
    Resolve { did: String, reason: String },
    #[error("request to the publisher's PDS failed: {0}")]
    Http(#[from] reqwest::Error),
    #[error("the publisher's PDS answered HTTP {status} for {what}")]
    Status { what: String, status: u16 },
    #[error("the publisher's PDS answered {what} with {name}")]
    Xrpc { what: String, name: String },
    #[error("{0}")]
    Invalid(String),
}

/// Where `did`'s PDS serves the blob `cid` names.
pub fn blob_url(pds: &str, did: &str, cid: &str) -> String {
    format!(
        "{}/xrpc/com.atproto.sync.getBlob?did={}&cid={}",
        pds.trim_end_matches('/'),
        urlencoding::encode(did),
        urlencoding::encode(cid)
    )
}

async fn read_body(
    response: reqwest::Response,
    limit: usize,
    what: &str,
) -> Result<Vec<u8>, PublisherError> {
    match read_capped(response, limit).await {
        Ok(bytes) => Ok(bytes),
        Err(ReadError::Http(e)) => Err(e.into()),
        Err(ReadError::TooLarge { limit }) => Err(PublisherError::Invalid(format!(
            "{what} is larger than {limit} bytes"
        ))),
    }
}

/// `did`'s PDS, from its DID document.
pub async fn resolve_pds(
    http: &reqwest::Client,
    plc_url: &str,
    did: &str,
) -> Result<String, PublisherError> {
    let fail = |reason: String| PublisherError::Resolve {
        did: did.to_owned(),
        reason,
    };
    if crate::testing::identity::forging() {
        let doc = crate::testing::identity::did_document(did);
        return crate::profile::find_service_endpoint(&doc, "atproto_pds")
            .ok_or_else(|| fail("the DID document names no PDS".into()));
    }
    let response = http
        .get(crate::profile::did_document_url(plc_url, did))
        .send()
        .await?;
    let status = response.status();
    let bytes = read_body(response, MAX_DID_DOC_BYTES, "the DID document").await?;
    if !status.is_success() {
        return Err(fail(format!(
            "its DID document answered HTTP {}",
            status.as_u16()
        )));
    }
    let doc: Value = serde_json::from_slice(&bytes)
        .map_err(|e| fail(format!("the DID document isn't JSON: {e}")))?;
    if doc["id"].as_str() != Some(did) {
        return Err(fail("the DID document is for another DID".into()));
    }
    doc["service"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|s| {
            s["id"]
                .as_str()
                .and_then(|id| id.rsplit_once('#'))
                .is_some_and(|(_, fragment)| fragment == "atproto_pds")
        })
        .and_then(|s| s["serviceEndpoint"].as_str())
        .map(str::to_owned)
        .ok_or_else(|| fail("the DID document names no PDS".into()))
}

#[derive(Debug, Deserialize)]
struct RecordView {
    #[serde(default)]
    cid: String,
    value: Value,
}

async fn get_record(
    http: &reqwest::Client,
    pds: &str,
    did: &str,
    collection: &str,
    rkey: &str,
) -> Result<Option<RecordView>, PublisherError> {
    let what = format!("{collection}/{rkey}");
    let url = format!(
        "{}/xrpc/com.atproto.repo.getRecord?repo={}&collection={}&rkey={}",
        pds.trim_end_matches('/'),
        urlencoding::encode(did),
        urlencoding::encode(collection),
        urlencoding::encode(rkey),
    );
    let response = http.get(&url).send().await?;
    let status = response.status();
    let bytes = read_body(response, MAX_RECORD_BYTES, &what).await?;
    let body: Option<Value> = serde_json::from_slice(&bytes).ok();
    if let Some(name) = body
        .as_ref()
        .and_then(|b| b.get("error"))
        .and_then(Value::as_str)
    {
        return if name == "RecordNotFound" {
            Ok(None)
        } else {
            Err(PublisherError::Xrpc {
                what,
                name: name.to_owned(),
            })
        };
    }
    match body {
        _ if !status.is_success() => Err(PublisherError::Status {
            what,
            status: status.as_u16(),
        }),
        Some(value) => serde_json::from_value(value)
            .map(Some)
            .map_err(|e| PublisherError::Invalid(format!("{what} is unreadable: {e}"))),
        None => Err(PublisherError::Invalid(format!(
            "the publisher's PDS answered {what} with something that isn't JSON"
        ))),
    }
}

/// The record a strong reference pins, which must be in `did`'s own
/// `collection` and match the pinned CID.
async fn follow(
    http: &reqwest::Client,
    pds: &str,
    did: &str,
    collection: &str,
    pinned: &Value,
) -> Result<(StrongRef, Value), PublisherError> {
    let (Some(uri), Some(cid)) = (pinned["uri"].as_str(), pinned["cid"].as_str()) else {
        return Err(PublisherError::Invalid(format!(
            "a reference to a {collection} names no uri and cid"
        )));
    };
    let rkey = uri
        .strip_prefix(&format!("at://{did}/{collection}/"))
        .filter(|rkey| !rkey.is_empty() && !rkey.contains('/'))
        .ok_or_else(|| {
            PublisherError::Invalid(format!("{uri} is not one of {did}'s {collection} records"))
        })?;
    let record = get_record(http, pds, did, collection, rkey)
        .await?
        .ok_or_else(|| PublisherError::Invalid(format!("{uri} doesn't exist")))?;
    use happyview_provider::cid::{CidCheck, verify_record_cid};
    if record.cid != cid || verify_record_cid(cid, &record.value) != CidCheck::Match {
        return Err(PublisherError::Invalid(format!(
            "{uri} doesn't match the CID that pins it"
        )));
    }
    Ok((
        StrongRef {
            uri: uri.to_owned(),
            cid: cid.to_owned(),
        },
        record.value,
    ))
}

/// The version of `did`'s project `name` that `pick` names, read from its
/// records, with the PDS it was read from. `None` when there is no such
/// version or channel.
pub async fn version_view(
    http: &reqwest::Client,
    plc_url: &str,
    did: &str,
    name: &str,
    pick: &Pick,
) -> Result<Option<(VersionView, String)>, PublisherError> {
    let pds = resolve_pds(http, plc_url, did).await?;
    let (version_ref, version) = match pick {
        Pick::Version(version) => {
            let rkey = format!("{name}:{version}");
            let Some(record) = get_record(http, &pds, did, VERSION, &rkey).await? else {
                return Ok(None);
            };
            let uri = format!("at://{did}/{VERSION}/{rkey}");
            use happyview_provider::cid::{CidCheck, verify_record_cid};
            if verify_record_cid(&record.cid, &record.value) == CidCheck::Mismatch {
                return Err(PublisherError::Invalid(format!(
                    "{uri} doesn't match its own CID"
                )));
            }
            (
                StrongRef {
                    uri,
                    cid: record.cid,
                },
                record.value,
            )
        }
        Pick::Channel(channel) => {
            let rkey = format!("{name}:{channel}");
            let Some(record) = get_record(http, &pds, did, CHANNEL, &rkey).await? else {
                return Ok(None);
            };
            follow(http, &pds, did, VERSION, &record.value["version"]).await?
        }
    };

    let project = format!("at://{did}/{PROJECT}/{name}");
    let number = version["version"].as_str().unwrap_or_default();
    let rkey_version = version_ref
        .uri
        .rsplit_once(&format!("/{name}:"))
        .map(|(_, v)| v);
    if version["project"].as_str() != Some(project.as_str()) || rkey_version != Some(number) {
        return Err(PublisherError::Invalid(format!(
            "{} is not a version of {project}",
            version_ref.uri
        )));
    }
    if let Pick::Version(asked) = pick
        && asked != number
    {
        return Err(PublisherError::Invalid(format!(
            "{} names version {number}, not {asked}",
            version_ref.uri
        )));
    }

    let (manifest_ref, manifest) = follow(http, &pds, did, MANIFEST, &version["manifest"]).await?;
    if manifest["project"].as_str() != Some(project.as_str()) {
        return Err(PublisherError::Invalid(format!(
            "{} is not a manifest of {project}",
            manifest_ref.uri
        )));
    }
    let artifact = manifest["artifacts"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|a| a["$type"].as_str() == Some(PLUGIN_ARTIFACT))
        .ok_or_else(|| {
            PublisherError::Invalid(format!("{} carries no plugin", manifest_ref.uri))
        })?;
    let artifact: PluginArtifact = serde_json::from_value(artifact.clone()).map_err(|e| {
        PublisherError::Invalid(format!("{}'s plugin is unreadable: {e}", manifest_ref.uri))
    })?;

    let view = VersionView {
        uri: version_ref.uri,
        cid: version_ref.cid,
        did: did.to_owned(),
        name: name.to_owned(),
        version: number.to_owned(),
        kind: Some("plugin".into()),
        manifest: manifest_ref,
        artifact,
        changelog: None,
        availability: "available".into(),
        suspect: false,
        lifecycle: VersionLifecycle::default(),
        indexed_at: None,
    };
    Ok(Some((view, pds)))
}

/// The install a version read from its publisher describes, its artifacts
/// served by the publisher's PDS.
pub fn install_for(pds: &str, view: &VersionView, channel: Option<String>) -> RegistryInstall {
    let manifest_blob_cid = view.artifact.manifest.cid().to_owned();
    let package_cid = view.artifact.package.cid().to_owned();
    RegistryInstall {
        did: view.did.clone(),
        name: view.name.clone(),
        channel,
        version: view.version.clone(),
        version_uri: Some(view.uri.clone()),
        manifest_cid: Some(view.manifest.cid.clone()).filter(|c| !c.is_empty()),
        manifest_url: blob_url(pds, &view.did, &manifest_blob_cid),
        manifest_blob_cid,
        package_url: blob_url(pds, &view.did, &package_cid),
        package_cid,
    }
}

#[cfg(test)]
pub(crate) mod fixture {
    use serde_json::{Value, json};
    use wiremock::matchers::{method, path, query_param};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    pub const DID: &str = "did:plc:publisher";

    pub fn cid(bytes: &[u8]) -> String {
        crate::cid_verify::raw_cid(bytes).unwrap().to_string()
    }

    pub fn record_cid(value: &Value) -> String {
        happyview_provider::cid::compute_record_cid(value)
            .unwrap()
            .to_string()
    }

    /// A PLC directory and PDS on one mock server, for [`DID`].
    pub async fn start() -> MockServer {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path(format!("/{DID}")))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "id": DID,
                "service": [{
                    "id": "#atproto_pds",
                    "type": "AtprotoPersonalDataServer",
                    "serviceEndpoint": server.uri(),
                }],
            })))
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/xrpc/com.atproto.repo.getRecord"))
            .respond_with(ResponseTemplate::new(400).set_body_json(json!({
                "error": "RecordNotFound", "message": "no record",
            })))
            .with_priority(10)
            .mount(&server)
            .await;
        server
    }

    pub async fn record(
        server: &MockServer,
        collection: &str,
        rkey: &str,
        value: &Value,
    ) -> String {
        let cid = record_cid(value);
        Mock::given(method("GET"))
            .and(path("/xrpc/com.atproto.repo.getRecord"))
            .and(query_param("repo", DID))
            .and(query_param("collection", collection))
            .and(query_param("rkey", rkey))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "uri": format!("at://{DID}/{collection}/{rkey}"),
                "cid": cid,
                "value": value,
            })))
            .mount(server)
            .await;
        cid
    }

    pub async fn blob(server: &MockServer, cid: &str, bytes: Vec<u8>) {
        Mock::given(method("GET"))
            .and(path("/xrpc/com.atproto.sync.getBlob"))
            .and(query_param("did", DID))
            .and(query_param("cid", cid))
            .respond_with(ResponseTemplate::new(200).set_body_bytes(bytes))
            .mount(server)
            .await;
    }

    fn blob_ref(cid: &str, mime: &str) -> Value {
        json!({ "$type": "blob", "ref": { "$link": cid }, "mimeType": mime, "size": 1 })
    }

    /// Publish `name` at `version` with the given artifact CIDs, and point
    /// `channel` at it when one is named.
    pub async fn publish(
        server: &MockServer,
        name: &str,
        version: &str,
        manifest_blob_cid: &str,
        package_cid: &str,
        channel: Option<&str>,
    ) {
        let project = format!("at://{DID}/software.release.project/{name}");
        let manifest = json!({
            "$type": "software.release.manifest",
            "project": project,
            "artifacts": [{
                "$type": "at.happyproto.plugin.v1",
                "package": blob_ref(package_cid, "application/wasm"),
                "manifest": blob_ref(manifest_blob_cid, "application/json"),
                "pluginType": "library",
                "apiVersion": "2",
                "capabilities": [],
                "license": "MIT",
                "sections": { "description": "A plugin." },
            }],
        });
        let manifest_rkey = format!("3m{}", name.len());
        let manifest_cid = record(
            server,
            "software.release.manifest",
            &manifest_rkey,
            &manifest,
        )
        .await;
        let version_rkey = format!("{name}:{version}");
        let version_value = json!({
            "$type": "software.release.version",
            "project": project,
            "version": version,
            "manifest": {
                "uri": format!("at://{DID}/software.release.manifest/{manifest_rkey}"),
                "cid": manifest_cid,
            },
        });
        let version_cid = record(
            server,
            "software.release.version",
            &version_rkey,
            &version_value,
        )
        .await;
        if let Some(channel) = channel {
            let value = json!({
                "$type": "software.release.channel",
                "project": project,
                "name": channel,
                "version": {
                    "uri": format!("at://{DID}/software.release.version/{version_rkey}"),
                    "cid": version_cid,
                },
            });
            record(
                server,
                "software.release.channel",
                &format!("{name}:{channel}"),
                &value,
            )
            .await;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::fixture::*;
    use super::*;
    use serde_json::json;
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    #[tokio::test]
    async fn a_pinned_version_is_read_from_the_publisher() {
        let server = start().await;
        publish(
            &server,
            "p",
            "1.2.0",
            &cid(b"manifest"),
            &cid(b"package"),
            None,
        )
        .await;

        let (view, pds) = version_view(
            &reqwest::Client::new(),
            &server.uri(),
            DID,
            "p",
            &Pick::Version("1.2.0".into()),
        )
        .await
        .unwrap()
        .unwrap();
        assert_eq!(pds, server.uri());
        assert_eq!(view.version, "1.2.0");
        assert_eq!(
            view.uri,
            format!("at://{DID}/software.release.version/p:1.2.0")
        );
        assert_eq!(view.artifact.manifest.cid(), cid(b"manifest"));
        assert_eq!(view.artifact.package.cid(), cid(b"package"));
        assert!(view.installable());

        let install = install_for(&pds, &view, None);
        assert_eq!(
            install.package_url,
            format!(
                "{}/xrpc/com.atproto.sync.getBlob?did=did%3Aplc%3Apublisher&cid={}",
                server.uri(),
                cid(b"package")
            )
        );
    }

    #[tokio::test]
    async fn a_channel_is_followed_to_its_version() {
        let server = start().await;
        publish(
            &server,
            "p",
            "1.3.0",
            &cid(b"manifest"),
            &cid(b"package"),
            Some("beta"),
        )
        .await;

        let (view, _) = version_view(
            &reqwest::Client::new(),
            &server.uri(),
            DID,
            "p",
            &Pick::Channel("beta".into()),
        )
        .await
        .unwrap()
        .unwrap();
        assert_eq!(view.version, "1.3.0");
    }

    #[tokio::test]
    async fn a_missing_version_or_channel_is_none() {
        let server = start().await;
        let http = reqwest::Client::new();
        for pick in [
            Pick::Version("9.9.9".into()),
            Pick::Channel("latest".into()),
        ] {
            let found = version_view(&http, &server.uri(), DID, "p", &pick)
                .await
                .unwrap();
            assert!(found.is_none(), "{pick:?}");
        }
    }

    #[tokio::test]
    async fn a_channel_pinning_another_cid_is_refused() {
        let server = start().await;
        publish(
            &server,
            "p",
            "1.0.0",
            &cid(b"manifest"),
            &cid(b"package"),
            None,
        )
        .await;
        let value = json!({
            "project": format!("at://{DID}/software.release.project/p"),
            "name": "latest",
            "version": {
                "uri": format!("at://{DID}/software.release.version/p:1.0.0"),
                "cid": "bafyreiwrong",
            },
        });
        record(&server, "software.release.channel", "p:latest", &value).await;

        let err = version_view(
            &reqwest::Client::new(),
            &server.uri(),
            DID,
            "p",
            &Pick::Channel("latest".into()),
        )
        .await
        .unwrap_err();
        assert!(err.to_string().contains("doesn't match the CID"), "{err}");
    }

    #[tokio::test]
    async fn a_did_document_for_another_did_is_refused() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path(format!("/{DID}")))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "id": "did:plc:someoneelse",
                "service": [{ "id": "#atproto_pds", "serviceEndpoint": server.uri() }],
            })))
            .mount(&server)
            .await;
        let err = resolve_pds(&reqwest::Client::new(), &server.uri(), DID)
            .await
            .unwrap_err();
        assert!(matches!(err, PublisherError::Resolve { .. }), "{err:?}");
    }
}
