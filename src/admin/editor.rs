//! `GET /admin/editor/declarations`: the editor declarations `happyview types`
//! writes for a project, rendered for the whole instance, so the dashboard's
//! script editor completes from the same files an editor reads, with the
//! import aliases the served project resolves through.

use std::collections::HashMap;
use std::sync::{Arc, LazyLock, Mutex};

use axum::Json;
use axum::extract::{Query, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use happyview_plugin_sdk::declarations::DeclarationFile;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use super::auth::UserAuth;
use super::permissions::Permission;
use crate::AppState;
use crate::error::AppError;
use crate::plugin::PluginType;
use crate::plugin::prepared::ArtifactStamp;
use crate::project::ProjectSnapshot;
use crate::project::aliases::Aliases;
use crate::project::declarations::command::describe;

#[derive(Deserialize)]
pub(super) struct DeclarationsQuery {
    language: String,
}

#[derive(Serialize, Clone)]
pub(super) struct DeclarationsResponse {
    language_id: String,
    files: Vec<DeclarationFile>,
    notes: Vec<String>,
}

#[derive(Serialize)]
struct Answer<'a> {
    #[serde(flatten)]
    declarations: &'a DeclarationsResponse,
    /// `None` when no project is served, or its aliases don't apply to the
    /// language.
    paths: Option<EditorPaths>,
}

/// The served project's aliases as an editor configures them: after
/// `extends`, with only the targets an import can use. `base_url` and every
/// target are relative to the project root; targets are root-relative,
/// independent of `base_url`, so an editor that applies `base_url` rebases
/// them onto it.
#[derive(Serialize, PartialEq, Eq, Debug)]
struct EditorPaths {
    base_url: Option<String>,
    #[serde(serialize_with = "in_order")]
    paths: Vec<(String, Vec<String>)>,
    /// `None` when the paths are the default.
    source: Option<String>,
}

fn in_order<S: serde::Serializer>(
    paths: &[(String, Vec<String>)],
    serializer: S,
) -> Result<S::Ok, S::Error> {
    serializer.collect_map(paths.iter().map(|(pattern, targets)| (pattern, targets)))
}

fn editor_paths(snapshot: &ProjectSnapshot, language: &str) -> Option<EditorPaths> {
    snapshot.root.as_ref()?;
    let aliases = snapshot
        .aliases
        .as_ref()
        .filter(|_| Aliases::applies_to(language))?;
    Some(EditorPaths {
        base_url: aliases
            .base_url()
            .map(|dir| if dir.is_empty() { "." } else { dir }.to_string()),
        paths: aliases
            .usable_paths()
            .map(|(pattern, targets)| {
                (
                    pattern.to_string(),
                    targets.into_iter().map(str::to_string).collect(),
                )
            })
            .collect(),
        source: aliases.config.clone().filter(|_| !aliases.default_paths),
    })
}

/// A rendering and the key it was rendered for.
type Rendered = (String, Arc<DeclarationsResponse>);

/// The last rendering per language. One entry per installed language, so it
/// needs no other bound.
static RENDERED: LazyLock<Mutex<HashMap<String, Rendered>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

