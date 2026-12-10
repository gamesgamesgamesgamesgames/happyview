//! Typed settings a plugin declares in its manifest and an operator sets per
//! instance.
//!
//! A manifest's `settings` names each one: its key, a label, an optional
//! description, a type (`string`, `bool`, `number`, `list` of strings, or
//! `enum` of named options) and an optional default. Values the operator
//! sets live in `happyview_plugin_configs.config` under `settings`, beside
//! the plugin's secrets and allowed hosts, and only what the operator set is
//! stored. A plugin reads the effective values, defaults filled in, through
//! the free `host_settings_get` import.

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::db::{DatabaseBackend, adapt_sql, now_rfc3339};
use crate::error::AppError;

/// The most settings one plugin may declare.
pub const MAX_SETTINGS: usize = 64;
/// The most items a `list` value, or an `enum`'s options, may hold.
pub const MAX_LIST_ITEMS: usize = 1000;
/// The longest string value or list item.
pub const MAX_STRING_LEN: usize = 4096;

/// One setting a plugin declares.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SettingDefinition {
    /// Lowercase letters, digits and underscores, starting with a letter.
    pub key: String,
    /// What the dashboard labels it with.
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(flatten)]
    pub kind: SettingKind,
}

/// A setting's type, and its default when it has one.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "lowercase")]
pub enum SettingKind {
    String {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        default: Option<String>,
    },
    Bool {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        default: Option<bool>,
    },
    Number {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        default: Option<f64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        min: Option<f64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        max: Option<f64>,
    },
    /// A list of strings.
    List {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        default: Option<Vec<String>>,
    },
    /// One of `options`.
    Enum {
        options: Vec<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        default: Option<String>,
    },
}

impl SettingKind {
    /// The default as JSON, or null when the setting has none.
    pub fn default_value(&self) -> Value {
        match self {
            Self::String { default } => default.clone().map_or(Value::Null, Value::String),
            Self::Bool { default } => default.map_or(Value::Null, Value::Bool),
            Self::Number { default, .. } => default
                .and_then(serde_json::Number::from_f64)
                .map_or(Value::Null, Value::Number),
            Self::List { default } => default.clone().map_or(Value::Null, Value::from),
            Self::Enum { default, .. } => default.clone().map_or(Value::Null, Value::String),
        }
    }

    /// Whether `value` is one this setting takes. Null never is: a null in
    /// an update means "back to the default", and is handled before this.
    pub fn check(&self, value: &Value) -> Result<(), String> {
        let short = |s: &str| s.len() <= MAX_STRING_LEN;
        match (self, value) {
            (Self::String { .. }, Value::String(s)) if short(s) => Ok(()),
            (Self::String { .. }, Value::String(_)) => {
                Err(format!("is longer than {MAX_STRING_LEN} bytes"))
            }
            (Self::Bool { .. }, Value::Bool(_)) => Ok(()),
            (Self::Number { min, max, .. }, Value::Number(n)) => {
                let n = n.as_f64().ok_or("is not a finite number")?;
                if let Some(min) = min
                    && n < *min
                {
                    return Err(format!("is below the minimum, {min}"));
                }
                if let Some(max) = max
                    && n > *max
                {
                    return Err(format!("is above the maximum, {max}"));
                }
                Ok(())
            }
            (Self::List { .. }, Value::Array(items)) => {
                if items.len() > MAX_LIST_ITEMS {
                    return Err(format!("has more than {MAX_LIST_ITEMS} items"));
                }
                if items.iter().all(|i| i.as_str().is_some_and(short)) {
                    Ok(())
                } else {
                    Err(format!(
                        "must be a list of strings, each at most {MAX_STRING_LEN} bytes"
                    ))
                }
            }
            (Self::Enum { options, .. }, Value::String(s)) if options.contains(s) => Ok(()),
            (Self::Enum { options, .. }, Value::String(_)) => {
                Err(format!("must be one of {}", options.join(", ")))
            }
            (kind, _) => Err(format!("must be a {}", kind.type_name())),
        }
    }

