use axum::response::Response;
use serde_json::Value;
use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Instant;

use crate::AppState;
use crate::auth::Claims;
use crate::error::{AppError, LUA_AUTH_ERROR_PREFIX, ScriptErrorType, file_of};
use crate::event_log::{EventLog, Severity, log_event};
use crate::lexicon::ParsedLexicon;
use crate::plugin::caller::PdsRefusal;
use crate::plugin::{ExecutionError, ScriptExecuteOutput, ScriptSpace};
use crate::repo;
use crate::script::{DispatchError, Invocation, ScriptOrigin, dispatch};

use super::context;
use super::scripts::{ResolvedScript, trigger_of};

/// What a caller is told when the budget ended the run. The limit is the
/// host's, so the sentence is the host's rather than whatever text the
/// interpreter raised on its way out.
const EXECUTION_LIMIT_MESSAGE: &str = "script exceeded execution time limit";

/// The text after the auth-error prefix, wherever it sits in the message.
/// An interpreter wraps a raised error in context of its own, so the prefix is
/// not guaranteed to lead the string — `strip_prefix` would then miss it and
/// the whole wrapped message, prefix included, would leak into the 401 body.
fn auth_message_after_prefix(msg: &str) -> String {
    match msg.find(LUA_AUTH_ERROR_PREFIX) {
        Some(i) => msg[i + LUA_AUTH_ERROR_PREFIX.len()..].to_string(),
        None => msg.to_string(),
    }
}

/// The 401 an `AUTH_ERROR:` prefix recovers: a library's credential failure,
/// raised through the script, which a caller can act on rather than report.
///
/// Every text a failure carries is searched, because which of them keeps the
/// prefix is the interpreter's choice: one that trims its `message` to the
/// line's own text may still carry the prefix in `raw`, and a 401 that
/// degraded to a 500 would read as this instance being broken.
fn auth_error(texts: &[&str]) -> Option<AppError> {
    texts
        .iter()
        .find(|text| text.contains(LUA_AUTH_ERROR_PREFIX))
        .map(|text| AppError::Auth(auth_message_after_prefix(text)))
}

/// A PDS's 4xx refusal of the script's call keeps its status and its atproto
/// `error` name, so a caller can tell "sign in again" from a broken script.
/// Only a refusal the host recorded counts, and only while the script's error
/// still carries the host's own text for it.
fn pds_refusal_error(refusals: &[PdsRefusal], texts: &[&str]) -> Option<AppError> {
    refusals.iter().find_map(|refusal| {
        let own = format!(
            "PDS_ERROR - PDS returned {}: {}",
            refusal.status, refusal.body
        );
        if !texts.iter().any(|text| text.contains(&own)) {
            return None;
        }
        let status = axum::http::StatusCode::from_u16(refusal.status).ok()?;
        let body: Value = serde_json::from_str(&refusal.body).ok()?;
        let name = body.get("error")?.as_str()?;
        let mut relayed = serde_json::json!({ "error": name });
        if let Some(message) = body.get("message").and_then(Value::as_str) {
            relayed["message"] = message.into();
        }
        Some(AppError::PdsError(status, relayed.to_string().into()))
    })
}

/// The 400 a record page cursor the caller sent and the store refused
/// (`record_store::query::INVALID_CURSOR`) recovers: the cursor is the
/// caller's, so a script that passes the refusal on has not itself failed.
fn invalid_cursor_error(texts: &[&str]) -> Option<AppError> {
    let invalid = crate::record_store::query::INVALID_CURSOR;
    texts
        .iter()
        .any(|text| text.contains(invalid))
        .then(|| AppError::XrpcError {
            status: axum::http::StatusCode::BAD_REQUEST,
            code: "InvalidRequest",
            message: invalid.to_string(),
        })
}

/// The 503 a record import's `STORAGE_UNAVAILABLE` recovers: the storage
/// claiming the collection is down, which a caller can retry, and the
/// script that passed it on has not itself failed.
fn storage_unavailable_error(texts: &[&str]) -> Option<AppError> {
    texts
        .iter()
        .any(|text| text.contains(crate::error::STORAGE_UNAVAILABLE))
        .then(crate::error::storage_unavailable)
}

/// A failure the script owns: its kind, its own text and its line reach the
/// caller, which is what [`AppError::ScriptError`] exists to allow. A spent
/// budget carries [`EXECUTION_LIMIT_MESSAGE`] instead, since the limit is the
/// host's rather than the script's.
fn script_error(
    method: &str,
    error_type: ScriptErrorType,
    message: String,
    line: Option<u32>,
    file: Option<String>,
) -> AppError {
    AppError::ScriptError {
        error_type,
        message: match error_type {
            ScriptErrorType::Timeout => EXECUTION_LIMIT_MESSAGE.to_string(),
            _ => message,
        },
        method: method.to_string(),
        line,
        file,
    }
}

