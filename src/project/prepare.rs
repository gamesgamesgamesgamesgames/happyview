//! Preparing a project snapshot: every handler, module and test through its
//! interpreter's `validate`, kept as the artifact a run loads, and every
//! literal local import checked against the result.

use std::collections::BTreeSet;
use std::path::Path;

use crate::AppState;
use crate::catalog::path_string;
use crate::plugin::loader::BUILTIN_PREFIX;
use crate::plugin::{ChunkRole, ImportRef, PluginType, PreparedArtifact, ScriptErrorKind};
use crate::project::aliases::Aliases;
use crate::project::boot::Installed;
use crate::project::build::{BuildEnv, Diagnostic};
use crate::project::lexicons::Leniency;
use crate::project::modules::{ModuleError, is_relative, resolve_module};
use crate::project::snapshot::{ProjectScript, ProjectSnapshot, ScriptBody};
use crate::script::checks::{self, InterpreterCheck};

/// The literal imports one prepared file reported.
#[derive(Debug)]
pub struct FileImports {
    /// The importing file's project-relative path, which is also the
    /// referrer its imports resolve against.
    pub path: String,
    pub language_id: String,
    pub imports: Vec<ImportRef>,
}

/// What one file prepared into.
struct Ready {
    artifact: Option<PreparedArtifact>,
    imports: Vec<ImportRef>,
}

async fn prepare_one(
    env: &BuildEnv,
    language: &str,
    source: &str,
    path: &str,
    role: ChunkRole,
) -> Result<Ready, Vec<Diagnostic>> {
    match checks::check_with_interpreter(&env.plugins, &env.executor, language, source, path, role)
        .await
    {
        Ok(InterpreterCheck::Valid(prepared)) => Ok(Ready {
            artifact: prepared.artifact,
            imports: prepared.imports,
        }),
        // An interpreter that predates roles is told nothing about what it is
        // reading and demands `handle` of every chunk. Refusing every module
        // and test for that would stop any project with a shared file from
        // building until the interpreter is upgraded; it runs from source
        // instead, with no imports to check.
        Ok(InterpreterCheck::Refused(errors))
            if !role.is_handler()
                && !errors.is_empty()
                && errors
                    .iter()
                    .all(|e| e.kind == ScriptErrorKind::MissingHandle) =>
        {
            Ok(Ready {
                artifact: None,
                imports: Vec::new(),
            })
        }
        Ok(InterpreterCheck::Refused(errors)) if errors.is_empty() => Err(vec![Diagnostic::error(
            path,
            "the interpreter refused the script without saying why",
        )]),
        Ok(InterpreterCheck::Refused(errors)) => Err(errors
            .into_iter()
            .map(|e| Diagnostic::error(path, e.message).at_line(e.line))
            .collect()),
        Err(e) => Err(vec![Diagnostic::error(path, e.to_string())]),
    }
}

/// Prepare one map of scripts in place, recording each file's imports.
async fn prepare_scripts<'s>(
    env: &BuildEnv,
    scripts: impl Iterator<Item = &'s mut ProjectScript>,
    role: ChunkRole,
    found: &mut Vec<FileImports>,
    diagnostics: &mut Vec<Diagnostic>,
) {
    for ProjectScript {
        path,
        language_id,
        body,
        ..
    } in scripts
    {
        // A compiled module has nothing to prepare, and no interpreter for
        // its language need be installed.
        let ScriptBody::Source { source, artifact } = body else {
            continue;
        };
        let path = path_string(path);
        match prepare_one(env, language_id, source, &path, role).await {
            Ok(ready) => {
                *artifact = ready.artifact;
                found.push(FileImports {
                    path,
                    language_id: language_id.clone(),
                    imports: ready.imports,
                });
            }
            Err(mut errors) => diagnostics.append(&mut errors),
        }
    }
}

/// Prepare every handler, module and test in `snapshot` in place. The
/// artifact sits beside the very source it was prepared from, so a run that
/// sends one is sending what that text compiled to.
pub async fn prepare_files(
    env: &BuildEnv,
    snapshot: &mut ProjectSnapshot,
) -> (Vec<Diagnostic>, Vec<FileImports>) {
    let mut diagnostics = Vec::new();
    let mut found = Vec::new();

    prepare_scripts(
        env,
        snapshot.scripts.values_mut(),
        ChunkRole::Handler,
        &mut found,
        &mut diagnostics,
    )
    .await;
    prepare_scripts(
        env,
        snapshot.tests.values_mut(),
        ChunkRole::Test,
        &mut found,
        &mut diagnostics,
    )
    .await;
    for module in snapshot.modules.values_mut() {
        let path = path_string(&module.path);
        match prepare_one(
            env,
            &module.language_id,
            &module.source,
            &path,
            ChunkRole::Module,
        )
        .await
        {
            Ok(ready) => {
                module.artifact = ready.artifact;
                found.push(FileImports {
                    path,
                    language_id: module.language_id.clone(),
                    imports: ready.imports,
                });
            }
            Err(mut errors) => diagnostics.append(&mut errors),
        }
    }
    (diagnostics, found)
}