    fn type_name(&self) -> &'static str {
        match self {
            Self::String { .. } => "string",
            Self::Bool { .. } => "bool",
            Self::Number { .. } => "number",
            Self::List { .. } => "list of strings",
            Self::Enum { .. } => "string",
        }
    }
}

fn valid_key(key: &str) -> bool {
    let mut chars = key.chars();
    chars.next().is_some_and(|c| c.is_ascii_lowercase())
        && chars.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_')
        && key.len() <= 64
}

/// Check a manifest's settings: keys valid and unique, enum options present
/// and unique, and every default one its setting takes.
pub fn validate_definitions(definitions: &[SettingDefinition]) -> Result<(), String> {
    if definitions.len() > MAX_SETTINGS {
        return Err(format!(
            "a plugin may declare at most {MAX_SETTINGS} settings"
        ));
    }
    let mut seen = std::collections::HashSet::new();
    for definition in definitions {
        let key = &definition.key;
        if !valid_key(key) {
            return Err(format!(
                "setting key '{key}' must be lowercase letters, digits and underscores, \
                 start with a letter, and be at most 64 characters"
            ));
        }
        if !seen.insert(key.as_str()) {
            return Err(format!("setting key '{key}' is declared twice"));
        }
        if definition.name.trim().is_empty() {
            return Err(format!("setting '{key}' needs a name"));
        }
        match &definition.kind {
            SettingKind::Enum { options, .. } => {
                if options.is_empty() {
                    return Err(format!("enum setting '{key}' needs at least one option"));
                }
                if options.len() > MAX_LIST_ITEMS {
                    return Err(format!(
                        "enum setting '{key}' has more than {MAX_LIST_ITEMS} options"
                    ));
                }
                let unique: std::collections::HashSet<_> = options.iter().collect();
                if unique.len() != options.len() {
                    return Err(format!("enum setting '{key}' names an option twice"));
                }
            }
            SettingKind::Number {
                min: Some(min),
                max: Some(max),
                ..
            } if min > max => {
                return Err(format!(
                    "number setting '{key}' has a minimum above its maximum"
                ));
            }
            _ => {}
        }
        let default = definition.kind.default_value();
        if !default.is_null() {
            definition
                .kind
                .check(&default)
                .map_err(|e| format!("setting '{key}''s default {e}"))?;
        }
    }
    Ok(())
}

/// Check an operator's update against the declared settings, and answer the
/// values to store: every key the update names but sets to null is dropped,
/// so that setting reads its default again. A key the manifest doesn't
/// declare is refused.
pub fn validate_values(
    definitions: &[SettingDefinition],
    values: &Map<String, Value>,
) -> Result<Map<String, Value>, String> {
    let mut stored = Map::new();
    for (key, value) in values {
        let definition = definitions
            .iter()
            .find(|d| &d.key == key)
            .ok_or_else(|| format!("'{key}' is not a setting this plugin declares"))?;
        if value.is_null() {
            continue;
        }
        definition
            .kind
            .check(value)
            .map_err(|e| format!("'{key}' {e}"))?;
        stored.insert(key.clone(), value.clone());
    }
    Ok(stored)
}

/// The values a plugin reads: what the operator stored for each declared
/// setting, or its default. A stored value for a setting the manifest no
/// longer declares is left out, and one that no longer type-checks (its
/// type changed in an update) reads as the default.
pub fn effective(
    plugin_id: &str,
    definitions: &[SettingDefinition],
    stored: &Map<String, Value>,
) -> Map<String, Value> {
    definitions
        .iter()
        .map(|definition| {
            let value = match stored.get(&definition.key) {
                Some(value) if definition.kind.check(value).is_ok() => value.clone(),
                Some(_) => {
                    tracing::warn!(
                        plugin_id,
                        key = definition.key,
                        "a stored plugin setting no longer matches its type; reading the default"
                    );
                    definition.kind.default_value()
                }
                None => definition.kind.default_value(),
            };
            (definition.key.clone(), value)
        })
        .collect()
}

