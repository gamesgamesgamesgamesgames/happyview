//! Spaces this instance doesn't host, read as the calling script's user. The
//! work is in [`crate::spaces::remote`]; these are the plugin imports over it.

use std::sync::Arc;

use serde_json::Value;

use happyview_plugin_sdk::wire::{CallerSpaceGetRecord, CallerSpaceListRecords, CallerSpacesList};

use crate::plugin::caller::CallerSession;
use crate::spaces::remote::{self, RemoteSpaceError};

pub async fn list(
    session: Option<Arc<CallerSession>>,
    spec: CallerSpacesList,
) -> Result<Value, RemoteSpaceError> {
    remote::list_caller_spaces(
        session.as_deref(),
        spec.space_type.as_deref(),
        spec.space_did.as_deref(),
        spec.limit,
        spec.cursor.as_deref(),
    )
    .await
}

pub async fn get_record(
    session: Option<Arc<CallerSession>>,
    spec: CallerSpaceGetRecord,
) -> Result<Option<Value>, RemoteSpaceError> {
    remote::get_record(
        session.as_deref(),
        &spec.space,
        &spec.repo,
        &spec.collection,
        &spec.rkey,
    )
    .await
}

pub async fn list_records(
    session: Option<Arc<CallerSession>>,
    spec: CallerSpaceListRecords,
) -> Result<Value, RemoteSpaceError> {
    remote::list_records(
        session.as_deref(),
        &spec.space,
        &spec.repo,
        &spec.collection,
        spec.limit,
        spec.cursor.as_deref(),
    )
    .await
}
