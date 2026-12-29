//! Lexicons a plugin declares in `network_lexicons` instead of shipping:
//! HappyView fetches each from its authority when the plugin installs, and
//! the row follows the authority from then on. A `cid` pins what the
//! authority must publish at install. A plugin may also ship a copy of one it
//! declares, for HappyView versions without the field; here that copy is
//! only a fallback for an authority that can't be reached.

use serde::Serialize;
use serde_json::Value;

use crate::AppState;
use crate::catalog::{LexiconHolder, LexiconWrite, PluginOrigin};
use crate::error::AppError;
use crate::lexicon::compat::{self, Change, LexiconMatch};
use crate::plugin::claims;
use crate::plugin::{LoadedPlugin, NetworkLexicon, PluginManifest};

/// A declared lexicon as its authority publishes it now.
#[derive(Debug, Clone)]
pub struct Resolved {
    pub nsid: String,
    pub authority_did: String,
    pub lexicon: Value,
    pub cid: String,
}

/// One declaration and what resolving it found.
#[derive(Debug)]
pub struct Resolution {
    pub declared: NetworkLexicon,
    pub found: Result<Resolved, String>,
}

/// Fetches `nsid` from its authority and computes its record's CID.
pub async fn resolve(state: &AppState, nsid: &str) -> Result<Resolved, String> {
    let authority = state
        .lexicon_authorities
        .lookup(&state.http, &state.config.plc_url, nsid)
        .await
        .map_err(|e| AppError::from(e).to_string())?;
    let lexicon = crate::resolve::fetch_lexicon_from_pds(&state.http, &authority, nsid)
        .await
        .map_err(|e| e.to_string())?;
    let authority_did = authority.did;
    let cid = crate::cid_verify::compute_record_cid(&lexicon)
        .ok_or_else(|| format!("the record for '{nsid}' can't be encoded to compute its CID"))?
        .to_string();
    Ok(Resolved {
        nsid: nsid.to_string(),
        authority_did,
        lexicon,
        cid,
    })
}

/// Each lexicon `manifest` declares, resolved.
pub async fn resolve_all(state: &AppState, manifest: Option<&PluginManifest>) -> Vec<Resolution> {
    let mut out = Vec::new();
    for declared in manifest.into_iter().flat_map(|m| &m.network_lexicons) {
        out.push(Resolution {
            found: resolve(state, &declared.nsid).await,
            declared: declared.clone(),
        });
    }
    out
}

fn bundled<'a>(manifest: Option<&'a PluginManifest>, nsid: &str) -> Option<&'a Value> {
    manifest?
        .lexicons
        .iter()
        .find(|l| l.get("id").and_then(Value::as_str) == Some(nsid))
}

/// A declared lexicon as the install preview shows it.
#[derive(Debug, Clone, Serialize)]
pub struct DeclaredLexicon {
    pub nsid: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub authority_did: Option<String>,
    /// The CID of the authority's record now.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cid: Option<String>,
    /// The CID the plugin pins.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pinned: Option<String>,
    /// Whether the plugin ships a fallback copy.
    pub bundled: bool,
    /// Who holds the lexicon here, if anyone does.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub held_by: Option<LexiconHolder>,
    /// How the authority's copy relates to the one here.
    #[serde(rename = "match", skip_serializing_if = "Option::is_none")]
    pub matches: Option<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub changes: Vec<Change>,
    /// Why the lexicon can't be resolved, or why the install would be
    /// refused for it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub problem: Option<String>,
    /// What installing leaves as it is, for a lexicon already tracked here.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
}

