//! Which installed plugins rely on a lexicon: each that ships a copy of it,
//! read from the installed manifests, loaded or not. Nothing is stored, so
//! claims can't drift from what is installed.

use serde_json::Value;

use crate::AppState;
use crate::catalog::{CatalogError, PluginOrigin};
use crate::error::ClaimedBy;
use crate::lexicon::compat::{self, Compatibility, LexiconMatch};

/// One installed plugin's copy of a lexicon.
#[derive(Debug, Clone)]
pub struct Claim {
    pub origin: PluginOrigin,
    pub copy: Value,
}

/// Every installed plugin that ships `id`, in plugin id order.
pub async fn claims(state: &AppState, id: &str) -> Result<Vec<Claim>, CatalogError> {
    let unloaded = state
        .plugin_registry
        .unloaded()
        .await
        .map_err(CatalogError::Invalid)?;
    let loaded = state.plugin_registry.list().await;
    let mut found: Vec<Claim> = loaded
        .iter()
        .map(|p| p.as_ref())
        .chain(unloaded.iter().map(|(_, p)| p))
        .filter_map(|p| {
            let copy = p
                .lexicons()
                .iter()
                .find(|l| l.get("id").and_then(Value::as_str) == Some(id))?;
            Some(Claim {
                origin: p.origin(),
                copy: copy.clone(),
            })
        })
        .collect();
    found.sort_by(|a, b| a.origin.plugin_id.cmp(&b.origin.plugin_id));
    found.dedup_by(|a, b| a.origin.plugin_id == b.origin.plugin_id);
    Ok(found)
}

/// Every installed plugin that declares `id` as a network lexicon, in plugin
/// id order. These follow the lexicon's authority, so they constrain no copy,
/// but they rely on the lexicon staying.
pub async fn declarers(state: &AppState, id: &str) -> Result<Vec<PluginOrigin>, CatalogError> {
    let unloaded = state
        .plugin_registry
        .unloaded()
        .await
        .map_err(CatalogError::Invalid)?;
    let loaded = state.plugin_registry.list().await;
    Ok(declarers_in(
        loaded
            .iter()
            .map(|p| p.as_ref())
            .chain(unloaded.iter().map(|(_, p)| p)),
        id,
    ))
}

/// The plugins among `plugins` that declare the network lexicon `id`.
pub fn declarers_in<'a>(
    plugins: impl IntoIterator<Item = &'a crate::plugin::LoadedPlugin>,
    id: &str,
) -> Vec<PluginOrigin> {
    let mut found: Vec<PluginOrigin> = plugins
        .into_iter()
        .filter(|p| {
            p.manifest
                .as_ref()
                .is_some_and(|m| m.network_lexicons.iter().any(|n| n.nsid == id))
        })
        .map(|p| p.origin())
        .collect();
    found.sort_by(|a, b| a.plugin_id.cmp(&b.plugin_id));
    found.dedup_by(|a, b| a.plugin_id == b.plugin_id);
    found
}

/// `LexiconClaimed` for `id` when plugins declare it.
pub fn refuse_declared(id: &str, declarers: &[PluginOrigin]) -> Result<(), crate::error::AppError> {
    if declarers.is_empty() {
        return Ok(());
    }
    let names = declarers
        .iter()
        .map(|d| format!("'{}'", d.plugin_id))
        .collect::<Vec<_>>()
        .join(", ");
    Err(crate::error::AppError::LexiconClaimed {
        message: format!(
            "the plugins {names} use '{id}' as its authority publishes it; remove or update them first"
        ),
        claims: declarers
            .iter()
            .map(|d| ClaimedBy {
                plugin_id: d.plugin_id.clone(),
                changes: Vec::new(),
            })
            .collect(),
    })
}

/// Whether a plugin's `copy` can use `here`. Against a network copy, one
/// that extends it can't: the publisher hasn't published those additions.
pub fn uses(here: &Value, copy: &Value, network: bool) -> bool {
    match compat::compare(here, copy) {
        LexiconMatch::Compatible(Compatibility::Extends) => !network,
        LexiconMatch::Compatible(_) => true,
        LexiconMatch::Incompatible(_) => false,
    }
}

/// The claims that use `current` and couldn't use `next`, each with what
/// `next` takes away from it.
pub fn broken_by(
    claims: &[Claim],
    current: Option<(&Value, bool)>,
    next: &Value,
    network: bool,
) -> Vec<ClaimedBy> {
    let Some((current, current_network)) = current else {
        return Vec::new();
    };
    claims
        .iter()
        .filter(|c| uses(current, &c.copy, current_network) && !uses(next, &c.copy, network))
        .map(|c| ClaimedBy {
            plugin_id: c.origin.plugin_id.clone(),
            changes: compat::changes(next, &c.copy),
        })
        .collect()
}

/// `LexiconClaimed` for `id` when `broken` is not empty.
pub fn refuse(id: &str, broken: Vec<ClaimedBy>) -> Result<(), crate::error::AppError> {
    if broken.is_empty() {
        return Ok(());
    }
    let names = broken
        .iter()
        .map(|b| format!("'{}'", b.plugin_id))
        .collect::<Vec<_>>()
        .join(", ");
    Err(crate::error::AppError::LexiconClaimed {
        message: format!(
            "the plugins {names} rely on '{id}', and their copies aren't compatible with this change"
        ),
        claims: broken,
    })
}

