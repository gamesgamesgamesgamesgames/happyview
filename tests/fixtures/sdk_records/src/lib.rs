//! A record script whose decision a record's `plugin` field picks: `skip`,
//! `tag` (replace, adding `tagged`), `fail`, or anything else to proceed. A
//! delete of the rkey `keep` is skipped, and one of the rkey `fail` fails.

#![cfg_attr(target_arch = "wasm32", no_std)]

use happyview_plugin_sdk::{
    library_plugin, ApiSurface, CallContext, PluginError, PluginInfo, RecordAction, RecordDecision,
    RecordScriptEvent, Value,
};

library_plugin! {
    info: PluginInfo::new("sdk_records", "Records fixture", "1.0.0"),
    surface: surface,
    call: dispatch,
    record: record,
}

fn surface() -> ApiSurface {
    ApiSurface::new("records_fixture")
}

fn dispatch(function: &str, _: &[Value], _: &CallContext) -> Result<Value, PluginError> {
    Err(PluginError::unknown_function(function))
}

fn record(event: &RecordScriptEvent) -> Result<RecordDecision, PluginError> {
    if event.action == RecordAction::Delete {
        return match event.rkey.as_str() {
            "keep" => Ok(RecordDecision::Skip),
            "fail" => Err(PluginError::new("FAILED", "asked to fail")),
            _ => Ok(RecordDecision::Proceed),
        };
    }
    let Some(record) = &event.record else {
        return Ok(RecordDecision::Proceed);
    };
    match record.get("plugin").and_then(Value::as_str) {
        Some("skip") => Ok(RecordDecision::Skip),
        Some("tag") => {
            let mut record = record.clone();
            record["tagged"] = Value::Bool(true);
            Ok(RecordDecision::Replace { record })
        }
        Some("fail") => Err(PluginError::new("FAILED", "asked to fail")),
        _ => Ok(RecordDecision::Proceed),
    }
}