/// One run's outcome as a runner needs it: the value to serialise, or the
/// interpreter's unparsed text for the event log beside the error the caller
/// sees.
///
/// `value_kind` is not read here: an XRPC response is the value, and a script
/// that returned nothing answers `null` rather than a third outcome.
fn returned_value(
    method: &str,
    outcome: Result<ScriptExecuteOutput, DispatchError>,
    refusals: &[PdsRefusal],
) -> Result<Value, (String, AppError)> {
    match outcome {
        Ok(ScriptExecuteOutput::Returned { value, .. }) => Ok(value),
        Ok(ScriptExecuteOutput::Error {
            kind,
            message,
            line,
            raw,
            chunk,
        }) => {
            let error = auth_error(&[&message, &raw])
                .or_else(|| pds_refusal_error(refusals, &[&message, &raw]))
                .or_else(|| invalid_cursor_error(&[&message, &raw]))
                .or_else(|| storage_unavailable_error(&[&message, &raw]))
                .unwrap_or_else(|| {
                    script_error(method, kind.into(), message, line, file_of(chunk))
                });
            Err((raw, error))
        }
        // An endpoint whose interpreter is absent cannot answer until an
        // operator installs one, which is what 503 says. Answering anything
        // else would hand a caller a reply the script never shaped; a
        // correlation id would hide a sentence that names only the language
        // the row asked for and nothing about this instance.
        Err(e @ DispatchError::NoInterpreter { .. }) => {
            let raw = e.to_string();
            Err((raw.clone(), AppError::ServerMisconfigured(raw)))
        }
        // A run that produced no result at all is told apart by whose failure
        // it describes, not by how bad it is. The two limits describe the
        // script's own run and keep its envelope; every other way an
        // interpreter fails to answer describes this instance.
        //
        // "Your script failed" and "we could not run anything" are also
        // different claims, so they do not share an envelope.
        Err(e) => {
            let raw = e.to_string();
            let error = auth_error(&[&raw]).unwrap_or_else(|| match &e {
                DispatchError::Execution(ExecutionError::Timeout) => {
                    script_error(method, ScriptErrorType::Timeout, raw.clone(), None, None)
                }
                DispatchError::Execution(ExecutionError::MemoryLimit { .. }) => {
                    script_error(method, ScriptErrorType::Memory, raw.clone(), None, None)
                }
                _ => AppError::Internal(raw.clone()),
            });
            Err((raw, error))
        }
    }
}

/// The PDS credentials a script runs with for `claims`: the caller's own, when
/// this instance holds any, and the delegated account's, when `delegate_did`
/// names one with a session under the same API client.
async fn caller_credentials(
    state: &AppState,
    claims: &Claims,
    delegate_did: Option<&str>,
) -> Result<(Option<repo::PdsAuth>, Option<Arc<repo::PdsAuth>>), AppError> {
    let mut delegate_pds_auth: Option<Arc<repo::PdsAuth>> = None;
    let pds_auth: Option<repo::PdsAuth> = if let Some(auth) = repo::test_pds_auth(state) {
        Some(auth)
    } else if let Some(client_key) = claims.client_key() {
        let encryption_key = &state
            .config
            .keyring()
            .ok_or_else(|| AppError::Internal("TOKEN_ENCRYPTION_KEY not configured".into()))?;
        let api_client_id = repo::get_dpop_client_id(state, client_key).await?;
        let dpop_key_id = claims
            .dpop_key_id()
            .ok_or_else(|| AppError::Internal("DPoP key ID not available in claims".into()))?
            .to_string();
        // The procedure handler has already checked that the caller may write
        // for `delegate_did` under this same api client. A delegated account
        // with no session here can still run a script that never writes to
        // its repo; a write that does is refused by `auth_for`.
        if let Some(did) = delegate_did {
            match crate::oauth::sessions::get_dpop_session_for_user(
                &state.db,
                state.db_backend,
                encryption_key,
                &api_client_id,
                did,
            )
            .await
            {
                Ok(target) => {
                    delegate_pds_auth = Some(Arc::new(repo::PdsAuth::Dpop {
                        api_client_id: api_client_id.clone(),
                        dpop_key_id: target.dpop_key_id,
                        encryption_key: *encryption_key,
                    }));
                }
                Err(AppError::NotFound(_)) => {}
                Err(e) => return Err(e),
            }
        }
        Some(repo::PdsAuth::Dpop {
            api_client_id,
            dpop_key_id,
            encryption_key: *encryption_key,
        })
    } else {
        repo::get_oauth_session(state, claims.did())
            .await
            .ok()
            .map(|s| repo::PdsAuth::OAuth(Arc::new(s)))
    };
    Ok((pds_auth, delegate_pds_auth))
}

