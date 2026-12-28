//! Naming a plugin by its registry project rather than by a URL:
//! `<did-or-handle>/<name>@<version-or-channel>`, or the at:// URI of a
//! `software.release.version`. A reference is resolved through the plugin
//! registry, or from the publisher's own records when the registry can't
//! answer.

use std::fmt;

use super::RegistryInstall;
use super::artifacts::ArtifactSources;
use super::publisher::{self, Pick, PublisherError};
use super::registry_source::{
    RegistrySource, SourceError, TRACKS, VersionView, registry_install_for,
};

const VERSION_COLLECTION: &str = "software.release.version";

/// A registry project and which of its versions.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RegistryRef {
    /// A DID, or a handle still to be resolved to one.
    pub actor: String,
    pub name: String,
    pub pick: Pick,
}

impl fmt::Display for RegistryRef {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let (Pick::Version(at) | Pick::Channel(at)) = &self.pick;
        write!(f, "{}/{}@{at}", self.actor, self.name)
    }
}

impl RegistryRef {
    /// `None` for a source not written as a reference, such as a URL, which
    /// is left to whatever reads URLs.
    pub fn parse(source: &str) -> Option<Result<Self, String>> {
        let source = source.trim();
        if let Some(rest) = source.strip_prefix("at://") {
            return Some(Self::parse_version_uri(source, rest));
        }
        if source.contains("://") {
            return None;
        }
        let (actor, rest) = source.split_once('/')?;
        if !looks_like_actor(actor) {
            return None;
        }
        let Some((name, at)) = rest.split_once('@') else {
            return Some(Err(format!(
                "'{source}' names no version: write {source}@<version> or {source}@<channel>"
            )));
        };
        Some(Self::checked(source, actor, name, at, true))
    }

    fn parse_version_uri(source: &str, rest: &str) -> Result<Self, String> {
        let bad = || format!("'{source}' is not the at:// URI of a {VERSION_COLLECTION} record");
        let mut parts = rest.split('/');
        let (Some(did), Some(collection), Some(rkey), None) =
            (parts.next(), parts.next(), parts.next(), parts.next())
        else {
            return Err(bad());
        };
        if !did.starts_with("did:") || collection != VERSION_COLLECTION {
            return Err(bad());
        }
        let (name, version) = rkey.split_once(':').ok_or_else(bad)?;
        Self::checked(source, did, name, version, false)
    }

    fn checked(
        source: &str,
        actor: &str,
        name: &str,
        at: &str,
        channels: bool,
    ) -> Result<Self, String> {
        if !is_project_name(name) {
            return Err(format!(
                "'{source}': '{name}' is not a project name (lowercase letters, digits and hyphens)"
            ));
        }
        if at.is_empty()
            || at.len() > 64
            || !at
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'+' | b'_'))
        {
            return Err(format!("'{source}': '{at}' is not a version or channel"));
        }
        let pick = if channels && TRACKS.contains(&at) {
            Pick::Channel(at.to_owned())
        } else {
            Pick::Version(at.to_owned())
        };
        Ok(Self {
            actor: actor.trim_start_matches('@').to_owned(),
            name: name.to_owned(),
            pick,
        })
    }
}

fn looks_like_actor(actor: &str) -> bool {
    let actor = actor.trim_start_matches('@');
    actor.starts_with("did:") || atrium_api::types::string::Handle::new(actor.to_owned()).is_ok()
}

fn is_project_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 64
        && !name.starts_with('-')
        && !name.ends_with('-')
        && name
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}

