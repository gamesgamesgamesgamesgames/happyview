//! `HAPPYVIEW_DEFAULT_TEMPLATES`: templates an operator wants a new instance
//! to start with, installed on the first boot that lists them, after
//! `HAPPYVIEW_DEFAULT_PLUGINS`.
//!
//! Each source is applied once, ever, and recorded under [`APPLIED_KEY`], so
//! a template the owner removes stays removed. A source is recorded only
//! once its template is installed and its variables' defaults are stored;
//! one that fails is not recorded, so the next boot tries it again. A
//! template already installed under the same id is left alone, apart from
//! storing any of its variables' defaults still unset, and recorded.
//!
//! Naming a source is the operator's consent to the template. It is consent
//! to a plugin the template installs only when `HAPPYVIEW_DEFAULT_PLUGINS`
//! names that plugin by a registry reference to the same publisher and
//! project. A template that would install any other plugin is not installed,
//! and is tried again on the next boot. The template's own defaults stand:
//! its backfills, its variables' default values, and no conflict
//! resolutions, so a template that conflicts with the project is not
//! installed. Required variables with no default are left for the owner to
//! set.

use std::time::Duration;

use crate::AppState;
use crate::admin::settings::{put_setting, try_get_setting};
use crate::plugin::reference::RegistryRef;

use super::default_plugins::project_of;
use super::templates::{InstallOutcome, InstallRequest, Installer, Origin, install_as};

/// The `instance_settings` key holding the sources already applied, as a
/// JSON list of strings.
pub const APPLIED_KEY: &str = "default_templates.applied";

/// How long one source may take, its plugins included, before it is given
/// up on until the next boot.
const PER_SOURCE_TIMEOUT: Duration = Duration::from_secs(300);

/// Install each configured source not yet applied, recording each one that
/// installs or whose template is already installed. Failures are logged and
/// leave the source to the next boot; nothing here returns an error.
pub async fn apply(state: &AppState) {
    let sources = &state.config.default_templates;
    if sources.is_empty() {
        return;
    }
    if let Some(root) = &state.config.project_root {
        tracing::warn!(project = %root.display(), "the project is served from a directory, so HAPPYVIEW_DEFAULT_TEMPLATES installs nothing");
        return;
    }
    let mut applied: Vec<String> = match try_get_setting(&state.db, APPLIED_KEY, state.db_backend)
        .await
    {
        Ok(None) => Vec::new(),
        Ok(Some(value)) => match serde_json::from_str(&value) {
            Ok(applied) => applied,
            // Guessing would reinstall templates the owner removed.
            Err(e) => {
                tracing::warn!(key = APPLIED_KEY, error = %e, "the applied default templates are unreadable; installing none");
                return;
            }
        },
        Err(e) => {
            tracing::warn!(key = APPLIED_KEY, error = %e, "could not read the applied default templates; installing none");
            return;
        }
    };

    let consented = consented_plugins(state).await;
    let none = Default::default();
    let no_variables = Default::default();
    let no_backfill = Default::default();
    let no_resolutions = Default::default();
    for source in sources {
        if applied.contains(source) {
            continue;
        }
        let project = match RegistryRef::parse(source) {
            None => None,
            Some(Ok(reference)) => match project_of(&reference).await {
                Ok(project) => Some(project),
                Err(e) => {
                    tracing::warn!(source = %source, error = %e, "a default template's publisher did not resolve; retrying on the next boot");
                    continue;
                }
            },
            Some(Err(e)) => {
                tracing::warn!(source = %source, error = %e, "a default template is not a URL or a registry reference; skipping it");
                continue;
            }
        };
        let origin = match &project {
            Some(project) => Origin::Registry(project),
            None => Origin::Url {
                url: source,
                sha256: None,
            },
        };
        let request = InstallRequest {
            origin,
            preview_digest: None,
            plugins: &none,
            variables: &no_variables,
            backfill: &no_backfill,
            resolutions: &no_resolutions,
            accept_breaking: false,
            if_absent: true,
        };
        let attempt = tokio::time::timeout(
            PER_SOURCE_TIMEOUT,
            install_as(
                state,
                Installer::Operator {
                    plugins: &consented,
                },
                request,
            ),
        )
        .await;
        match attempt {
            Ok(Ok(InstallOutcome::Installed(response))) => {
                let unset = response["unset_variables"]
                    .as_array()
                    .is_some_and(|u| !u.is_empty());
                if unset {
                    tracing::warn!(source = %source, template = %response["id"], variables = %response["unset_variables"], "a default template installed, but some of its variables' defaults were not stored; finishing it on the next boot");
                    continue;
                }
                tracing::info!(source = %source, template = %response["id"], "installed a default template");
            }
            Ok(Ok(InstallOutcome::AlreadyInstalled(id))) => {
                tracing::info!(source = %source, template = %id, "a default template is already installed; marking it applied");
            }
            Ok(Err(e)) => {
                tracing::warn!(source = %source, error = %e, "a default template did not install; retrying on the next boot");
                continue;
            }
            Err(_) => {
                tracing::warn!(source = %source, timeout_secs = PER_SOURCE_TIMEOUT.as_secs(), "a default template timed out; retrying on the next boot");
                continue;
            }
        }
        applied.push(source.clone());
        let value = serde_json::to_string(&applied).expect("a list of strings serializes");
        if let Err(e) = put_setting(&state.db, APPLIED_KEY, &value, state.db_backend).await {
            // The template is installed, so the next boot finds it and marks
            // it applied then.
            tracing::warn!(source = %source, error = %e, "a default template installed but was not recorded as applied");
        }
    }
}

/// The `(did, name)` of each plugin `HAPPYVIEW_DEFAULT_PLUGINS` names by a
/// registry reference, whose publisher resolves.
async fn consented_plugins(state: &AppState) -> Vec<(String, String)> {
    let mut out = Vec::new();
    for source in &state.config.default_plugins {
        let Some(Ok(reference)) = RegistryRef::parse(source) else {
            continue;
        };
        match project_of(&reference).await {
            Ok(project) => out.push((project.did, project.name)),
            Err(e) => {
                tracing::warn!(source = %source, error = %e, "a default plugin's publisher did not resolve, so default templates may not install it");
            }
        }
    }
    out
}