/// Execute a procedure endpoint's script.
#[allow(clippy::too_many_arguments)]
pub async fn execute_procedure_script(
    state: &AppState,
    method: &str,
    claims: &Claims,
    input: &Value,
    params: &HashMap<String, Value>,
    lexicon: &ParsedLexicon,
    script: &ResolvedScript,
    space_ctx: Option<&context::SpaceContext>,
    delegate_did: Option<&str>,
) -> Result<Response, AppError> {
    let start = Instant::now();
    let backend = state.db_backend;
    let span = tracing::info_span!(
        "script.execute",
        method = method,
        script_type = "procedure",
        caller_did = %claims.did(),
    );
    span.in_scope(|| tracing::info!("script execution started"));

    // Capture script source and input for error logging before anything is consumed.
    let script_source = script.body.clone();
    let input_json = input.clone();

    let (pds_auth, delegate_pds_auth) = match caller_credentials(state, claims, delegate_did).await
    {
        Ok(credentials) => credentials,
        Err(e) => {
            let error_message = format!("{e}");
            log_event(
                &state.db,
                EventLog {
                    event_type: "script.error".to_string(),
                    severity: Severity::Error,
                    actor_did: Some(claims.did().to_string()),
                    subject: Some(method.to_string()),
                    detail: serde_json::json!({
                        "error": error_message,
                        "script_source": script_source,
                        "input": input_json,
                        "caller_did": claims.did(),
                        "method": method,
                        "duration_ms": start.elapsed().as_millis() as u64,
                    }),
                },
                backend,
            )
            .await;
            return Err(e);
        }
    };

    let claims_arc = Arc::new(claims.clone());
    let caller_session = pds_auth.map(|pds_auth| {
        Arc::new(crate::plugin::caller::CallerSession {
            did: claims.did().to_string(),
            delegate_did: delegate_did.map(|s| s.to_string()),
            claims: claims_arc.clone(),
            pds_auth: Arc::new(pds_auth),
            delegate_pds_auth: delegate_pds_auth.clone(),
            read_only: false,
            app_state: state.clone(),
            refusals: Default::default(),
        })
    });
    let has_pds_auth = caller_session.is_some();
    let space = space_ctx.map(ScriptSpace::from);

    let outcome = dispatch(
        state,
        &Invocation {
            trigger_id: &script.id,
            trigger: trigger_of(script, None).map_err(AppError::Internal)?,
            language: &script.script_type,
            source: &script.body,
            input: &input_json,
            caller_did: Some(claims.did()),
            has_pds_auth,
            method: Some(method),
            collection: None,
            params: Some(params),
            delegate_did,
            space: space.as_ref(),
            origin: ScriptOrigin::of(script),
        },
        caller_session.clone(),
    )
    .await;
    let refusals = caller_session
        .map(|session| session.refusals.take())
        .unwrap_or_default();

    let json_value = match returned_value(method, outcome, &refusals) {
        Ok(value) => value,
        Err((raw, error)) => {
            tracing::error!(method, error = %raw, "script execution failed");
            log_event(
                &state.db,
                EventLog {
                    event_type: "script.error".to_string(),
                    severity: Severity::Error,
                    actor_did: Some(claims.did().to_string()),
                    subject: Some(method.to_string()),
                    detail: serde_json::json!({
                        "error": raw,
                        "script_source": script_source,
                        "input": input_json,
                        "caller_did": claims.did(),
                        "method": method,
                        "duration_ms": start.elapsed().as_millis() as u64,
                    }),
                },
                backend,
            )
            .await;
            return Err(error);
        }
    };

    // The lexicon's declared output encoding decides whether this answers
    // JSON or bytes, so a method declaring `application/json` is never
    // examined for the byte forms and cannot be reinterpreted.
    let answer = crate::script::response::resolve(
        &state.db,
        backend,
        method,
        &crate::script::encoding::of_output(lexicon),
        &crate::script::response::declared_errors(lexicon),
        json_value,
    )
    .await?;

    span.in_scope(|| {
        tracing::info!(
            duration_ms = start.elapsed().as_millis() as u64,
            "script execution completed"
        );
    });
    if state.verbose_event_logging.load(Ordering::Relaxed) {
        log_event(
            &state.db,
            EventLog {
                event_type: "script.executed".to_string(),
                severity: Severity::Info,
                actor_did: Some(claims.did().to_string()),
                subject: Some(method.to_string()),
                detail: serde_json::json!({
                    "method": method,
                    "caller_did": claims.did(),
                    "duration_ms": start.elapsed().as_millis() as u64,
                    "response_size": answer.response_size(),
                    "input": input_json,
                    "response": answer.log_detail(),
                }),
            },
            backend,
        )
        .await;
    }

    Ok(answer.into_response())
}

/// A signed-in caller's session for a query script, read-only. A library can
/// then read as the caller, for example listing their spaces on their own PDS.
///
/// Only a caller who made this request gets one: an app's DPoP session, or a
/// first-party sign-in to this instance. Claims an internal call built from a
/// bare DID, or a service-auth token, never lend a stored session to a query.
///
/// A query that once ran with no session at all must not start failing over
/// one, so a credentials lookup that fails leaves the query without a session
/// and logs why.
async fn query_session(
    state: &AppState,
    method: &str,
    claims: &Claims,
) -> Option<Arc<crate::plugin::caller::CallerSession>> {
    let app_session = claims.client_key().is_some() && claims.dpop_key_id().is_some();
    if !app_session && !claims.is_first_party() {
        return None;
    }
    let pds_auth = match caller_credentials(state, claims, None).await {
        Ok((pds_auth, _)) => pds_auth?,
        Err(e) => {
            tracing::warn!(method, error = %e, "query runs without the caller's session");
            return None;
        }
    };
    Some(Arc::new(crate::plugin::caller::CallerSession {
        did: claims.did().to_string(),
        delegate_did: None,
        claims: Arc::new(claims.clone()),
        pds_auth: Arc::new(pds_auth),
        delegate_pds_auth: None,
        read_only: true,
        app_state: state.clone(),
        refusals: Default::default(),
    }))
}