/// What the preview shows for each of `plugin`'s declarations.
pub async fn previewed(
    state: &AppState,
    plugin: &LoadedPlugin,
    resolutions: &[Resolution],
) -> Vec<DeclaredLexicon> {
    let mut out = Vec::new();
    for r in resolutions {
        let nsid = r.declared.nsid.as_str();
        let held_by = state.lexicons.holder(nsid);
        let (matches, changes) = match (&r.found, state.lexicons.held_document(nsid)) {
            (Ok(found), Some(here)) => match compat::compare(&here, &found.lexicon) {
                LexiconMatch::Compatible(c) => (
                    serde_json::to_value(c)
                        .ok()
                        .and_then(|v| v.as_str().map(String::from)),
                    Vec::new(),
                ),
                LexiconMatch::Incompatible(changes) => (Some("incompatible".into()), changes),
            },
            _ => (None, Vec::new()),
        };
        let step = checked_step(state, plugin, r).await;
        let note = match &step {
            Ok(Step::Leave) => left_note(state, r).await,
            _ => None,
        };
        out.push(DeclaredLexicon {
            nsid: nsid.to_string(),
            authority_did: r.found.as_ref().ok().map(|f| f.authority_did.clone()),
            cid: r.found.as_ref().ok().map(|f| f.cid.clone()),
            pinned: r.declared.cid.clone(),
            bundled: bundled(plugin.manifest.as_ref(), nsid).is_some(),
            held_by,
            matches,
            changes,
            problem: step.err().map(|e| e.to_string()),
            note,
        });
    }
    out
}

/// What the preview says about a network row installing leaves as it is:
/// a copy that isn't the pinned one, or a change waiting for the operator.
async fn left_note(state: &AppState, r: &Resolution) -> Option<String> {
    let nsid = r.declared.nsid.as_str();
    let mut notes = Vec::new();
    if let (Some(pinned), Some(here)) = (&r.declared.cid, state.lexicons.held_document(nsid))
        && crate::cid_verify::compute_record_cid(&here)
            .map(|c| c.to_string())
            .as_ref()
            != Some(pinned)
    {
        notes.push("the copy tracked here isn't the pinned one".to_string());
    }
    if let Ok(Some(_)) = state
        .lexicons
        .pending_network(&state.db, state.db_backend, nsid)
        .await
    {
        notes.push("a change to it waits for the operator".to_string());
    }
    (!notes.is_empty()).then(|| format!("already tracked here: {}", notes.join("; ")))
}

/// What installing does with a declaration that may go ahead.
#[derive(Debug)]
enum Step {
    /// Track the authority's copy as a network lexicon.
    Track(Resolved),
    /// Take over a plugin's row, this plugin's or another's, with the
    /// authority's copy.
    TrackOverPlugin { found: Resolved, from: String },
    /// Leave what is here: a network row already, or the operator's own.
    Leave,
    /// Install the shipped copy, as a version without the field would.
    Fallback,
}

fn step_for(state: &AppState, plugin: &LoadedPlugin, r: &Resolution) -> Result<Step, String> {
    let nsid = r.declared.nsid.as_str();
    let fallback = bundled(plugin.manifest.as_ref(), nsid);
    let found = match (&r.found, fallback) {
        (Ok(found), _) => found,
        (Err(_), Some(_)) => return Ok(Step::Fallback),
        (Err(e), None) => {
            return Err(format!(
                "'{nsid}' can't be fetched from its authority ({e}), and the plugin ships no copy of it"
            ));
        }
    };
    if let Some(pinned) = &r.declared.cid
        && *pinned != found.cid
    {
        return Err(format!(
            "'{nsid}' is pinned to {pinned}, but its authority publishes {}",
            found.cid
        ));
    }
    if let Some(copy) = fallback
        && !claims::uses(&found.lexicon, copy, true)
    {
        return Err(format!(
            "the plugin's own copy of '{nsid}' can't use the one its authority publishes"
        ));
    }
    let scripted = plugin.record_scripts().iter().any(|e| e == nsid);
    if scripted
        && fallback.is_none()
        && found.lexicon["defs"]["main"]["type"].as_str() != Some("record")
    {
        return Err(format!(
            "'{nsid}' is in record_scripts, but its authority publishes it as something other than a record"
        ));
    }
    Ok(match state.lexicons.holder(nsid) {
        None => Step::Track(found.clone()),
        Some(LexiconHolder::Plugin { id }) => Step::TrackOverPlugin {
            found: found.clone(),
            from: id,
        },
        Some(_) => Step::Leave,
    })
}

