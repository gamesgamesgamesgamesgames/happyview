//! Plugin hooks: triggers a plugin declares, for the operator's scripts.
//!
//! A manifest's `hooks` names each one, and the trigger is
//! `hook:<plugin id>/<name>`. What runs is an ordinary script with that
//! trigger: a project file at `src/hooks/<plugin id>/<name>.<ext>`, or a
//! dashboard script. The plugin reaches it through `host_hook_call` with any
//! JSON input, and gets back what the script's `handle` returned, or word
//! that no script has the trigger, so the plugin falls back to its own
//! behaviour.
//!
//! A plugin reaches only its own plugin hooks, and only the ones its
//! manifest declares. The script runs with no session: the plugin's caller
//! DID travels with it, but nothing that can act as the caller does.

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::AppState;
use crate::lua::scripts::{self, ParsedTrigger, TriggerKind};
use crate::plugin::ScriptExecuteOutput;
use crate::script::{DispatchError, Invocation, ScriptOrigin, dispatch};

/// The most hooks one plugin may declare.
pub const MAX_HOOKS: usize = 32;

/// How deep hook runs may nest: a hook's script calls a library whose own
/// code calls a hook, and so on. Each level is a whole script run, so the
/// limit is low.
pub const MAX_HOOK_DEPTH: u8 = 4;

tokio::task_local! {
    /// How many hook runs enclose the current task.
    static HOOK_DEPTH: u8;
}

/// How many hook runs enclose the current task.
pub fn current_depth() -> u8 {
    HOOK_DEPTH.try_with(|d| *d).unwrap_or(0)
}

/// `fut`, run at hook depth `depth`. A task spawned on behalf of a run, such
/// as a concurrent library call, is wrapped in its parent's depth, or a hook
/// reached through it would start counting again from zero.
pub async fn at_depth<F: Future>(depth: u8, fut: F) -> F::Output {
    HOOK_DEPTH.scope(depth, fut).await
}

/// One hook a plugin declares.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct HookDefinition {
    /// Lowercase letters, digits and underscores, starting with a letter.
    pub name: String,
    /// What the operator's script receives and should return.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
}

fn valid_name(name: &str) -> bool {
    let mut chars = name.chars();
    chars.next().is_some_and(|c| c.is_ascii_lowercase())
        && chars.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_')
        && name.len() <= 64
}

/// A plugin id as it may appear in a hook trigger: no `/`, and nothing a
/// path would read differently.
fn valid_plugin_segment(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 128
        && id != "."
        && id != ".."
        && id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
}

/// Check a manifest's hooks: names valid and unique.
pub fn validate_definitions(definitions: &[HookDefinition]) -> Result<(), String> {
    if definitions.len() > MAX_HOOKS {
        return Err(format!("a plugin may declare at most {MAX_HOOKS} hooks"));
    }
    let mut seen = std::collections::HashSet::new();
    for definition in definitions {
        let name = &definition.name;
        if !valid_name(name) {
            return Err(format!(
                "hook name '{name}' must be lowercase letters, digits and underscores, \
                 start with a letter, and be at most 64 characters"
            ));
        }
        if !seen.insert(name.as_str()) {
            return Err(format!("hook '{name}' is declared twice"));
        }
    }
    Ok(())
}

/// Check the suffix of a `hook:` trigger: `<plugin id>/<name>`.
pub fn validate_trigger_suffix(suffix: &str) -> Result<(), String> {
    let (plugin, name) = suffix
        .split_once('/')
        .ok_or_else(|| format!("hook trigger '{suffix}' must be hook:<plugin>/<name>"))?;
    if !valid_plugin_segment(plugin) {
        return Err(format!(
            "hook trigger '{suffix}' names an invalid plugin id '{plugin}'"
        ));
    }
    if !valid_name(name) {
        return Err(format!(
            "hook trigger '{suffix}' names an invalid hook '{name}': lowercase letters, \
             digits and underscores, starting with a letter"
        ));
    }
    Ok(())
}

/// The trigger the operator binds to implement `name` for `plugin_id`.
pub fn trigger(plugin_id: &str, name: &str) -> ParsedTrigger {
    ParsedTrigger::new(TriggerKind::Hook, format!("{plugin_id}/{name}"))
}

/// The plugin and hook a `hook:` trigger suffix names.
pub fn split_suffix(suffix: &str) -> Option<(&str, &str)> {
    suffix.split_once('/')
}

/// Why a hook call didn't answer.
#[derive(Debug, thiserror::Error)]
pub enum HookError {
    #[error("hook '{0}' is not declared in this plugin's manifest")]
    NotDeclared(String),
    #[error("hook calls nest at most {MAX_HOOK_DEPTH} deep")]
    TooDeep,
    #[error("{0}")]
    Script(String),
    #[error("{0}")]
    Host(String),
}

impl HookError {
    pub fn code(&self) -> &'static str {
        match self {
            Self::NotDeclared(_) => "BAD_INPUT",
            Self::TooDeep => "HOOK_DEPTH",
            Self::Script(_) => "SCRIPT_ERROR",
            Self::Host(_) => "HOST_ERROR",
        }
    }
}

