use sqlx::AnyPool;

use crate::admin::settings::get_setting;
use crate::db::DatabaseBackend;

pub struct FeatureFlag;

impl FeatureFlag {
    pub const SPACES_ENABLED: &str = "feature.spaces_enabled";
    /// Opt-in, separate from `SPACES_ENABLED`: moving a user's data to their
    /// PDS is a bigger step than serving spaces, so operators enable it
    /// explicitly.
    pub const SPACES_PDS_MIGRATION: &str = "feature.spaces_pds_migration";
    /// Off unless an operator turns it on: reading private space contents
    /// should be a decision someone made, not something an upgrade brings.
    pub const SPACE_INSPECTOR: &str = "feature.space_inspector_enabled";
}

pub async fn is_enabled(pool: &AnyPool, key: &str, backend: DatabaseBackend) -> bool {
    get_setting(pool, key, backend)
        .await
        .map(|v| v.trim().eq_ignore_ascii_case("true"))
        .unwrap_or(false)
}

/// Every flag an operator can turn on or off, as (key, name, description).
/// The admin API lists these, and changes only these.
const FLAGS: &[(&str, &str, &str)] = &[
    (
        FeatureFlag::SPACES_ENABLED,
        "atproto spaces",
        "Permissioned data in spaces, with membership and invites.",
    ),
    (
        FeatureFlag::SPACES_PDS_MIGRATION,
        "Move spaces to PDSes",
        "When an app's session for a user is registered or used, move the user's space data to their PDS if it can host spaces.",
    ),
    (
        FeatureFlag::SPACE_INSPECTOR,
        "Space inspector",
        "Let admins open private space contents under a time-limited, audited grant.",
    ),
];

/// Whether `key` names a flag an operator can change.
pub fn is_known(key: &str) -> bool {
    FLAGS.iter().any(|(known, _, _)| *known == key)
}

#[derive(serde::Serialize)]
pub struct FeatureFlagStatus {
    pub key: String,
    pub name: String,
    pub description: String,
    pub enabled: bool,
    /// The hosting platform fixes this flag, so it can't be changed here.
    pub locked: bool,
}

/// The status of one flag, or `None` for a key that isn't one.
pub async fn flag_status(
    pool: &AnyPool,
    backend: DatabaseBackend,
    key: &str,
) -> Option<FeatureFlagStatus> {
    let (key, name, description) = FLAGS.iter().find(|(known, _, _)| *known == key)?;
    Some(FeatureFlagStatus {
        key: key.to_string(),
        name: name.to_string(),
        description: description.to_string(),
        enabled: is_enabled(pool, key, backend).await,
        locked: crate::admin::settings::platform_locked(key),
    })
}

pub async fn list_flags(pool: &AnyPool, backend: DatabaseBackend) -> Vec<FeatureFlagStatus> {
    let mut result = Vec::new();
    for (key, _, _) in FLAGS {
        if let Some(status) = flag_status(pool, backend, key).await {
            result.push(status);
        }
    }
    result
}