/// [`step_for`], refusing to take over another plugin's row unless every
/// plugin relying on it can use the authority's copy.
async fn checked_step(
    state: &AppState,
    plugin: &LoadedPlugin,
    r: &Resolution,
) -> Result<Step, AppError> {
    let step = step_for(state, plugin, r).map_err(AppError::BadRequest)?;
    if let Step::TrackOverPlugin { found, .. } = &step {
        let origin = plugin.origin();
        let others: Vec<claims::Claim> = claims::claims(state, &found.nsid)
            .await?
            .into_iter()
            .filter(|c| c.origin.plugin_id != origin.plugin_id)
            .collect();
        let current = state.lexicons.held_document(&found.nsid);
        claims::refuse(
            &found.nsid,
            claims::broken_by(
                &others,
                current.as_ref().map(|c| (c, false)),
                &found.lexicon,
                true,
            ),
        )?;
    }
    Ok(step)
}

/// The declarations of `plugin` that installing it may act on, or the
/// refusal for the first that can't.
pub struct Plan {
    plugin_id: String,
    steps: Vec<Step>,
}

/// Checks each of `plugin`'s declarations before it installs: an authority
/// that can't be reached needs a shipped copy, a pin must match, a shipped
/// copy must be one the authority's copy can serve, and another plugin's row
/// may be taken over only when every plugin relying on it can use the
/// authority's copy.
pub async fn plan(
    state: &AppState,
    plugin: &LoadedPlugin,
    resolutions: &[Resolution],
) -> Result<Plan, AppError> {
    let mut steps = Vec::new();
    for r in resolutions {
        steps.push(checked_step(state, plugin, r).await?);
    }
    Ok(Plan {
        plugin_id: plugin.info.id.clone(),
        steps,
    })
}

/// What [`apply`] did: the ids it tracked, and those it left because their
/// row changed after the plan.
#[derive(Debug, Default, Serialize)]
pub struct Applied {
    pub tracked: Vec<String>,
    pub left: Vec<String>,
}

impl Applied {
    pub fn is_empty(&self) -> bool {
        self.tracked.is_empty() && self.left.is_empty()
    }
}

/// Tracks what `plan` allowed, after the plugin is installed and before its
/// shipped lexicons are stored.
pub async fn apply(state: &AppState, plan: Plan) -> Result<Applied, AppError> {
    let mut applied = Applied::default();
    for step in plan.steps {
        let (found, written) = match step {
            Step::Track(found) => {
                let written = track(state, &found, None, &plan.plugin_id).await?;
                (found, written)
            }
            Step::TrackOverPlugin { found, from } => {
                let written = track(state, &found, Some(&from), &plan.plugin_id).await?;
                (found, written)
            }
            Step::Leave | Step::Fallback => continue,
        };
        match written {
            true => applied.tracked.push(found.nsid),
            false => applied.left.push(found.nsid),
        }
    }
    Ok(applied)
}

/// Writes `found` as a network row for `plugin_id`'s declaration: a new row,
/// or over `from`'s row while it still is `from`'s. Whether it wrote.
async fn track(
    state: &AppState,
    found: &Resolved,
    from: Option<&str>,
    plugin_id: &str,
) -> Result<bool, AppError> {
    let write = LexiconWrite {
        lexicon_json: found.lexicon.clone(),
        backfill: false,
        token_cost: None,
        authority_did: Some(found.authority_did.clone()),
        indexed: true,
        rate_limited: true,
    };
    let (db, backend) = (&state.db, state.db_backend);
    let written = match from {
        None => {
            state
                .lexicons
                .track_network(db, backend, &found.nsid, write, plugin_id)
                .await?
        }
        Some(from) => {
            let declared_by = (from == plugin_id).then_some(plugin_id);
            state
                .lexicons
                .put_network_over_plugin(db, backend, &found.nsid, write, from, declared_by)
                .await?
        }
    };
    Ok(written.is_some())
}

