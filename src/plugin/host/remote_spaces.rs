//! Spaces this instance doesn't host, read and written as the calling
//! script's user. The work is in [`crate::spaces::remote`]; these are the
//! plugin imports over it.

use std::sync::Arc;

use serde_json::Value;

use happyview_plugin_sdk::wire::{
    BlobData, CallerSpaceCreateRecord, CallerSpaceDeleteRecord, CallerSpaceGetBlob,
    CallerSpaceGetRecord, CallerSpaceListRecords, CallerSpaceListWriters, CallerSpacePutRecord,
    CallerSpacesList,
};

use crate::plugin::caller::CallerSession;
use crate::spaces::remote::{self, RemoteSpaceError, SpaceWrite};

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

pub async fn get_blob(
    session: Option<Arc<CallerSession>>,
    spec: CallerSpaceGetBlob,
) -> Result<Option<BlobData>, RemoteSpaceError> {
    let blob = remote::get_image(session.as_deref(), &spec.space, &spec.repo, &spec.cid).await?;
    Ok(blob.map(|blob| BlobData {
        size: blob.bytes.len() as u64,
        bytes: blob.bytes.to_vec(),
        mime_type: blob.mime_type,
    }))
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

pub async fn list_writers(
    session: Option<Arc<CallerSession>>,
    spec: CallerSpaceListWriters,
) -> Result<Value, RemoteSpaceError> {
    remote::list_writers(
        session.as_deref(),
        &spec.space,
        spec.limit,
        spec.cursor.as_deref(),
    )
    .await
}

pub async fn create_record(
    session: Option<Arc<CallerSession>>,
    spec: CallerSpaceCreateRecord,
) -> Result<Value, RemoteSpaceError> {
    let write = SpaceWrite {
        space: &spec.space,
        collection: &spec.collection,
        rkey: spec.rkey.as_deref(),
        record: Some(spec.record),
        validate: spec.validate,
    };
    remote::create_record(session.as_deref(), write).await
}

pub async fn put_record(
    session: Option<Arc<CallerSession>>,
    spec: CallerSpacePutRecord,
) -> Result<Value, RemoteSpaceError> {
    let write = SpaceWrite {
        space: &spec.space,
        collection: &spec.collection,
        rkey: Some(&spec.rkey),
        record: Some(spec.record),
        validate: spec.validate,
    };
    remote::put_record(session.as_deref(), write).await
}

pub async fn delete_record(
    session: Option<Arc<CallerSession>>,
    spec: CallerSpaceDeleteRecord,
) -> Result<Value, RemoteSpaceError> {
    let write = SpaceWrite {
        space: &spec.space,
        collection: &spec.collection,
        rkey: Some(&spec.rkey),
        record: None,
        validate: None,
    };
    remote::delete_record(session.as_deref(), write).await
}