/// Run the operator's implementation of `plugin_id`'s hook `name` with
/// `input`. `Ok(None)` is a hook the operator hasn't implemented.
pub async fn call(
    state: &AppState,
    plugin_id: &str,
    declared: &[HookDefinition],
    name: &str,
    input: &Value,
    caller_did: Option<&str>,
) -> Result<Option<Value>, HookError> {
    if !declared.iter().any(|d| d.name == name) {
        return Err(HookError::NotDeclared(name.to_string()));
    }
    let depth = current_depth();
    if depth >= MAX_HOOK_DEPTH {
        return Err(HookError::TooDeep);
    }
    let lookup = trigger(plugin_id, name);
    let project = state.project.load_full();
    let Some(script) = state.scripts.resolve_in(&project, &lookup).await else {
        return Ok(None);
    };
    let trigger = scripts::trigger_of(&script, None).map_err(HookError::Host)?;
    let invocation = Invocation {
        trigger_id: &script.id,
        trigger,
        language: &script.script_type,
        source: &script.body,
        input,
        caller_did,
        // A hook acts as nobody: the plugin's caller is context, not a
        // session the operator's script may use.
        has_pds_auth: false,
        method: None,
        collection: None,
        params: None,
        delegate_did: None,
        space: None,
        origin: ScriptOrigin::of(&script),
    };
    let run = at_depth(depth + 1, dispatch(state, &invocation, None)).await;
    match run {
        Ok(ScriptExecuteOutput::Returned { value, .. }) => Ok(Some(value)),
        Ok(ScriptExecuteOutput::Error {
            kind, raw, chunk, ..
        }) => Err(HookError::Script(scripts::failure_text(
            kind,
            crate::error::file_of(chunk).as_deref(),
            &raw,
        ))),
        Err(DispatchError::NoInterpreter { language }) => Err(HookError::Host(format!(
            "{}: {}",
            script.id,
            crate::script::no_interpreter_message(&language)
        ))),
        Err(e) => Err(HookError::Host(e.to_string())),
    }
}

/// A script on a plugin hook nothing installed can reach: its plugin isn't installed, or
/// doesn't declare the hook.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct DerelictHook {
    pub trigger_id: String,
    pub plugin_id: String,
    pub hook: String,
    /// `"plugin_not_installed"` or `"hook_not_declared"`.
    pub reason: &'static str,
    /// Where the script lives: a project file's path, or none for a
    /// dashboard script.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
}

/// Which of `scripts` (trigger id, project path) are scripts on plugin hooks no
/// installed plugin calls. `declared` answers the hooks a plugin declares,
/// or `None` for a plugin that isn't installed.
pub fn derelict<'a>(
    scripts: impl IntoIterator<Item = (&'a str, Option<String>)>,
    declared: impl Fn(&str) -> Option<Vec<String>>,
) -> Vec<DerelictHook> {
    let mut out = Vec::new();
    for (trigger_id, path) in scripts {
        let Some(suffix) = trigger_id.strip_prefix("hook:") else {
            continue;
        };
        let Some((plugin_id, hook)) = split_suffix(suffix) else {
            continue;
        };
        let reason = match declared(plugin_id) {
            None => "plugin_not_installed",
            Some(names) if !names.iter().any(|n| n == hook) => "hook_not_declared",
            Some(_) => continue,
        };
        out.push(DerelictHook {
            trigger_id: trigger_id.to_string(),
            plugin_id: plugin_id.to_string(),
            hook: hook.to_string(),
            reason,
            path,
        });
    }
    out.sort_by(|a, b| a.trigger_id.cmp(&b.trigger_id));
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn defs(value: Value) -> Vec<HookDefinition> {
        serde_json::from_value(value).unwrap()
    }

    #[test]
    fn a_manifest_declares_hooks() {
        validate_definitions(&defs(json!([
            { "name": "declaration_filter", "description": "(record) -> bool" },
            { "name": "member_filter" },
        ])))
        .unwrap();
    }

    #[test]
    fn a_bad_declaration_is_refused() {
        for (value, reason) in [
            (json!([{ "name": "Bad" }]), "lowercase"),
            (json!([{ "name": "a" }, { "name": "a" }]), "twice"),
            (json!([{ "name": "1a" }]), "start with a letter"),
        ] {
            let err = validate_definitions(&defs(value.clone())).unwrap_err();
            assert!(err.contains(reason), "{value}: {err}");
        }
    }

    #[test]
    fn a_hook_trigger_names_a_plugin_and_a_hook() {
        let parsed = ParsedTrigger::parse("hook:happyview-groups/declaration_filter").unwrap();
        assert_eq!(parsed.kind, TriggerKind::Hook);
        assert_eq!(parsed, trigger("happyview-groups", "declaration_filter"));
        assert_eq!(parsed.id(), "hook:happyview-groups/declaration_filter");
        for bad in [
            "hook:happyview-groups",
            "hook:/filter",
            "hook:../filter",
            "hook:a/b/c",
            "hook:p/Filter",
        ] {
            assert!(ParsedTrigger::parse(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn derelict_hook_scripts_are_named_with_their_reason() {
        let scripts = [
            ("hook:groups/declaration_filter", None),
            (
                "hook:groups/renamed",
                Some("src/hooks/groups/renamed.lua".to_string()),
            ),
            ("hook:gone/filter", None),
            ("xrpc.query:com.example.get", None),
        ];
        let found = derelict(scripts.iter().map(|(t, p)| (*t, p.clone())), |id| {
            (id == "groups").then(|| vec!["declaration_filter".to_string()])
        });
        let reasons: Vec<_> = found
            .iter()
            .map(|d| (d.trigger_id.as_str(), d.reason))
            .collect();
        assert_eq!(
            reasons,
            [
                ("hook:gone/filter", "plugin_not_installed"),
                ("hook:groups/renamed", "hook_not_declared"),
            ]
        );
        assert_eq!(
            found[1].path.as_deref(),
            Some("src/hooks/groups/renamed.lua")
        );
    }

    #[tokio::test]
    async fn depth_carries_into_nested_runs_and_resets_outside() {
        assert_eq!(current_depth(), 0);
        at_depth(2, async {
            assert_eq!(current_depth(), 2);
            at_depth(current_depth() + 1, async {
                assert_eq!(current_depth(), 3)
            })
            .await;
        })
        .await;
        assert_eq!(current_depth(), 0);
    }
}
