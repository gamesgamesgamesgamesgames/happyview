//! Where a registry release's bytes come from: a local copy, the registry,
//! or the publisher's own PDS. Bytes from any of them are used only when
//! they hash to the CID the release names.

use std::path::{Path, PathBuf};
use std::time::SystemTime;

/// How much the local copy keeps before the least recently used artifacts
/// are dropped.
pub const DEFAULT_CACHE_MAX_BYTES: u64 = 512 * 1024 * 1024;

/// Where a registry release's artifacts may be read from besides the
/// registry. The default reads the registry alone and keeps nothing.
#[derive(Debug, Clone, Default)]
pub struct ArtifactSources {
    /// The PLC directory a publisher's DID resolves through, so its PDS can
    /// serve what the registry doesn't. `None` turns the fallback off.
    pub plc_url: Option<String>,
    pub cache: Option<ArtifactCache>,
}

impl ArtifactSources {
    pub fn for_config(config: &crate::config::Config) -> Self {
        Self {
            plc_url: config
                .plugin_pds_fallback
                .is_on()
                .then(|| config.plc_url.clone()),
            cache: config
                .plugin_cache_dir
                .as_ref()
                .map(|dir| ArtifactCache::new(dir.join("artifacts"), DEFAULT_CACHE_MAX_BYTES)),
        }
    }
}

/// Verified artifacts on disk, one file per CID. Every read is hashed again,
/// so a file that changed on disk is a miss, never a load.
#[derive(Debug, Clone)]
pub struct ArtifactCache {
    dir: PathBuf,
    max_bytes: u64,
}