/// Execute a query endpoint's script.
#[allow(clippy::too_many_arguments)]
pub async fn execute_query_script(
    state: &AppState,
    method: &str,
    params: &HashMap<String, Value>,
    lexicon: &ParsedLexicon,
    script: &ResolvedScript,
    claims: Option<&Claims>,
    space_ctx: Option<&context::SpaceContext>,
) -> Result<Response, AppError> {
    let start = Instant::now();
    let backend = state.db_backend;
    let span = tracing::info_span!("script.execute", method = method, script_type = "query",);
    span.in_scope(|| tracing::info!("script execution started"));

    // Capture script source for error logging.
    let script_source = script.body.clone();

    // A query's parameters are the first argument of `handle`, which is why
    // `ctx.params` carries nothing: the same values twice would leave a script
    // author guessing which one a runner fills.
    let input_json = Value::Object(params.iter().map(|(k, v)| (k.clone(), v.clone())).collect());
    let space = space_ctx.map(ScriptSpace::from);
    let caller_session = match claims {
        Some(claims) => query_session(state, method, claims).await,
        None => None,
    };

    let outcome = dispatch(
        state,
        &Invocation {
            trigger_id: &script.id,
            trigger: trigger_of(script, None).map_err(AppError::Internal)?,
            language: &script.script_type,
            source: &script.body,
            input: &input_json,
            caller_did: claims.map(|c| c.did()),
            // A query's session reads only, and `has_pds_auth` promises a
            // write would work.
            has_pds_auth: false,
            method: Some(method),
            collection: None,
            params: None,
            delegate_did: None,
            space: space.as_ref(),
            origin: ScriptOrigin::of(script),
        },
        caller_session.clone(),
    )
    .await;
    let refusals = caller_session
        .map(|session| session.refusals.take())
        .unwrap_or_default();

    let json_value = match returned_value(method, outcome, &refusals) {
        Ok(value) => value,
        Err((raw, error)) => {
            tracing::error!(method, error = %raw, "script execution failed");
            log_event(
                &state.db,
                EventLog {
                    event_type: "script.error".to_string(),
                    severity: Severity::Error,
                    actor_did: None,
                    subject: Some(method.to_string()),
                    detail: serde_json::json!({
                        "error": raw,
                        "script_source": script_source,
                        "method": method,
                        "duration_ms": start.elapsed().as_millis() as u64,
                    }),
                },
                backend,
            )
            .await;
            return Err(error);
        }
    };

    // The lexicon's declared output encoding decides whether this answers
    // JSON or bytes, so a method declaring `application/json` is never
    // examined for the byte forms and cannot be reinterpreted.
    let answer = crate::script::response::resolve(
        &state.db,
        backend,
        method,
        &crate::script::encoding::of_output(lexicon),
        &crate::script::response::declared_errors(lexicon),
        json_value,
    )
    .await?;

    span.in_scope(|| {
        tracing::info!(
            duration_ms = start.elapsed().as_millis() as u64,
            "script execution completed"
        );
    });
    if state.verbose_event_logging.load(Ordering::Relaxed) {
        log_event(
            &state.db,
            EventLog {
                event_type: "script.executed".to_string(),
                severity: Severity::Info,
                actor_did: None,
                subject: Some(method.to_string()),
                detail: serde_json::json!({
                    "method": method,
                    "duration_ms": start.elapsed().as_millis() as u64,
                    "response_size": answer.response_size(),
                    "params": params,
                    "response": answer.log_detail(),
                }),
            },
            backend,
        )
        .await;
    }

    Ok(answer.into_response())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::lexicon::LexiconType;
    use crate::plugin::{ExecutionError, ScriptErrorKind, ScriptValueKind};
    use crate::test_support::{memory_pool, migrated_memory_pool, test_state_with_pool};
    use axum::response::IntoResponse;

    fn query_lexicon() -> ParsedLexicon {
        ParsedLexicon {
            id: "com.example.probe".to_string(),
            lexicon_type: LexiconType::Query,
            record_key: None,
            parameters: None,
            input: None,
            output: None,
            record_schema: None,
            raw: serde_json::json!({ "id": "com.example.probe" }),
            revision: 1,
            token_cost: None,
            rate_limited: true,
            space_type: None,
            space_name: None,
            space_collections: None,
        }
    }

    /// A query row bound to the lexicon above, as a resolve would answer it.
    fn query_script(body: &str) -> ResolvedScript {
        ResolvedScript {
            id: "xrpc.query:com.example.probe".to_string(),
            trigger: crate::lua::TriggerKind::XrpcQuery,
            script_type: "lua".to_string(),
            body: body.to_string(),
            layer: crate::catalog::Layer::Manual,
            path: None,
            chunk_name: crate::catalog::DASHBOARD_CHUNK_NAME.to_string(),
            outbound_xrpcs: Vec::new(),
            snapshot: std::sync::Arc::new(crate::project::ProjectSnapshot::empty()),
        }
    }

    fn returned_value(
        method: &str,
        outcome: Result<ScriptExecuteOutput, DispatchError>,
    ) -> Result<Value, (String, AppError)> {
        super::returned_value(method, outcome, &[])
    }

    fn failed(kind: ScriptErrorKind, message: &str) -> Result<ScriptExecuteOutput, DispatchError> {
        Ok(ScriptExecuteOutput::Error {
            kind,
            message: message.to_string(),
            line: Some(7),
            raw: format!("[string \"script\"]:7: {message}"),
            chunk: None,
        })
    }

    #[test]
    fn auth_message_survives_a_prefix_that_is_not_leading() {
        let wrapped = format!(
            "runtime error: caller.create_record: Plugin returned error: AUTH_REQUIRED - {}DPoP session not found",
            LUA_AUTH_ERROR_PREFIX
        );
        assert_eq!(
            auth_message_after_prefix(&wrapped),
            "DPoP session not found"
        );
    }

    #[test]
    fn auth_message_falls_back_to_the_whole_string_without_a_prefix() {
        assert_eq!(
            auth_message_after_prefix("no prefix here"),
            "no prefix here"
        );
    }

    #[test]
    fn a_returned_value_is_the_body_whatever_its_kind() {
        for value_kind in [
            ScriptValueKind::Object,
            ScriptValueKind::None,
            ScriptValueKind::Other,
        ] {
            let value = serde_json::json!({ "ok": true });
            let body = returned_value(
                "com.example.probe",
                Ok(ScriptExecuteOutput::Returned {
                    value: value.clone(),
                    value_kind,
                }),
            )
            .unwrap_or_else(|(raw, _)| panic!("{value_kind:?}: {raw}"));
            assert_eq!(body, value, "{value_kind:?}");
        }
    }

    /// Each kind reaches its own `ScriptErrorType`, which is what the status
    /// and the `errorType` field are read from.
    #[test]
    fn every_error_kind_keeps_its_type_its_line_and_its_message() {
        for (kind, expected) in [
            (ScriptErrorKind::Syntax, ScriptErrorType::Syntax),
            (ScriptErrorKind::Runtime, ScriptErrorType::Runtime),
            (ScriptErrorKind::Memory, ScriptErrorType::Memory),
            (
                ScriptErrorKind::MissingHandle,
                ScriptErrorType::MissingHandle,
            ),
        ] {
            let (raw, error) = returned_value(
                "com.example.probe",
                failed(kind, "attempt to index a nil value (local 't')"),
            )
            .expect_err("a failed run has no value");
            assert_eq!(
                raw, "[string \"script\"]:7: attempt to index a nil value (local 't')",
                "{kind:?}"
            );
            match error {
                AppError::ScriptError {
                    error_type,
                    message,
                    method,
                    line,
                    ..
                } => {
                    assert_eq!(error_type, expected, "{kind:?}");
                    assert_eq!(message, "attempt to index a nil value (local 't')");
                    assert_eq!(method, "com.example.probe");
                    assert_eq!(line, Some(7));
                }
                other => panic!("{kind:?}: expected a script error, got {other:?}"),
            }
        }
    }

    #[test]
    fn a_timeout_carries_the_hosts_own_sentence() {
        let (_, error) = returned_value(
            "com.example.probe",
            failed(ScriptErrorKind::Timeout, "interrupt"),
        )
        .expect_err("a failed run has no value");
        match error {
            AppError::ScriptError {
                error_type: ScriptErrorType::Timeout,
                message,
                ..
            } => assert_eq!(message, EXECUTION_LIMIT_MESSAGE),
            other => panic!("expected a timeout, got {other:?}"),
        }
    }

    /// A record page cursor the caller sent that does not parse (one from
    /// before the compact format included) is the caller's error: 400
    /// `InvalidRequest`, not the 500 of a script failure, however the script
    /// passed the library's error on.
    #[test]
    fn an_invalid_record_cursor_is_the_callers_400() {
        let message = format!(
            "runtime error: db.records: Plugin returned error: INVALID_SPEC - {}",
            crate::record_store::query::INVALID_CURSOR
        );
        let (_, error) = returned_value(
            "com.example.probe",
            failed(ScriptErrorKind::Runtime, &message),
        )
        .expect_err("a failed run has no value");
        match error {
            AppError::XrpcError {
                status,
                code,
                message,
            } => {
                assert_eq!(
                    (status, code),
                    (axum::http::StatusCode::BAD_REQUEST, "InvalidRequest")
                );
                assert_eq!(message, crate::record_store::query::INVALID_CURSOR);
            }
            other => panic!("expected a 400, got {other:?}"),
        }
    }

    const REFUSED: &str = r#"{"error":"InsufficientScope","message":"requires repo:x"}"#;

    fn refused(status: u16, body: &str) -> PdsRefusal {
        PdsRefusal {
            status,
            body: body.to_string(),
        }
    }

    fn after_refusals(refusals: &[PdsRefusal], message: &str) -> AppError {
        super::returned_value(
            "com.example.probe",
            failed(ScriptErrorKind::Runtime, message),
            refusals,
        )
        .expect_err("a failed run has no value")
        .1
    }

    #[test]
    fn a_pds_refusal_keeps_its_status_and_error_name_but_not_the_trace() {
        let message = format!(
            "runtime error: caller.create_record: Plugin returned error: PDS_ERROR - PDS returned 403: {REFUSED}\nstack traceback:\n\t[C]: in ?"
        );
        match after_refusals(&[refused(403, REFUSED)], &message) {
            AppError::PdsError(status, body) => {
                assert_eq!(status, axum::http::StatusCode::FORBIDDEN);
                let body: Value = serde_json::from_slice(&body).unwrap();
                assert_eq!(
                    body,
                    serde_json::json!({ "error": "InsufficientScope", "message": "requires repo:x" })
                );
            }
            other => panic!("expected the PDS's 403, got {other:?}"),
        }
    }

    #[test]
    fn a_pds_refusal_without_an_error_name_stays_a_script_error() {
        let error = after_refusals(
            &[refused(413, "BlobTooLarge")],
            "runtime error: PDS_ERROR - PDS returned 413: BlobTooLarge",
        );
        assert!(matches!(error, AppError::ScriptError { .. }), "{error:?}");
    }

    /// A script that writes the refusal's text itself, or raises its own error
    /// after catching one, is still answered as a script error.
    #[test]
    fn a_refusal_the_host_did_not_record_or_the_error_dropped_stays_a_script_error() {
        let text = format!("runtime error: PDS_ERROR - PDS returned 403: {REFUSED}");
        for (refusals, message) in [
            (vec![], text.as_str()),
            (
                vec![refused(403, REFUSED)],
                "runtime error: something else broke",
            ),
            (vec![refused(403, r#"{"error":"Other"}"#)], text.as_str()),
        ] {
            let error = after_refusals(&refusals, message);
            assert!(
                matches!(error, AppError::ScriptError { .. }),
                "{message}: {error:?}"
            );
        }
    }

    #[test]
    fn an_auth_error_message_recovers_its_401_whatever_the_kind() {
        for kind in [ScriptErrorKind::Runtime, ScriptErrorKind::Timeout] {
            let message = format!("runtime error: {LUA_AUTH_ERROR_PREFIX}DPoP session not found");
            let (_, error) = returned_value("com.example.probe", failed(kind, &message))
                .expect_err("a failed run has no value");
            match error {
                AppError::Auth(message) => assert_eq!(message, "DPoP session not found"),
                other => panic!("{kind:?}: expected an auth error, got {other:?}"),
            }
        }
    }

    /// An interpreter that trims its `message` keeps the prefix in `raw`, and
    /// the 401 has to survive either spelling.
    #[test]
    fn an_auth_error_is_recovered_from_the_unparsed_text_alone() {
        let (_, error) = returned_value(
            "com.example.probe",
            Ok(ScriptExecuteOutput::Error {
                kind: ScriptErrorKind::Runtime,
                message: "caller.create_record failed".into(),
                line: Some(4),
                raw: format!(
                    "[string \"script\"]:4: {LUA_AUTH_ERROR_PREFIX}DPoP session not found"
                ),
                chunk: None,
            }),
        )
        .expect_err("a failed run has no value");
        match error {
            AppError::Auth(message) => assert_eq!(message, "DPoP session not found"),
            other => panic!("expected an auth error, got {other:?}"),
        }
    }

    /// The two limits describe the script's own run, so they keep its envelope
    /// and its `errorType`.
    #[test]
    fn an_interpreter_that_does_not_answer_keeps_the_two_limits_apart() {
        for (error, expected) in [
            (ExecutionError::Timeout, ScriptErrorType::Timeout),
            (
                ExecutionError::MemoryLimit {
                    requested: 2,
                    ceiling: 1,
                },
                ScriptErrorType::Memory,
            ),
        ] {
            let raw = error.to_string();
            let (logged, app_error) =
                returned_value("com.example.probe", Err(DispatchError::Execution(error)))
                    .expect_err("a run that did not happen has no value");
            assert_eq!(logged, raw);
            match app_error {
                AppError::ScriptError {
                    error_type, line, ..
                } => {
                    assert_eq!(error_type, expected, "{raw}");
                    assert_eq!(
                        line, None,
                        "an interpreter that did not answer names no line"
                    );
                }
                other => panic!("{raw}: expected a script error, got {other:?}"),
            }
        }
    }

    /// A failure that describes this instance rather than the script reaches a
    /// caller as a correlation id and nothing else. Its text is an operator's:
    /// it names wasmtime internals, a missing export, a plugin id — none of
    /// which is a stranger's to read, and none of which a script author could
    /// act on. The text still reaches the operator, through the log line
    /// `AppError::Internal` writes and through the `script.error` row.
    #[tokio::test]
    async fn a_host_origin_failure_answers_a_correlation_id_rather_than_its_text() {
        const SECRET: &str = "wasm trap: wasm backtrace at /srv/happyview/probe.wasm";
        for error in [
            DispatchError::Execution(ExecutionError::Trap(wasmtime::Error::msg(SECRET))),
            DispatchError::Execution(ExecutionError::Instantiation(anyhow::anyhow!(SECRET))),
            DispatchError::Execution(ExecutionError::MissingExport(SECRET.into())),
            DispatchError::Execution(ExecutionError::NotAnInterpreter(SECRET.into())),
            DispatchError::Execution(ExecutionError::InvalidResponse(SECRET.into())),
        ] {
            let label = error.to_string();
            let (logged, app_error) = returned_value("com.example.probe", Err(error))
                .expect_err("a run that did not happen has no value");
            assert!(
                logged.contains(SECRET),
                "{label}: the operator's record must keep the text"
            );

            let response = app_error.into_response();
            assert_eq!(
                response.status(),
                axum::http::StatusCode::INTERNAL_SERVER_ERROR,
                "{label}"
            );
            let body = axum::body::to_bytes(response.into_body(), usize::MAX)
                .await
                .expect("a body");
            let body: Value = serde_json::from_slice(&body).expect("a JSON body");
            assert!(
                body["correlationId"].is_string(),
                "{label}: {body} carries no correlation id"
            );
            assert!(
                !body.to_string().contains(SECRET),
                "{label}: {body} leaks the host's own text"
            );
        }
    }

    /// An absent interpreter is the one host-origin failure whose text a
    /// caller gets in full. It names no internals — only the language the row
    /// asked for — and an operator reading a correlation id would learn less
    /// than the sentence itself says.
    #[tokio::test]
    async fn an_absent_interpreter_answers_a_503_naming_the_language() {
        let (logged, app_error) = returned_value(
            "com.example.probe",
            Err(DispatchError::NoInterpreter {
                language: "typescript".into(),
            }),
        )
        .expect_err("a run that did not happen has no value");
        assert!(logged.contains("typescript"), "{logged}");

        let response = app_error.into_response();
        assert_eq!(
            response.status(),
            axum::http::StatusCode::SERVICE_UNAVAILABLE
        );
        let body = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .expect("a body");
        let body: Value = serde_json::from_slice(&body).expect("a JSON body");
        assert_eq!(body["error"], "ServerMisconfigured");
        let message = body["message"].as_str().expect("a message");
        assert!(message.contains("typescript"), "{body}");
        assert!(message.contains("plugins page"), "{body}");
    }

    /// Dispatch counts a run whatever became of it, so a counter cannot be
    /// lost to a path that returns early, and counts it once.
    #[tokio::test]
    async fn a_run_that_reached_no_interpreter_still_moves_the_script_counters() {
        let state = test_state_with_pool(memory_pool().await);
        let lexicon = query_lexicon();
        let counters = state.telemetry_counters.clone();

        execute_query_script(
            &state,
            "com.example.probe",
            &HashMap::new(),
            &lexicon,
            &query_script("function handle() return {} end"),
            None,
            None,
        )
        .await
        .expect_err("no interpreter is installed, so the run cannot happen");

        assert_eq!(counters.script_executions.load(Ordering::Relaxed), 1);
        let rows = state.metrics.scripts(crate::metrics::Window::Hour);
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].stats.outcomes.get("no_interpreter"), Some(&1));
    }

    async fn executed_event_count(state: &AppState) -> i64 {
        let row: (i64,) = crate::db::query_as(
            "SELECT COUNT(*) FROM happyview_event_logs WHERE event_type = 'script.executed'",
        )
        .fetch_one(&state.db)
        .await
        .expect("count script.executed events");
        row.0
    }

    /// Query and procedure scripts run on every XRPC call, and `script.executed`
    /// stores the full request and response, so the row is gated like the other
    /// per-request telemetry.
    #[tokio::test]
    #[ignore = "needs an interpreter plugin, and v3 ships none to tests"]
    async fn script_executed_is_not_logged_while_verbose_logging_is_off() {
        let state = test_state_with_pool(migrated_memory_pool().await);
        let lexicon = query_lexicon();
        let params = HashMap::new();

        let result = execute_query_script(
            &state,
            "com.example.probe",
            &params,
            &lexicon,
            &query_script("function handle() return { ok = true } end"),
            None,
            None,
        )
        .await;

        assert!(
            result.is_ok(),
            "script should have executed: {:?}",
            result.err()
        );
        assert_eq!(
            executed_event_count(&state).await,
            0,
            "script.executed must not be logged while verbose event logging is off"
        );
    }

    #[tokio::test]
    #[ignore = "needs an interpreter plugin, and v3 ships none to tests"]
    async fn script_executed_is_logged_when_verbose_logging_is_on() {
        let state = test_state_with_pool(migrated_memory_pool().await);
        state.verbose_event_logging.store(true, Ordering::Relaxed);
        let lexicon = query_lexicon();
        let params = HashMap::new();

        let result = execute_query_script(
            &state,
            "com.example.probe",
            &params,
            &lexicon,
            &query_script("function handle() return { ok = true } end"),
            None,
            None,
        )
        .await;

        assert!(
            result.is_ok(),
            "script should have executed: {:?}",
            result.err()
        );
        assert_eq!(
            executed_event_count(&state).await,
            1,
            "script.executed must still be logged when verbose event logging is on"
        );
    }

    #[test]
    fn a_failure_in_a_project_file_names_the_file() {
        let outcome = Ok(ScriptExecuteOutput::Error {
            kind: ScriptErrorKind::Runtime,
            message: "boom".into(),
            line: Some(12),
            raw: "src/lib/format.lua:12: boom".into(),
            chunk: Some("src/lib/format.lua".into()),
        });
        let (_, error) = returned_value("com.example.probe", outcome).unwrap_err();
        match error {
            AppError::ScriptError { file, line, .. } => {
                assert_eq!(file.as_deref(), Some("src/lib/format.lua"));
                assert_eq!(line, Some(12));
            }
            other => panic!("expected a script error, got {other:?}"),
        }
    }

    /// A panic's location travels as `chunk` and `line`, so the caller reads
    /// the file once: in the sentence, and once more in the body's own field.
    #[tokio::test]
    async fn a_panic_names_its_file_once() {
        const PLACED: &str = "modules/registry/src/lib.rs";
        let report = happyview_plugin_sdk::wire::PanicReport {
            message: "boom".into(),
            file: "src/lib.rs".into(),
            line: 3,
            column: 1,
        };
        let outcome = Ok(crate::plugin::executor::panic_output(
            report,
            Some(std::path::Path::new("modules/registry")),
        ));
        let (_, error) = returned_value("com.example.probe", outcome).unwrap_err();
        let sentence = error.to_string();
        assert_eq!(
            sentence,
            format!("script runtime error in com.example.probe at {PLACED}:3: boom")
        );

        let response = error.into_response();
        let body = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .expect("a body");
        let body: Value = serde_json::from_slice(&body).expect("a JSON body");
        assert_eq!(body["message"], "boom");
        assert_eq!(body["file"], PLACED);
        assert_eq!(body["line"], 3);
        assert_eq!(body.to_string().matches(PLACED).count(), 1, "{body}");
    }

    /// A dashboard script is chunk `script`, which names no file anyone can
    /// open; its error must read exactly as it did before chunks had paths.
    #[test]
    fn a_dashboard_failure_names_no_file() {
        assert_eq!(file_of(Some("script".into())), None);
        assert_eq!(file_of(None), None);
        assert_eq!(file_of(Some("src/a.lua".into())), Some("src/a.lua".into()));

        let outcome = Ok(ScriptExecuteOutput::Error {
            kind: ScriptErrorKind::Runtime,
            message: "boom".into(),
            line: Some(7),
            raw: "[string \"script\"]:7: boom".into(),
            chunk: Some("script".into()),
        });
        let (_, error) = returned_value("com.example.probe", outcome).unwrap_err();
        assert_eq!(
            error.to_string(),
            "script runtime error in com.example.probe at line 7: boom"
        );
        assert!(matches!(error, AppError::ScriptError { file: None, .. }));
    }

    /// A signed-in caller's query runs with their session, marked read-only.
    #[tokio::test]
    async fn a_signed_in_query_gets_a_read_only_session() {
        let mut state = test_state_with_pool(migrated_memory_pool().await);
        state.test = Some(Arc::new(crate::testing::TestHarness::new("a.test.lua")));
        let claims = Claims::for_test("did:plc:querycaller", Some("hvc_test"), Some("dpop_test"));

        let session = query_session(&state, "com.example.probe", &claims)
            .await
            .expect("the caller's session");
        assert!(session.read_only);
        assert_eq!(session.did, "did:plc:querycaller");
        assert!(session.check_may_write().is_err());
    }

    /// Claims an internal call built from a bare DID, as a library's nested
    /// query does, and a service-auth token both get no session, even where
    /// this instance holds one for that DID.
    #[tokio::test]
    async fn a_query_on_borrowed_claims_gets_no_session() {
        let mut state = test_state_with_pool(migrated_memory_pool().await);
        state.test = Some(Arc::new(crate::testing::TestHarness::new("a.test.lua")));
        for claims in [
            Claims::internal("did:plc:querycaller".into()),
            Claims::service_auth_for_test("did:plc:querycaller".into(), None),
        ] {
            assert!(
                query_session(&state, "com.example.probe", &claims)
                    .await
                    .is_none()
            );
        }
    }

    /// A caller this instance holds no session for still runs the query,
    /// without one, as every query did before.
    #[tokio::test]
    async fn a_caller_with_no_session_queries_without_one() {
        let state = test_state_with_pool(migrated_memory_pool().await);
        let claims = Claims::for_test("did:plc:nosession", Some("hvc_unknown"), Some("dpop_test"));
        assert!(
            query_session(&state, "com.example.probe", &claims)
                .await
                .is_none()
        );
    }
}