/// [`claims`], from plugins already in hand: at boot, before the registry
/// loads, those read from their stored rows.
pub fn claims_in<'a>(
    plugins: impl IntoIterator<Item = &'a crate::plugin::LoadedPlugin>,
    id: &str,
) -> Vec<Claim> {
    let mut found: Vec<Claim> = plugins
        .into_iter()
        .filter_map(|p| {
            let copy = p
                .lexicons()
                .iter()
                .find(|l| l.get("id").and_then(Value::as_str) == Some(id))?;
            Some(Claim {
                origin: p.origin(),
                copy: copy.clone(),
            })
        })
        .collect();
    found.sort_by(|a, b| a.origin.plugin_id.cmp(&b.origin.plugin_id));
    found.dedup_by(|a, b| a.origin.plugin_id == b.origin.plugin_id);
    found
}

/// A network change to a lexicon installed plugins rely on, held on its row
/// until the operator accepts or rejects it.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum PendingUpdate {
    /// A new copy. `plugins` are those that couldn't use it.
    Update {
        lexicon: Value,
        plugins: Vec<String>,
    },
    /// The lexicon's authority is now `authority`. The row keeps its
    /// authority and copy until this is accepted. `lexicon` is the new
    /// authority's copy, when it could be fetched. `plugins` rely on it.
    Authority {
        authority: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        authority_changed_from: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        lexicon: Option<Value>,
        plugins: Vec<String>,
    },
    /// The publisher deleted it. `plugins` are those relying on it.
    Delete { plugins: Vec<String> },
}

/// What a network update did.
#[derive(Debug, PartialEq)]
pub enum NetworkUpdate {
    /// Applied: the row's new revision, or `None` when there was no row.
    Applied(Option<i32>),
    Held(PendingUpdate),
    /// Not applied: an authority change waits, and this one would have to
    /// wait too. The authority change stays.
    Deferred,
}

/// The authority change held on `nsid`'s row, if one is.
pub async fn authority_waiting(
    db: &sqlx::AnyPool,
    backend: crate::db::DatabaseBackend,
    nsid: &str,
) -> Result<Option<PendingUpdate>, sqlx::Error> {
    Ok(crate::catalog::lexicon_rows::pending(db, backend, nsid)
        .await?
        .and_then(|p| serde_json::from_value(p).ok())
        .filter(|p| matches!(p, PendingUpdate::Authority { .. })))
}

/// Applies `next` to the network row for `nsid`, unless a plugin relying on
/// the current copy couldn't use it. Then it waits on the row as a pending
/// update.
pub async fn update_network(
    db: &sqlx::AnyPool,
    backend: crate::db::DatabaseBackend,
    lexicons: &crate::catalog::LexiconCatalog,
    nsid: &str,
    next: Value,
    claims: &[Claim],
) -> Result<NetworkUpdate, crate::catalog::NetworkWriteError> {
    let current = lexicons.held_document(nsid);
    let relying: Vec<&Claim> = match &current {
        Some(current) => claims
            .iter()
            .filter(|c| uses(current, &c.copy, true))
            .collect(),
        None => Vec::new(),
    };
    let broken: Vec<String> = relying
        .iter()
        .filter(|c| !uses(&next, &c.copy, true))
        .map(|c| c.origin.plugin_id.clone())
        .collect();
    if broken.is_empty() {
        return Ok(NetworkUpdate::Applied(
            lexicons.refresh_network(db, backend, nsid, next).await?,
        ));
    }
    if authority_waiting(db, backend, nsid).await?.is_some() {
        return Ok(NetworkUpdate::Deferred);
    }
    let pending = PendingUpdate::Update {
        lexicon: next,
        plugins: broken,
    };
    lexicons.hold_network(db, backend, nsid, &pending).await?;
    Ok(NetworkUpdate::Held(pending))
}

/// The plugins relying on the network copy of `nsid` here, when its
/// publisher deletes it.
pub fn relying_on(
    lexicons: &crate::catalog::LexiconCatalog,
    nsid: &str,
    claims: &[Claim],
) -> Vec<String> {
    let Some(current) = lexicons.held_document(nsid) else {
        return Vec::new();
    };
    claims
        .iter()
        .filter(|c| uses(&current, &c.copy, true))
        .map(|c| c.origin.plugin_id.clone())
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `lexicon_rows::refresh_network` tells an authority change by how its
    /// stored JSON starts.
    #[test]
    fn an_authority_change_is_stored_tag_first() {
        let pending = PendingUpdate::Authority {
            authority: "did:plc:new".into(),
            authority_changed_from: Some("did:plc:old".into()),
            lexicon: Some(serde_json::json!({ "lexicon": 1, "id": "com.example.x" })),
            plugins: vec!["p".into()],
        };
        let stored = serde_json::to_string(&pending).unwrap();
        assert!(stored.starts_with(r#"{"kind":"authority""#), "{stored}");
    }
}
