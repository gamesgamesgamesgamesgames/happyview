//! A template install, upgrade, or removal: one revision of the deployed
//! project with origin `template`, built, stored, and served as a dashboard
//! edit is. An instance with no project gets its first bundle this way.
//!
//! Each place the revision writes is recorded as an edit since the base, so
//! the next `hpy` deploy that doesn't carry it is refused as drift.

use std::collections::BTreeMap;
use std::path::PathBuf;

use sha2::{Digest, Sha256};

use crate::AppState;
use crate::config::project::PROJECT_FILE;
use crate::project::ProjectSnapshot;

use super::changes::Changes;
use super::drift::{self, Edit, Files, Kind};
use super::edit::EditError;
use super::store::{self, NewDeployment, Origin, SaveError};
use super::{Problem, boot, bundle, problems, serve, stage};

const ATTEMPTS: usize = 5;

#[derive(Debug)]
pub struct Revision<T> {
    pub sha256: String,
    pub changes: Changes,
    pub backfills: Vec<String>,
    pub warnings: Vec<Problem>,
    pub outcome: T,
}

/// Store and serve what `make` turns the deployed project's files into.
/// `make` is called again from the newer files whenever another writer lands
/// first. `may_backfill` is whether the caller may start the backfills the
/// result would.
pub async fn revise<T, F>(
    state: &AppState,
    template_id: &str,
    by: &str,
    may_backfill: bool,
    mut make: F,
) -> Result<Revision<T>, EditError>
where
    F: FnMut(&Files) -> Result<(Files, T), EditError>,
{
    if let Some(root) = &state.config.project_root {
        return Err(EditError::FromFile(root.clone()));
    }
    for _ in 0..ATTEMPTS {
        let turn = boot::install_turn().await;
        let current = store::current(&state.db, state.db_backend)
            .await
            .map_err(|e| {
                EditError::Internal(format!("could not read the deployed project: {e}"))
            })?;
        let files = match &current {
            Some(current) => {
                let archive = store::archive(&state.db, state.db_backend, current.id)
                    .await
                    .map_err(|e| {
                        EditError::Internal(format!("could not read the deployed project: {e}"))
                    })?
                    .ok_or_else(|| {
                        EditError::Internal("the deployed project went missing".into())
                    })?;
                bundle::files(&archive).map_err(EditError::Invalid)?
            }
            None => Files::new(),
        };
        let (next, outcome) = make(&files)?;
        let packed = bundle::pack(&next);
        let sha256 = hex::encode(Sha256::digest(&packed));
        let staged = stage(state, bytes::Bytes::from(packed.clone())).await?;
        let network = network_backfills(state, &next).await;
        if !may_backfill {
            let mut would = boot::declared_backfills(state, &staged.report.snapshot).await;
            would.extend(network.iter().cloned());
            if !would.is_empty() {
                return Err(EditError::Forbidden(format!(
                    "this would start a backfill of {}, which needs the backfill:create permission",
                    would.join(", ")
                )));
            }
        }
        let served = state.project.load_full();
        let edits = edits(
            template_id,
            &files,
            &next,
            &[&served, &staged.report.snapshot],
            &crate::db::now_rfc3339(),
            by,
        );
        let earlier = current
            .as_ref()
            .map(|c| c.edited.as_slice())
            .unwrap_or_default();
        let all_edits = drift::accumulate(earlier, edits);
        match store::save(
            &state.db,
            state.db_backend,
            NewDeployment {
                sha256: &sha256,
                bundle: &packed,
                deployed_by: by,
                origin: Origin::Template,
                edited: &all_edits,
                plugins: None,
                parent: current.as_ref().map(|d| d.id),
            },
        )
        .await
        {
            Ok(_) => {}
            Err(SaveError::Raced) => {
                drop(turn);
                continue;
            }
            Err(SaveError::Db(e)) => {
                return Err(EditError::Internal(format!(
                    "could not store the project: {e}"
                )));
            }
        }
        let changes = staged.changes.clone();
        let served = serve(state, staged, &sha256, turn).await;
        let mut backfills = served.backfills;
        backfills.extend(start_network_backfills(state, network, by).await);
        return Ok(Revision {
            sha256,
            changes,
            backfills,
            warnings: problems(&served.warnings),
            outcome,
        });
    }
    Err(EditError::Busy)
}