/// Whether `plugin` declares `id`.
pub fn declares(plugin: &LoadedPlugin, id: &str) -> bool {
    plugin
        .manifest
        .as_ref()
        .is_some_and(|m| m.network_lexicons.iter().any(|n| n.nsid == id))
}

/// Moves each declared lexicon still held by its plugin's shipped copy, one
/// installed while its authority couldn't be reached, to the authority's
/// copy, when it matches the plugin's pin, the shipped copy can use it, and
/// so can every other plugin relying on it. One that can't stays as it is.
pub async fn upgrade_fallbacks(state: &AppState) {
    for plugin in state.plugin_registry.list().await {
        let origin: PluginOrigin = plugin.origin();
        for declared in plugin.manifest.iter().flat_map(|m| &m.network_lexicons) {
            let nsid = declared.nsid.as_str();
            if !holds_own_fallback(state, nsid, &origin) {
                continue;
            }
            let found = match resolve(state, nsid).await {
                Ok(found) => found,
                Err(e) => {
                    tracing::info!(plugin = %origin.plugin_id, nsid, "declared network lexicon still can't be fetched: {e}");
                    continue;
                }
            };
            if let Some(pinned) = declared.cid.as_ref().filter(|p| **p != found.cid) {
                tracing::warn!(
                    plugin = %origin.plugin_id,
                    nsid,
                    pinned = %pinned,
                    published = %found.cid,
                    "the authority's copy of a declared network lexicon isn't the pinned one; the shipped copy stays"
                );
                continue;
            }
            let _changes = state.plugin_registry.lock_changes().await;
            if !holds_own_fallback(state, nsid, &origin)
                || !still_pinned_to(state, &origin, nsid, &found.cid).await
            {
                continue;
            }
            let claims = match claims::claims(state, nsid).await {
                Ok(claims) => claims,
                Err(e) => {
                    tracing::warn!(nsid, "failed to read plugin claims: {e}");
                    continue;
                }
            };
            let current = state.lexicons.held_document(nsid);
            let broken = claims::broken_by(
                &claims,
                current.as_ref().map(|c| (c, false)),
                &found.lexicon,
                true,
            );
            if !broken.is_empty() {
                tracing::warn!(
                    plugin = %origin.plugin_id,
                    nsid,
                    "the authority's copy of a declared network lexicon isn't one installed plugins can use; the shipped copy stays"
                );
                continue;
            }
            match track(state, &found, Some(&origin.plugin_id), &origin.plugin_id).await {
                Ok(true) => {
                    tracing::info!(plugin = %origin.plugin_id, nsid, "declared network lexicon now follows its authority")
                }
                Ok(false) => {}
                Err(e) => {
                    tracing::warn!(plugin = %origin.plugin_id, nsid, "failed to track a declared network lexicon: {e}")
                }
            }
        }
    }
}

/// Whether the plugin installed as `origin` still declares `nsid`, pinned
/// to `cid` or to nothing.
async fn still_pinned_to(state: &AppState, origin: &PluginOrigin, nsid: &str, cid: &str) -> bool {
    let Some(plugin) = state.plugin_registry.get(&origin.plugin_id).await else {
        return false;
    };
    plugin.origin() == *origin
        && plugin
            .manifest
            .iter()
            .flat_map(|m| &m.network_lexicons)
            .find(|d| d.nsid == nsid)
            .is_some_and(|d| d.cid.as_deref().is_none_or(|pinned| pinned == cid))
}

fn holds_own_fallback(state: &AppState, nsid: &str, origin: &PluginOrigin) -> bool {
    matches!(state.lexicons.holder(nsid), Some(LexiconHolder::Plugin { id }) if id == origin.plugin_id)
}