#[derive(Debug, thiserror::Error)]
pub enum LookupError {
    #[error("{0}")]
    Actor(String),
    #[error("the registry could not be read: {0}")]
    Registry(#[from] SourceError),
    #[error("the publisher's records could not be read: {0}")]
    Publisher(#[from] PublisherError),
    #[error("{did} has published no {what} of {name}")]
    NotFound {
        did: String,
        name: String,
        what: String,
    },
    #[error("{0}")]
    NotInstallable(String),
    #[error("the registry answered for {got} when asked for {asked}")]
    WrongProject { asked: String, got: String },
    #[error("there is no registry or publisher fallback to resolve a reference through")]
    NoSource,
}

impl LookupError {
    /// Whether the failure was in reaching an answer, rather than the answer.
    pub fn is_unreachable(&self) -> bool {
        matches!(
            self,
            LookupError::Actor(_)
                | LookupError::Registry(_)
                | LookupError::Publisher(
                    PublisherError::Resolve { .. }
                        | PublisherError::Http(_)
                        | PublisherError::Status { .. }
                )
        )
    }
}

/// A version found for a reference, and the install that fetches it.
#[derive(Debug, Clone)]
pub struct Found {
    pub view: VersionView,
    pub channel: Option<String>,
    pub install: RegistryInstall,
}

/// The version of `did`'s `name` that `pick` names: from the registry when
/// there is one, or from the publisher's records when the registry fails to
/// answer and `sources` allow it. An answer from the registry, including
/// that there is no such version, is final.
pub async fn lookup(
    http: &reqwest::Client,
    sources: &ArtifactSources,
    registry: Option<&RegistrySource>,
    did: &str,
    name: &str,
    pick: &Pick,
) -> Result<Option<Found>, LookupError> {
    let channel = pick.channel();
    if let Some(source) = registry {
        let answer = match pick {
            Pick::Version(version) => source.get_version(http, did, name, version).await,
            Pick::Channel(channel) => source.resolve_channel(http, did, name, channel).await,
        };
        match answer {
            Ok(view) => {
                return Ok(view.map(|view| Found {
                    install: registry_install_for(source, &view, channel.clone()),
                    view,
                    channel,
                }));
            }
            Err(e) if sources.plc_url.is_none() => return Err(e.into()),
            Err(e) => {
                tracing::warn!(did, plugin = name, error = %e, "the registry did not answer; reading the publisher's records");
            }
        }
    }
    let Some(plc_url) = &sources.plc_url else {
        return Err(LookupError::NoSource);
    };
    let Some((view, pds)) = publisher::version_view(http, plc_url, did, name, pick).await? else {
        return Ok(None);
    };
    let install = match registry {
        Some(source) => registry_install_for(source, &view, channel.clone()),
        None => publisher::install_for(&pds, &view, channel.clone()),
    };
    Ok(Some(Found {
        view,
        channel,
        install,
    }))
}

/// Resolve `reference` to an install of a version that may be installed.
pub async fn resolve(
    http: &reqwest::Client,
    sources: &ArtifactSources,
    registry: Option<&RegistrySource>,
    reference: &RegistryRef,
) -> Result<RegistryInstall, LookupError> {
    let did = resolve_actor(&reference.actor).await?;
    let name = &reference.name;
    let found = lookup(http, sources, registry, &did, name, &reference.pick)
        .await?
        .ok_or_else(|| LookupError::NotFound {
            did: did.clone(),
            name: name.clone(),
            what: match &reference.pick {
                Pick::Version(version) => format!("version {version}"),
                Pick::Channel(channel) => format!("release on the {channel} channel"),
            },
        })?;
    if found.view.did != did || &found.view.name != name {
        return Err(LookupError::WrongProject {
            asked: format!("{did}'s {name}"),
            got: format!("{}'s {}", found.view.did, found.view.name),
        });
    }
    if !found.view.installable() {
        return Err(LookupError::NotInstallable(format!(
            "{name} {} can't be installed: it is {}, {}{}",
            found.view.version,
            found.view.lifecycle.state,
            found.view.availability,
            if found.view.suspect {
                ", and suspect"
            } else {
                ""
            },
        )));
    }
    Ok(found.install)
}

/// Resolve `reference`, then fetch, verify and load the plugin it names. A
/// pinned version that resolved before still loads when neither the
/// registry nor the publisher can be reached, from what it resolved to then.
pub async fn load(
    http: &reqwest::Client,
    sources: &ArtifactSources,
    registry: Option<&RegistrySource>,
    reference: &RegistryRef,
) -> Result<super::LoadedPlugin, String> {
    let written = reference.to_string();
    let pinned = matches!(reference.pick, Pick::Version(_));
    let cache = sources.cache.as_ref().filter(|_| pinned);
    let install = match resolve(http, sources, registry, reference).await {
        Ok(install) => {
            if let Some(cache) = cache {
                cache.keep_resolved(&written, &install).await;
            }
            install
        }
        Err(e) if e.is_unreachable() => match cache {
            Some(cache) => match cache.resolved(&written).await {
                Some(install) => {
                    tracing::warn!(reference = %written, error = %e, "using the last resolution of a pinned plugin reference");
                    install
                }
                None => return Err(e.to_string()),
            },
            None => return Err(e.to_string()),
        },
        Err(e) => return Err(e.to_string()),
    };
    let preview = super::loader::fetch_registry_artifacts(http, sources, &install)
        .await
        .map_err(|e| e.to_string())?;
    if preview.manifest.id != install.name {
        return Err(format!(
            "{} {}'s manifest names the plugin '{}', not '{}'",
            install.name, install.version, preview.manifest.id, install.name
        ));
    }
    super::loader::load_from_manifest(http, &preview, None)
        .await
        .map_err(|e| e.to_string())
}

/// A DID as it is, or a handle resolved to its DID.
pub async fn resolve_actor(actor: &str) -> Result<String, LookupError> {
    crate::identity::resolve_identifier(actor)
        .await
        .map(|resolved| resolved.did)
        .map_err(|e| LookupError::Actor(e.to_string()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parsed(source: &str) -> RegistryRef {
        RegistryRef::parse(source).unwrap().unwrap()
    }

    #[test]
    fn a_did_or_handle_name_and_version_is_a_reference() {
        assert_eq!(
            parsed("did:plc:abc/happyview-lua@1.0.0-beta.5"),
            RegistryRef {
                actor: "did:plc:abc".into(),
                name: "happyview-lua".into(),
                pick: Pick::Version("1.0.0-beta.5".into()),
            }
        );
        assert_eq!(
            parsed("@example.com/happyview-lua@1.0.0").actor,
            "example.com"
        );
    }

    #[test]
    fn a_channel_name_picks_the_channel() {
        assert_eq!(
            parsed("example.com/happyview-lua@beta").pick,
            Pick::Channel("beta".into())
        );
    }

    #[test]
    fn a_version_uri_is_a_reference() {
        assert_eq!(
            parsed("at://did:plc:abc/software.release.version/happyview-lua:1.0.0"),
            RegistryRef {
                actor: "did:plc:abc".into(),
                name: "happyview-lua".into(),
                pick: Pick::Version("1.0.0".into()),
            }
        );
        // Through its URI, `beta` is a version string, not a channel.
        assert_eq!(
            parsed("at://did:plc:abc/software.release.version/p:beta").pick,
            Pick::Version("beta".into())
        );
    }

    #[test]
    fn urls_are_not_references() {
        for url in [
            "https://github.com/o/r/releases/download/p-v1/manifest.json",
            "http://localhost:8080/manifest.json",
            "file:///srv/plugins/p/manifest.json",
            "./plugins/p",
        ] {
            assert!(RegistryRef::parse(url).is_none(), "{url}");
        }
    }

    #[test]
    fn a_malformed_reference_is_an_error() {
        for bad in [
            "did:plc:abc/happyview-lua",
            "did:plc:abc/Happyview@1.0.0",
            "did:plc:abc/p@",
            "did:plc:abc/p@1.0/0",
            "at://did:plc:abc/software.release.channel/p:latest",
            "at://did:plc:abc/software.release.version/p",
            "at://handle.example/software.release.version/p:1.0.0",
        ] {
            assert!(
                matches!(RegistryRef::parse(bad), Some(Err(_))),
                "{bad}: {:?}",
                RegistryRef::parse(bad)
            );
        }
    }

    #[test]
    fn a_reference_prints_as_written() {
        assert_eq!(
            parsed("did:plc:abc/p@1.0.0").to_string(),
            "did:plc:abc/p@1.0.0"
        );
    }

    mod lookup {
        use super::super::*;
        use crate::plugin::publisher::fixture;
        use wiremock::matchers::{method, path};
        use wiremock::{Mock, MockServer, ResponseTemplate};

        fn registry(server: &MockServer) -> RegistrySource {
            RegistrySource {
                base_url: server.uri(),
                limit: 100,
            }
        }

        async fn down(server: &MockServer) {
            Mock::given(method("GET"))
                .and(path("/xrpc/at.happyproto.registry.getVersion"))
                .respond_with(ResponseTemplate::new(503))
                .mount(server)
                .await;
        }

        fn with_fallback(plc: &MockServer) -> ArtifactSources {
            ArtifactSources {
                plc_url: Some(plc.uri()),
                cache: None,
            }
        }

        fn reference() -> RegistryRef {
            RegistryRef {
                actor: fixture::DID.into(),
                name: "p".into(),
                pick: Pick::Version("1.2.0".into()),
            }
        }

        #[tokio::test]
        async fn a_registry_that_is_down_falls_back_to_the_publisher() {
            let registry_server = MockServer::start().await;
            down(&registry_server).await;
            let publisher = fixture::start().await;
            fixture::publish(
                &publisher,
                "p",
                "1.2.0",
                &fixture::cid(b"manifest"),
                &fixture::cid(b"package"),
                None,
            )
            .await;

            let install = resolve(
                &reqwest::Client::new(),
                &with_fallback(&publisher),
                Some(&registry(&registry_server)),
                &reference(),
            )
            .await
            .unwrap();
            assert_eq!(install.version, "1.2.0");
            assert_eq!(install.package_cid, fixture::cid(b"package"));
            // Still fetched from the registry first, which may be back.
            assert_eq!(
                install.package_url,
                registry(&registry_server).artifact_url(&fixture::cid(b"package"))
            );
        }

        #[tokio::test]
        async fn without_a_registry_the_artifacts_come_from_the_publisher() {
            let publisher = fixture::start().await;
            fixture::publish(
                &publisher,
                "p",
                "1.2.0",
                &fixture::cid(b"manifest"),
                &fixture::cid(b"package"),
                None,
            )
            .await;

            let install = resolve(
                &reqwest::Client::new(),
                &with_fallback(&publisher),
                None,
                &reference(),
            )
            .await
            .unwrap();
            assert_eq!(
                install.package_url,
                publisher::blob_url(&publisher.uri(), fixture::DID, &fixture::cid(b"package"))
            );
        }

        #[tokio::test]
        async fn a_registry_that_is_down_without_a_fallback_fails() {
            let registry_server = MockServer::start().await;
            down(&registry_server).await;

            let err = resolve(
                &reqwest::Client::new(),
                &ArtifactSources::default(),
                Some(&registry(&registry_server)),
                &reference(),
            )
            .await
            .unwrap_err();
            assert!(matches!(err, LookupError::Registry(_)), "{err:?}");
        }

        #[tokio::test]
        async fn a_registry_that_knows_no_such_version_is_final() {
            let registry_server = MockServer::start().await;
            Mock::given(method("GET"))
                .and(path("/xrpc/at.happyproto.registry.getVersion"))
                .respond_with(ResponseTemplate::new(400).set_body_json(serde_json::json!({
                    "error": "VersionNotFound", "message": "no",
                })))
                .mount(&registry_server)
                .await;
            let publisher = fixture::start().await;
            fixture::publish(
                &publisher,
                "p",
                "1.2.0",
                &fixture::cid(b"manifest"),
                &fixture::cid(b"package"),
                None,
            )
            .await;

            let err = resolve(
                &reqwest::Client::new(),
                &with_fallback(&publisher),
                Some(&registry(&registry_server)),
                &reference(),
            )
            .await
            .unwrap_err();
            assert!(matches!(err, LookupError::NotFound { .. }), "{err:?}");
        }

        #[tokio::test]
        async fn without_the_fallback_a_held_pinned_reference_loads_while_the_registry_is_down() {
            use crate::plugin::artifacts::{ArtifactCache, DEFAULT_CACHE_MAX_BYTES};
            use crate::plugin::loader::registry_fixture;

            let registry_server = MockServer::start().await;
            down(&registry_server).await;
            let dir = tempfile::tempdir().unwrap();
            let cache = ArtifactCache::new(dir.path().to_path_buf(), DEFAULT_CACHE_MAX_BYTES);
            let install = registry_fixture::install_for(&registry_server, "p");
            cache
                .put(
                    &install.manifest_blob_cid,
                    &registry_fixture::manifest_bytes("p"),
                )
                .await;
            cache
                .put(&install.package_cid, &registry_fixture::wasm_bytes())
                .await;
            cache
                .keep_resolved(&reference().to_string(), &install)
                .await;
            let sources = ArtifactSources {
                plc_url: None,
                cache: Some(cache),
            };

            let plugin = load(
                &reqwest::Client::new(),
                &sources,
                Some(&registry(&registry_server)),
                &reference(),
            )
            .await
            .unwrap();
            assert_eq!(plugin.wasm_bytes, registry_fixture::wasm_bytes());
        }

        #[tokio::test]
        async fn a_pinned_reference_loads_offline_from_its_last_resolution() {
            use crate::plugin::artifacts::{ArtifactCache, DEFAULT_CACHE_MAX_BYTES};
            use crate::plugin::loader::registry_fixture::{manifest_bytes, wasm_bytes};

            let dir = tempfile::tempdir().unwrap();
            let cache = || {
                Some(ArtifactCache::new(
                    dir.path().to_path_buf(),
                    DEFAULT_CACHE_MAX_BYTES,
                ))
            };
            let manifest_cid = fixture::cid(&manifest_bytes("p"));
            let package_cid = fixture::cid(&wasm_bytes());
            let publisher = fixture::start().await;
            fixture::publish(&publisher, "p", "1.2.0", &manifest_cid, &package_cid, None).await;
            fixture::blob(&publisher, &manifest_cid, manifest_bytes("p")).await;
            fixture::blob(&publisher, &package_cid, wasm_bytes()).await;
            let http = reqwest::Client::new();

            let online = ArtifactSources {
                plc_url: Some(publisher.uri()),
                cache: cache(),
            };
            let plugin = load(&http, &online, None, &reference()).await.unwrap();
            assert_eq!(plugin.info.id, "p");

            let offline = MockServer::start().await;
            let sources = ArtifactSources {
                plc_url: Some(offline.uri()),
                cache: cache(),
            };
            let plugin = load(&http, &sources, None, &reference()).await.unwrap();
            assert_eq!(plugin.wasm_bytes, wasm_bytes());

            let channel = RegistryRef {
                pick: Pick::Channel("latest".into()),
                ..reference()
            };
            assert!(
                load(&http, &sources, None, &channel).await.is_err(),
                "a channel is never answered from an earlier resolution"
            );
        }
    }
}