/// The network lexicons `files` declares with `backfill = true` that aren't
/// tracked yet and whose collection has never been backfilled. Settings
/// apply on first track only, so a lexicon already tracked starts nothing.
async fn network_backfills(state: &AppState, files: &Files) -> Vec<String> {
    let Some(config) = files
        .get(PROJECT_FILE)
        .and_then(|text| std::str::from_utf8(text).ok())
        .and_then(|text| {
            crate::config::project::parse_project_config(text, PROJECT_FILE.as_ref()).ok()
        })
    else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for nsid in &config.network_lexicons.include {
        let wanted = config
            .network_lexicon_override(nsid)
            .and_then(|o| o.backfill)
            .unwrap_or(false);
        if wanted && state.lexicons.holder(nsid).is_none() && !state.source.has_backfill(nsid).await
        {
            out.push(nsid.clone());
        }
    }
    out
}

/// Held while a network backfill is checked and started, so two revisions
/// that first track the same lexicon start it once: a started backfill
/// leaves a job, which `has_backfill` sees.
static STARTING: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

/// Start the backfill of each of `nsids` that serving tracked as an indexed
/// record collection.
async fn start_network_backfills(state: &AppState, nsids: Vec<String>, by: &str) -> Vec<String> {
    let _starting = STARTING.lock().await;
    let mut started = Vec::new();
    for nsid in nsids {
        if !state.lexicons.is_indexed(&nsid) || state.source.has_backfill(&nsid).await {
            continue;
        }
        match state.start_automatic_backfill(nsid.clone(), by).await {
            Ok(Some(_)) => started.push(nsid),
            Ok(None) => {}
            Err(e) => tracing::warn!(
                collection = %nsid,
                error = %e,
                "failed to start the declared backfill"
            ),
        }
    }
    started
}

/// What serving some files would do, worked out without storing or
/// serving them.
#[derive(Debug)]
pub struct DryRun {
    pub changes: Changes,
    pub backfills: Vec<String>,
    pub warnings: Vec<Problem>,
    /// Each script's path, with its trigger.
    pub scripts: Vec<(String, String)>,
}

pub async fn dry_run(
    state: &AppState,
    files: &Files,
) -> Result<DryRun, Vec<crate::project::Diagnostic>> {
    let staged = match stage(state, bytes::Bytes::from(bundle::pack(files))).await {
        Ok(staged) => staged,
        Err(super::DeployError::Invalid(found)) => return Err(found),
        Err(e) => {
            return Err(vec![crate::project::Diagnostic::error(
                "",
                format!("{e:?}"),
            )]);
        }
    };
    let snapshot = &staged.report.snapshot;
    let mut backfills = boot::declared_backfills(state, snapshot).await;
    backfills.extend(network_backfills(state, files).await);
    Ok(DryRun {
        backfills,
        scripts: snapshot
            .scripts
            .values()
            .map(|s| (s.path.to_string_lossy().into_owned(), s.trigger.clone()))
            .collect(),
        warnings: problems(&staged.warnings),
        changes: staged.changes,
    })
}

/// The files of the deployed project, or none when nothing is deployed.
pub async fn current_files(state: &AppState) -> Result<Files, EditError> {
    let Some(current) = store::current(&state.db, state.db_backend)
        .await
        .map_err(|e| EditError::Internal(format!("could not read the deployed project: {e}")))?
    else {
        return Ok(Files::new());
    };
    let archive = store::archive(&state.db, state.db_backend, current.id)
        .await
        .map_err(|e| EditError::Internal(format!("could not read the deployed project: {e}")))?
        .ok_or_else(|| EditError::Internal("the deployed project went missing".into()))?;
    bundle::files(&archive).map_err(EditError::Invalid)
}