impl ArtifactCache {
    pub fn new(dir: PathBuf, max_bytes: u64) -> Self {
        Self { dir, max_bytes }
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// The bytes `cid` names, when a copy is held and still hashes to it.
    pub async fn get(&self, cid: &str) -> Option<Vec<u8>> {
        let path = self.path_of(cid)?;
        let cid = cid.to_owned();
        tokio::task::spawn_blocking(move || {
            let bytes = std::fs::read(&path).ok()?;
            if !hashes_to(&bytes, &cid) {
                tracing::warn!(path = %path.display(), "a cached plugin artifact no longer matches its CID; dropping it");
                let _ = std::fs::remove_file(&path);
                return None;
            }
            if let Ok(file) = std::fs::File::options().write(true).open(&path) {
                let _ = file.set_modified(SystemTime::now());
            }
            Some(bytes)
        })
        .await
        .ok()
        .flatten()
    }

    /// Keep `bytes` as the copy of `cid`, then trim the least recently used
    /// copies past the size bound. Failures are logged and otherwise ignored.
    pub async fn put(&self, cid: &str, bytes: &[u8]) {
        let Some(path) = self.path_of(cid) else {
            return;
        };
        if !hashes_to(bytes, cid) {
            return;
        }
        let cache = self.clone();
        let bytes = bytes.to_vec();
        let written = tokio::task::spawn_blocking(move || -> std::io::Result<()> {
            cache.create_dir()?;
            let partial = cache.dir.join(format!(
                ".{}.{}.partial",
                path.file_name()
                    .and_then(|n| n.to_str())
                    .unwrap_or_default(),
                std::process::id()
            ));
            std::fs::write(&partial, &bytes)?;
            std::fs::rename(&partial, &path)?;
            cache.trim(&path);
            Ok(())
        })
        .await;
        match written {
            Ok(Err(e)) => {
                tracing::warn!(dir = %self.dir.display(), error = %e, "could not keep a plugin artifact on disk");
            }
            Err(e) => {
                tracing::warn!(error = %e, "keeping a plugin artifact on disk did not finish");
            }
            Ok(Ok(())) => {}
        }
    }

    /// The install a pinned reference last resolved to, for a boot that can't
    /// reach the registry or the publisher.
    pub async fn resolved(&self, reference: &str) -> Option<super::RegistryInstall> {
        let path = self.resolution_path(reference);
        let bytes = tokio::fs::read(path).await.ok()?;
        serde_json::from_slice(&bytes).ok()
    }

    pub async fn keep_resolved(&self, reference: &str, install: &super::RegistryInstall) {
        let path = self.resolution_path(reference);
        let Ok(json) = serde_json::to_vec(install) else {
            return;
        };
        let cache = self.clone();
        let written = tokio::task::spawn_blocking(move || -> std::io::Result<()> {
            cache.create_dir()?;
            let dir = cache.dir.join("resolved");
            std::fs::create_dir_all(&dir)?;
            let partial = dir.join(format!(".{}.partial", std::process::id()));
            std::fs::write(&partial, json)?;
            std::fs::rename(&partial, &path)
        })
        .await;
        if let Ok(Err(e)) = written {
            tracing::warn!(dir = %self.dir.display(), error = %e, "could not keep a plugin reference's resolution on disk");
        }
    }

    fn resolution_path(&self, reference: &str) -> PathBuf {
        use sha2::{Digest, Sha256};
        self.dir.join("resolved").join(format!(
            "{}.json",
            hex::encode(Sha256::digest(reference.as_bytes()))
        ))
    }

    /// A CID is a file name only when it is plain base32 or base58, so no
    /// value can name a path outside the directory.
    fn path_of(&self, cid: &str) -> Option<PathBuf> {
        let plain =
            !cid.is_empty() && cid.len() <= 128 && cid.bytes().all(|b| b.is_ascii_alphanumeric());
        plain.then(|| self.dir.join(cid))
    }

    fn create_dir(&self) -> std::io::Result<()> {
        let mut builder = std::fs::DirBuilder::new();
        builder.recursive(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt;
            builder.mode(0o700);
        }
        builder.create(&self.dir)
    }

    fn trim(&self, keep: &Path) {
        let Ok(entries) = std::fs::read_dir(&self.dir) else {
            return;
        };
        let mut held: Vec<(SystemTime, u64, PathBuf)> = entries
            .flatten()
            .filter(|e| !e.file_name().to_string_lossy().starts_with('.'))
            .filter_map(|e| {
                let meta = e.metadata().ok().filter(|m| m.is_file())?;
                Some((meta.modified().ok()?, meta.len(), e.path()))
            })
            .collect();
        let mut total: u64 = held.iter().map(|(_, len, _)| len).sum();
        held.sort();
        for (_, len, path) in held {
            if total <= self.max_bytes {
                break;
            }
            if path == keep {
                continue;
            }
            if std::fs::remove_file(&path).is_ok() {
                total -= len;
            }
        }
    }
}

fn hashes_to(bytes: &[u8], cid: &str) -> bool {
    crate::cid_verify::raw_cid(bytes).is_some_and(|actual| actual.to_string() == cid)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cid_of(bytes: &[u8]) -> String {
        crate::cid_verify::raw_cid(bytes).unwrap().to_string()
    }

    #[test]
    fn the_publisher_fallback_follows_the_config() {
        use crate::config::PdsFallback;
        let mut config = crate::test_support::test_config(crate::db::DatabaseBackend::Sqlite);
        config.plc_url = "https://plc.example".into();
        for (fallback, plc_url) in [
            (PdsFallback::Off, None),
            (PdsFallback::InvalidValue, None),
            (PdsFallback::On, Some("https://plc.example")),
        ] {
            config.plugin_pds_fallback = fallback;
            assert_eq!(
                ArtifactSources::for_config(&config).plc_url.as_deref(),
                plc_url,
                "{fallback:?}"
            );
        }
    }

    #[tokio::test]
    async fn a_kept_artifact_reads_back() {
        let dir = tempfile::tempdir().unwrap();
        let cache = ArtifactCache::new(dir.path().join("artifacts"), DEFAULT_CACHE_MAX_BYTES);
        let bytes = b"module".to_vec();
        let cid = cid_of(&bytes);

        assert_eq!(cache.get(&cid).await, None);
        cache.put(&cid, &bytes).await;
        assert_eq!(cache.get(&cid).await, Some(bytes));
    }

    #[tokio::test]
    async fn a_copy_that_changed_on_disk_is_dropped() {
        let dir = tempfile::tempdir().unwrap();
        let cache = ArtifactCache::new(dir.path().to_path_buf(), DEFAULT_CACHE_MAX_BYTES);
        let cid = cid_of(b"module");
        cache.put(&cid, b"module").await;
        std::fs::write(dir.path().join(&cid), b"tampered").unwrap();

        assert_eq!(cache.get(&cid).await, None);
        assert!(!dir.path().join(&cid).exists());
    }

    #[tokio::test]
    async fn bytes_that_do_not_hash_to_the_cid_are_not_kept() {
        let dir = tempfile::tempdir().unwrap();
        let cache = ArtifactCache::new(dir.path().to_path_buf(), DEFAULT_CACHE_MAX_BYTES);
        let cid = cid_of(b"module");
        cache.put(&cid, b"other").await;
        assert!(!dir.path().join(&cid).exists());
    }

    #[tokio::test]
    async fn a_cid_that_is_not_a_plain_name_is_never_a_path() {
        let dir = tempfile::tempdir().unwrap();
        let cache = ArtifactCache::new(dir.path().to_path_buf(), DEFAULT_CACHE_MAX_BYTES);
        for cid in ["", "../escape", "a/b", "bafy.x"] {
            assert_eq!(cache.path_of(cid), None, "{cid}");
        }
    }

    #[tokio::test]
    async fn the_least_recently_used_copies_go_past_the_bound() {
        let dir = tempfile::tempdir().unwrap();
        let cache = ArtifactCache::new(dir.path().to_path_buf(), 10);
        let old = b"aaaaaa".to_vec();
        let new = b"bbbbbb".to_vec();
        cache.put(&cid_of(&old), &old).await;
        let earlier = SystemTime::now() - std::time::Duration::from_secs(60);
        std::fs::File::options()
            .write(true)
            .open(dir.path().join(cid_of(&old)))
            .unwrap()
            .set_modified(earlier)
            .unwrap();
        cache.put(&cid_of(&new), &new).await;

        assert_eq!(cache.get(&cid_of(&old)).await, None);
        assert_eq!(cache.get(&cid_of(&new)).await, Some(new));
    }
}