/// The plugin's stored config row, parsed. No row reads as `{}`.
async fn load_config(
    db: &sqlx::AnyPool,
    backend: DatabaseBackend,
    plugin_id: &str,
) -> Result<Value, AppError> {
    let sql = adapt_sql(
        "SELECT config FROM happyview_plugin_configs WHERE plugin_id = ?",
        backend,
    );
    let row: Option<(String,)> = crate::db::query_as(&sql)
        .bind(plugin_id)
        .fetch_optional(db)
        .await
        .map_err(|e| AppError::Internal(format!("failed to fetch plugin config: {e}")))?;
    match row {
        Some((json,)) => serde_json::from_str(&json)
            .map_err(|e| AppError::Internal(format!("invalid plugin config JSON: {e}"))),
        None => Ok(Value::Object(Map::new())),
    }
}

/// What the operator stored for the plugin's settings. A missing or
/// malformed `settings` field reads as none set.
pub async fn load_stored(
    db: &sqlx::AnyPool,
    backend: DatabaseBackend,
    plugin_id: &str,
) -> Result<Map<String, Value>, AppError> {
    let config = load_config(db, backend, plugin_id).await?;
    Ok(match config.get("settings") {
        Some(Value::Object(map)) => map.clone(),
        Some(_) => {
            tracing::warn!(
                plugin_id,
                "plugin config settings is malformed; reading none set"
            );
            Map::new()
        }
        None => Map::new(),
    })
}