/// Every place `after` differs from `before`, as edits: a lexicon or script
/// file by its id, any other file as the template's, and `happyview.toml` as
/// the template's `[templates]` entry.
pub fn edits(
    template_id: &str,
    before: &Files,
    after: &Files,
    snapshots: &[&ProjectSnapshot],
    at: &str,
    by: &str,
) -> Vec<Edit> {
    let triggers: BTreeMap<PathBuf, String> = snapshots
        .iter()
        .flat_map(|s| s.scripts.values())
        .map(|s| (s.path.clone(), s.trigger.clone()))
        .collect();
    let mut paths: Vec<&String> = before.keys().chain(after.keys()).collect();
    paths.sort();
    paths.dedup();
    paths
        .into_iter()
        .filter(|path| before.get(*path) != after.get(*path))
        .map(|path| {
            let (kind, id, key) = if path == PROJECT_FILE {
                (
                    Kind::Template,
                    template_id.to_string(),
                    vec!["templates".to_string(), template_id.to_string()],
                )
            } else if let Some(nsid) = crate::template::package::lexicon_id(path) {
                (Kind::Lexicon, nsid, Vec::new())
            } else if let Some(trigger) = triggers.get(&PathBuf::from(path)) {
                (Kind::Script, trigger.clone(), Vec::new())
            } else {
                (Kind::Template, template_id.to_string(), Vec::new())
            };
            Edit {
                kind,
                id,
                path: path.clone(),
                key,
                at: at.to_string(),
                by: by.to_string(),
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test(flavor = "multi_thread")]
    async fn a_writer_landing_first_makes_the_revision_start_again() {
        let state = crate::test_support::test_state_with_pool(
            crate::test_support::migrated_memory_pool().await,
        );
        let mut calls = 0;
        let result = revise(&state, "bm", "did:plc:templateadmin", false, |files| {
            calls += 1;
            if calls == 1 {
                let other = Files::from([(PROJECT_FILE.to_string(), b"# other\n".to_vec())]);
                let packed = bundle::pack(&other);
                let sha256 = hex::encode(Sha256::digest(&packed));
                tokio::task::block_in_place(|| {
                    tokio::runtime::Handle::current().block_on(store::save(
                        &state.db,
                        state.db_backend,
                        NewDeployment {
                            sha256: &sha256,
                            bundle: &packed,
                            deployed_by: "did:plc:other",
                            origin: Origin::Hpy,
                            edited: &[],
                            plugins: None,
                            parent: None,
                        },
                    ))
                })
                .unwrap();
            }
            let mut next = files.clone();
            let mut toml = next.get(PROJECT_FILE).cloned().unwrap_or_default();
            toml.extend_from_slice(b"# bm\n");
            next.insert(PROJECT_FILE.to_string(), toml);
            Ok((next, ()))
        })
        .await
        .unwrap();
        assert_eq!(calls, 2);
        let files = current_files(&state).await.unwrap();
        assert_eq!(files[PROJECT_FILE], b"# other\n# bm\n");
        assert_eq!(
            hex::encode(Sha256::digest(bundle::pack(&files))),
            result.sha256
        );
    }

    #[test]
    fn each_changed_place_is_an_edit() {
        let before = Files::from([
            (PROJECT_FILE.to_string(), b"".to_vec()),
            ("src/jobs/keep.lua".to_string(), b"1".to_vec()),
            ("src/lib/templates/bm/gone.lua".to_string(), b"1".to_vec()),
        ]);
        let after = Files::from([
            (PROJECT_FILE.to_string(), b"[templates.bm]".to_vec()),
            ("src/jobs/keep.lua".to_string(), b"1".to_vec()),
            (
                "src/lexicons/com/example/thing.json".to_string(),
                b"{}".to_vec(),
            ),
        ]);
        let found = edits("bm", &before, &after, &[], "t", "did:plc:x");
        let places: Vec<(Kind, &str, &str, Vec<String>)> = found
            .iter()
            .map(|e| (e.kind, e.id.as_str(), e.path.as_str(), e.key.clone()))
            .collect();
        assert_eq!(
            places,
            [
                (
                    Kind::Template,
                    "bm",
                    PROJECT_FILE,
                    vec!["templates".to_string(), "bm".to_string()]
                ),
                (
                    Kind::Lexicon,
                    "com.example.thing",
                    "src/lexicons/com/example/thing.json",
                    vec![]
                ),
                (
                    Kind::Template,
                    "bm",
                    "src/lib/templates/bm/gone.lua",
                    vec![]
                ),
            ]
        );
    }
}