pub(super) async fn declarations(
    State(state): State<AppState>,
    auth: UserAuth,
    headers: HeaderMap,
    Query(query): Query<DeclarationsQuery>,
) -> Result<Response, AppError> {
    auth.require(Permission::ScriptsRead).await?;

    let interpreter = state
        .plugin_registry
        .list_by_type(PluginType::Interpreter)
        .await
        .into_iter()
        .find(|p| p.language_id() == Some(query.language.as_str()))
        .ok_or_else(|| {
            AppError::NotFound(format!(
                "no interpreter for the language '{}'",
                query.language
            ))
        })?;

    let executor = state.plugin_executor();
    let lexicons = state.lexicons.all();
    let mut notes = Vec::new();
    let input = describe(
        &state.plugin_registry,
        &executor,
        lexicons.iter().map(|l| &l.raw),
        &mut notes,
    )
    .await;
    let input_sha256 = hex::encode(Sha256::digest(
        serde_json::to_vec(&input).unwrap_or_default(),
    ));
    let key = format!(
        "{}-{}",
        ArtifactStamp::of(&interpreter).version,
        &input_sha256[..16]
    );
    let paths = editor_paths(&state.project.load(), &query.language);
    let paths_sha256 = hex::encode(Sha256::digest(format!("{paths:?}")));
    let etag = format!("\"{key}-{}\"", &paths_sha256[..16]);

    let cached = RENDERED
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get(&query.language)
        .filter(|(k, _)| *k == key)
        .map(|(_, r)| r.clone());
    if cached.is_some()
        && headers
            .get(header::IF_NONE_MATCH)
            .is_some_and(|v| v.as_bytes() == etag.as_bytes())
    {
        return Ok(with_etag(StatusCode::NOT_MODIFIED.into_response(), &etag));
    }
    let response = match cached {
        Some(response) => response,
        None => {
            let files = match executor.declarations_for(&interpreter, &input).await {
                Ok(Some(declarations)) => declarations.files,
                Ok(None) => {
                    notes.push(format!(
                        "{} needs happyview-plugin-sdk 0.4.0 or later for types",
                        interpreter.info.id
                    ));
                    Vec::new()
                }
                Err(e) => {
                    return Err(AppError::BadGateway(format!(
                        "{} could not render declarations: {e}",
                        interpreter.info.id
                    )));
                }
            };
            let response = Arc::new(DeclarationsResponse {
                language_id: query.language.clone(),
                files,
                notes,
            });
            RENDERED
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .insert(query.language.clone(), (key, response.clone()));
            response
        }
    };
    Ok(with_etag(
        Json(Answer {
            declarations: response.as_ref(),
            paths,
        })
        .into_response(),
        &etag,
    ))
}

fn with_etag(mut response: Response, etag: &str) -> Response {
    if let Ok(value) = HeaderValue::from_str(etag) {
        response.headers_mut().insert(header::ETAG, value);
    }
    response
}

#[cfg(test)]
mod tests {
    use super::*;

    fn served(files: &[(&str, &str)]) -> ProjectSnapshot {
        let dir = tempfile::tempdir().unwrap();
        for (path, text) in files {
            std::fs::write(dir.path().join(path), text).unwrap();
        }
        let mut snapshot = ProjectSnapshot::empty();
        snapshot.root = Some(dir.path().to_path_buf());
        snapshot.aliases = crate::project::aliases::load(dir.path()).0;
        snapshot
    }

    #[test]
    fn the_editor_hears_the_resolved_paths_in_order_and_inside_src() {
        let snapshot = served(&[(
            "tsconfig.json",
            r#"{"compilerOptions":{"baseUrl":".","paths":{"~/*":["src/*","lib/*"],"@/*":["./src/*"]}}}"#,
        )]);
        let paths = editor_paths(&snapshot, "typescript").unwrap();
        assert_eq!(
            serde_json::to_string(&paths).unwrap(),
            r#"{"base_url":".","paths":{"~/*":["src/*"],"@/*":["src/*"]},"source":"tsconfig.json"}"#
        );
    }

    #[test]
    fn targets_stay_root_relative_whatever_the_base_url() {
        let snapshot = served(&[(
            "tsconfig.json",
            r#"{"compilerOptions":{"baseUrl":"src","paths":{"@/*":["*"],"~/*":["lib/*"],"out":["../lib/out"]}}}"#,
        )]);
        let paths = editor_paths(&snapshot, "typescript").unwrap();
        assert_eq!(
            serde_json::to_string(&paths).unwrap(),
            r#"{"base_url":"src","paths":{"@/*":["src/*"],"~/*":["src/lib/*"]},"source":"tsconfig.json"}"#
        );
    }

    #[test]
    fn the_default_has_no_source() {
        let paths = editor_paths(&served(&[]), "javascript").unwrap();
        assert_eq!(
            serde_json::to_value(&paths).unwrap(),
            serde_json::json!({"base_url": null, "paths": {"@/*": ["src/*"]}, "source": null})
        );
    }

    #[test]
    fn no_project_or_another_language_has_no_paths() {
        assert_eq!(editor_paths(&served(&[]), "lua"), None);
        assert_eq!(editor_paths(&ProjectSnapshot::empty(), "typescript"), None);
    }
}