/// Replace the operator's stored settings, keeping the row's other fields
/// (secrets, allowed hosts). `values` must already have passed
/// [`validate_values`].
pub async fn store(
    db: &sqlx::AnyPool,
    backend: DatabaseBackend,
    plugin_id: &str,
    values: Map<String, Value>,
) -> Result<(), AppError> {
    let mut config = load_config(db, backend, plugin_id).await?;
    if !config.is_object() {
        config = Value::Object(Map::new());
    }
    config["settings"] = Value::Object(values);
    let json = serde_json::to_string(&config)
        .map_err(|e| AppError::Internal(format!("failed to serialize plugin config: {e}")))?;
    let sql = adapt_sql(
        "INSERT INTO happyview_plugin_configs (plugin_id, config, updated_at) VALUES (?, ?, ?)
         ON CONFLICT (plugin_id) DO UPDATE SET config = EXCLUDED.config, updated_at = EXCLUDED.updated_at",
        backend,
    );
    crate::db::query(&sql)
        .bind(plugin_id)
        .bind(&json)
        .bind(now_rfc3339())
        .execute(db)
        .await
        .map_err(|e| AppError::Internal(format!("failed to update plugin config: {e}")))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn defs(value: Value) -> Vec<SettingDefinition> {
        serde_json::from_value(value).unwrap()
    }

    fn groups_like() -> Vec<SettingDefinition> {
        defs(json!([
            { "key": "allowed_hosts", "name": "Allowed group hosts", "type": "list", "default": [] },
            { "key": "public_meta_only", "name": "Only public groups", "type": "bool", "default": true },
            { "key": "cache_seconds", "name": "Cache", "type": "number", "min": 0, "max": 300, "default": 30 },
            { "key": "mode", "name": "Mode", "type": "enum", "options": ["allow", "block"] },
            { "key": "label", "name": "Label", "type": "string" },
        ]))
    }

    #[test]
    fn a_manifest_declares_each_type() {
        let definitions = groups_like();
        validate_definitions(&definitions).unwrap();
        assert_eq!(
            serde_json::to_value(&definitions[3]).unwrap(),
            json!({ "key": "mode", "name": "Mode", "type": "enum", "options": ["allow", "block"] })
        );
    }

    #[test]
    fn a_bad_declaration_is_refused_with_its_reason() {
        let cases = [
            (
                json!([{ "key": "Bad", "name": "x", "type": "bool" }]),
                "lowercase",
            ),
            (
                json!([
                    { "key": "a", "name": "x", "type": "bool" },
                    { "key": "a", "name": "y", "type": "bool" },
                ]),
                "twice",
            ),
            (
                json!([{ "key": "a", "name": " ", "type": "bool" }]),
                "needs a name",
            ),
            (
                json!([{ "key": "a", "name": "x", "type": "enum", "options": [] }]),
                "at least one",
            ),
            (
                json!([{ "key": "a", "name": "x", "type": "enum", "options": ["p"], "default": "q" }]),
                "default must be one of",
            ),
            (
                json!([{ "key": "a", "name": "x", "type": "number", "min": 5, "max": 1 }]),
                "minimum above",
            ),
            (
                json!([{ "key": "a", "name": "x", "type": "number", "max": 1, "default": 2 }]),
                "above the maximum",
            ),
        ];
        for (value, reason) in cases {
            let err = validate_definitions(&defs(value.clone())).unwrap_err();
            assert!(err.contains(reason), "{value}: {err}");
        }
        let unknown_type: Result<Vec<SettingDefinition>, _> =
            serde_json::from_value(json!([{ "key": "a", "name": "x", "type": "date" }]));
        assert!(unknown_type.is_err());
    }

    #[test]
    fn an_update_is_checked_and_a_null_resets_to_the_default() {
        let definitions = groups_like();
        let stored = validate_values(
            &definitions,
            json!({ "allowed_hosts": ["groups.example"], "mode": "block", "label": null })
                .as_object()
                .unwrap(),
        )
        .unwrap();
        assert_eq!(
            Value::Object(stored.clone()),
            json!({ "allowed_hosts": ["groups.example"], "mode": "block" })
        );
        assert_eq!(
            Value::Object(effective("p", &definitions, &stored)),
            json!({
                "allowed_hosts": ["groups.example"],
                "public_meta_only": true,
                "cache_seconds": 30.0,
                "mode": "block",
                "label": null,
            })
        );

        for (update, reason) in [
            (json!({ "nope": 1 }), "not a setting"),
            (json!({ "mode": "sometimes" }), "one of allow, block"),
            (json!({ "cache_seconds": 301 }), "above the maximum"),
            (json!({ "allowed_hosts": [1] }), "list of strings"),
            (json!({ "public_meta_only": "yes" }), "must be a bool"),
        ] {
            let err = validate_values(&definitions, update.as_object().unwrap()).unwrap_err();
            assert!(err.contains(reason), "{update}: {err}");
        }
    }

    /// A manifest update can drop a setting or change its type; the plugin
    /// then reads only declared settings, and the default for a value of
    /// the old type.
    #[test]
    fn a_stale_stored_value_reads_as_the_default() {
        let definitions = groups_like();
        let stored = json!({ "public_meta_only": "old string", "removed": 5 });
        let read = effective("p", &definitions, stored.as_object().unwrap());
        assert_eq!(read["public_meta_only"], json!(true));
        assert!(!read.contains_key("removed"));
    }

    #[tokio::test]
    async fn stored_settings_round_trip_beside_the_other_config() {
        let pool = crate::test_support::migrated_memory_pool().await;
        let backend = DatabaseBackend::Sqlite;
        crate::db::query(&adapt_sql(
            "INSERT INTO happyview_plugins (id, source, api_version) VALUES (?, 'file', '2')",
            backend,
        ))
        .bind("groups")
        .execute(&pool)
        .await
        .unwrap();
        crate::plugin::config::store_allowed_hosts(&pool, backend, "groups", &["a.example".into()])
            .await
            .unwrap();
        assert!(
            load_stored(&pool, backend, "groups")
                .await
                .unwrap()
                .is_empty()
        );

        let values = json!({ "mode": "allow" }).as_object().unwrap().clone();
        store(&pool, backend, "groups", values.clone())
            .await
            .unwrap();
        assert_eq!(load_stored(&pool, backend, "groups").await.unwrap(), values);
        assert_eq!(
            crate::plugin::config::load_allowed_hosts(&pool, backend, "groups")
                .await
                .unwrap(),
            vec!["a.example".to_string()]
        );
    }
}