/// Each literal relative import, and each name an alias matches, must name
/// a module `snapshot` holds, inside `src/`, in a language the importing
/// file's interpreter claims. Any other name is a built-in's or a library's
/// and is not the build's to resolve, and so is an aliased name that misses
/// when an installed library answers to it, as one would at run time.
///
/// Only meaningful once every file that should be in `snapshot` is: run
/// against a build that has already dropped a file for its own error, a
/// module that is merely broken would be reported as missing.
pub async fn check_imports(
    env: &BuildEnv,
    snapshot: &ProjectSnapshot,
    found: &[FileImports],
    leniency: Leniency,
) -> Vec<Diagnostic> {
    let libraries: BTreeSet<String> = env
        .plugins
        .list_by_type(PluginType::Library)
        .await
        .iter()
        .filter_map(|plugin| plugin.namespace().map(str::to_string))
        .collect();
    let mut out = Vec::new();
    for file in found {
        let local: Vec<&ImportRef> = file
            .imports
            .iter()
            .filter(|i| is_local(snapshot, &file.language_id, &i.specifier))
            .collect();
        if local.is_empty() {
            continue;
        }
        let extensions: Vec<String> = env
            .plugins
            .get_interpreter_by_language(&file.language_id)
            .await
            .map(|p| p.extensions().into_iter().map(str::to_string).collect())
            .unwrap_or_default();
        for import in local {
            match resolve_module(
                snapshot,
                &import.specifier,
                &file.path,
                &extensions,
                &file.language_id,
            ) {
                Ok(_) => {}
                Err(ModuleError::NotFound(_))
                    if !is_relative(&import.specifier) && libraries.contains(&import.specifier) => {
                }
                Err(ModuleError::NotRelative { .. }) => {}
                Err(e) if is_relative(&import.specifier) => out.push(
                    Diagnostic::error(file.path.as_str(), e.to_string()).at_line(Some(import.line)),
                ),
                Err(e) => {
                    let message = if catch_all(snapshot, &import.specifier) {
                        format!(
                            "{e}; no installed library is named '{}' either",
                            import.specifier
                        )
                    } else {
                        e.to_string()
                    };
                    let diagnostic = match leniency {
                        Leniency::Strict => Diagnostic::error(file.path.as_str(), message),
                        Leniency::Lenient => Diagnostic::warning(file.path.as_str(), message),
                    };
                    out.push(diagnostic.at_line(Some(import.line)));
                }
            }
        }
    }
    out
}

/// Whether the alias `specifier` matches begins with its wildcard, so it
/// takes library names too.
fn catch_all(snapshot: &ProjectSnapshot, specifier: &str) -> bool {
    snapshot
        .aliases
        .as_ref()
        .and_then(|aliases| aliases.expand(specifier))
        .and_then(|expansion| expansion.pattern)
        .is_some_and(|pattern| pattern.starts_with('*'))
}

/// Whether the build checks `specifier`: a relative path, or a name one of
/// the project's aliases maps for this language. A built-in's name never
/// reaches the aliases at run time, so it is not checked against them.
fn is_local(snapshot: &ProjectSnapshot, language: &str, specifier: &str) -> bool {
    is_relative(specifier)
        || (Aliases::applies_to(language)
            && !specifier.starts_with(BUILTIN_PREFIX)
            && snapshot
                .aliases
                .as_ref()
                .and_then(|aliases| aliases.expand(specifier))
                .is_some())
}

/// Build the project at `root` and serve it: the one path every build that
/// installs goes through, whether at boot, from the interpreter watcher or
/// from a dev-mode save. `build_and_install` holds the one install lock
/// across the build and the install, so two rebuilds never interleave.
/// Answers what it installed so each caller reports the outcome its own
/// way. A failed build installs nothing and the previous snapshot keeps
/// serving: its artifacts may now belong to an interpreter build that is
/// gone, and the stamp check at run time is what makes serving it safe.
pub async fn rebuild(state: &AppState, root: &Path) -> Result<Installed, Vec<Diagnostic>> {
    crate::project::boot::build_and_install(state, root).await
}

/// `rebuild` for a dev save: a script beside a declared network lexicon
/// that doesn't build fails the build instead of running as a module.
pub async fn rebuild_strict(state: &AppState, root: &Path) -> Result<Installed, Vec<Diagnostic>> {
    crate::project::boot::build_and_install_with(
        state,
        root,
        crate::project::lexicons::Leniency::Strict,
    )
    .await
}

/// Rebuild the served project whenever an interpreter registers or leaves.
/// The changes arrive on a `watch`, which keeps only the latest, and this
/// task rebuilds one at a time, so a burst of changes during a rebuild
/// collapses into a single further rebuild rather than overlapping ones.
/// Serve mode only: dev mode feeds the same changes into its watch loop,
/// which prints each build, and running both would build every change twice.
pub fn spawn_rebuild_on_interpreter_change(state: AppState) -> tokio::task::JoinHandle<()> {
    let mut changes = state.plugin_registry.interpreter_changes();
    changes.mark_unchanged();
    tokio::spawn(async move {
        while changes.changed().await.is_ok() {
            let Some(root) = state.project.load().root.clone() else {
                continue;
            };
            match rebuild(&state, &root).await {
                Ok(installed) => tracing::info!(
                    root = %root.display(),
                    generation = installed.generation,
                    "project rebuilt for an interpreter change"
                ),
                Err(diagnostics) => {
                    for d in &diagnostics {
                        tracing::warn!("{d}");
                    }
                    tracing::warn!(
                        "the project could not be rebuilt for an interpreter change; the previous build is still being served, from source where its artifacts no longer match"
                    );
                }
            }
        }
    })
}
