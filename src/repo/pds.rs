use std::sync::Arc;

use atrium_xrpc::{InputDataOrBytes, OutputDataOrBytes, XrpcClient, XrpcRequest, http::Method};
use axum::body::Bytes;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use serde_json::Value;

use crate::AppState;
use crate::HappyViewOAuthSession;
use crate::error::AppError;

/// Abstraction over the two PDS authentication paths.
///
/// - `OAuth`: uses atrium's OAuthSession (dashboard cookie auth)
/// - `Dpop`: uses the manual DPoP session from `dpop_sessions` table (third-party apps)
#[derive(Clone)]
pub(crate) enum PdsAuth {
    OAuth(Arc<HappyViewOAuthSession>),
    Dpop {
        api_client_id: String,
        dpop_key_id: String,
        encryption_key: crate::plugin::encryption::Keyring,
    },
    /// The in-process PDS of a test run. Only `test_pds_auth` builds one.
    Fake(Arc<crate::testing::FakePds>),
}

impl PdsAuth {
    pub async fn post_json(
        &self,
        state: &AppState,
        user_did: &str,
        xrpc_method: &str,
        body: &Value,
    ) -> Result<reqwest::Response, AppError> {
        self.post_json_with_headers(state, user_did, xrpc_method, body, &[])
            .await
    }

    /// POST JSON, additionally forwarding `headers` to the PDS.
    ///
    /// Used for service proxying, where `atproto-proxy` selects a destination
    /// the PDS is responsible for resolving.
    ///
    /// The two auth paths carry the headers differently. The DPoP path builds
    /// its own request and sets them directly. The OAuth path goes through
    /// atrium, whose `XrpcRequest` has no header field — but atrium models
    /// these two headers as *client configuration* rather than request data,
    /// so they are applied to the session instead. See
    /// [`apply_forwarded_headers`] for why that is safe here.
    pub async fn post_json_with_headers(
        &self,
        state: &AppState,
        user_did: &str,
        xrpc_method: &str,
        body: &Value,
        headers: &[(String, String)],
    ) -> Result<reqwest::Response, AppError> {
        match self {
            PdsAuth::OAuth(session) => {
                apply_forwarded_headers(session, headers)?;
                pds_post_json_raw(state, session, xrpc_method, body).await
            }
            PdsAuth::Dpop {
                api_client_id,
                dpop_key_id,
                encryption_key,
            } => {
                crate::oauth::pds_write::dpop_pds_post_with_headers(
                    &state.http,
                    &state.db,
                    state.db_backend,
                    encryption_key,
                    &state.oauth,
                    &state.config.plc_url,
                    api_client_id,
                    user_did,
                    dpop_key_id,
                    xrpc_method,
                    body,
                    headers,
                )
                .await
            }
            PdsAuth::Fake(pds) => Ok(crate::testing::fake_pds::to_response(pds.post(
                user_did,
                xrpc_method,
                body,
            ))),
        }
    }

    /// POST JSON to the user's own PDS with `atproto-proxy: proxy`, for the PDS
    /// to relay with service auth, and read the answer's status and body. An
    /// answer over `limit` bytes is refused; see [`held_to`] for how.
    ///
    /// Unlike [`post_json_with_headers`](Self::post_json_with_headers), this
    /// never configures the session it is given: the OAuth path sends from a
    /// copy carrying the proxy, so a session shared across a script run's
    /// calls keeps going to the PDS itself.
    pub async fn post_json_via_proxy(
        &self,
        state: &AppState,
        user_did: &str,
        xrpc_method: &str,
        body: &Value,
        proxy: &str,
        limit: usize,
    ) -> Result<(u16, Bytes), ProxiedError> {
        use atrium_api::agent::CloneWithProxy;

        let exchange = async {
            let response = match self {
                PdsAuth::OAuth(session) => {
                    let (did, service) = parse_proxy_header(proxy)?;
                    let proxied = session.clone_with_proxy(did, service);
                    pds_post_json_raw(state, &proxied, xrpc_method, body).await?
                }
                PdsAuth::Dpop { .. } => {
                    let headers = [("atproto-proxy".to_string(), proxy.to_string())];
                    self.post_json_with_headers(state, user_did, xrpc_method, body, &headers)
                        .await?
                }
                PdsAuth::Fake(_) => crate::testing::fake_pds::to_response(Err(
                    crate::testing::FakePdsError::not_served(xrpc_method),
                )),
            };
            let status = response.status().as_u16();
            let bytes = crate::http_retry::read_body(response)
                .await
                .map_err(|e| AppError::Internal(format!("failed to read PDS response: {e}")))?;
            Ok((status, bytes))
        };
        held_to(limit, exchange).await
    }

    /// The scopes this session was granted, when they are knowable.
    ///
    /// `None` means "not knowable here", not "no scopes". The DPoP path stores
    /// the granted scope string alongside the session; the OAuth path's session
    /// is atrium's and does not expose one. Callers must treat `None` as
    /// *skip the local check and let the PDS decide* — inferring "no scopes"
    /// would refuse every dashboard request.
    pub async fn granted_scopes(&self, state: &AppState) -> Result<Option<String>, AppError> {
        match self {
            PdsAuth::OAuth(_) => Ok(None),
            PdsAuth::Fake(_) => Ok(None),
            PdsAuth::Dpop {
                api_client_id,
                dpop_key_id,
                ..
            } => {
                crate::oauth::sessions::get_dpop_session_scopes(
                    &state.db,
                    state.db_backend,
                    api_client_id,
                    dpop_key_id,
                )
                .await
            }
        }
    }

    /// GET an XRPC endpoint, forwarding `query` verbatim and applying any
    /// service-proxy headers.
    pub async fn get_with_headers(
        &self,
        state: &AppState,
        user_did: &str,
        xrpc_method: &str,
        query: &str,
        headers: &[(String, String)],
    ) -> Result<reqwest::Response, AppError> {
        match self {
            PdsAuth::OAuth(session) => {
                apply_forwarded_headers(session, headers)?;
                pds_get_raw(session, xrpc_method, query).await
            }
            PdsAuth::Dpop {
                api_client_id,
                dpop_key_id,
                encryption_key,
            } => {
                crate::oauth::pds_write::dpop_pds_get(
                    &state.http,
                    &state.db,
                    state.db_backend,
                    encryption_key,
                    &state.oauth,
                    &state.config.plc_url,
                    api_client_id,
                    user_did,
                    dpop_key_id,
                    xrpc_method,
                    query,
                    headers,
                )
                .await
            }
            PdsAuth::Fake(_) => Ok(crate::testing::fake_pds::to_response(Err(
                crate::testing::FakePdsError::not_served(xrpc_method),
            ))),
        }
    }
}

/// Why [`PdsAuth::post_json_via_proxy`] has no answer.
#[derive(Debug)]
pub(crate) enum ProxiedError {
    /// The answer's body passed the limit, after this many bytes.
    TooLarge(u64),
    Failed(AppError),
}

/// The least every read inside a proxied call may take, whatever is left of
/// the run's budget. A session can refresh its token on the way, and a
/// refresh cut short after the server rotated the token would sign the user
/// out.
const PROXIED_READ_FLOOR: usize = 64 * 1024;

/// Run `exchange` with each body it reads held to `limit`, or to
/// [`PROXIED_READ_FLOOR`] when that is more, then hold the answer itself to
/// `limit`.
async fn held_to(
    limit: usize,
    exchange: impl std::future::Future<Output = Result<(u16, Bytes), AppError>>,
) -> Result<(u16, Bytes), ProxiedError> {
    let scope = limit.max(PROXIED_READ_FLOOR);
    match crate::http_retry::body_limited(scope, exchange).await {
        (_, true) => Err(ProxiedError::TooLarge(scope as u64 + 1)),
        (Ok((_, bytes)), false) if bytes.len() > limit => {
            Err(ProxiedError::TooLarge(bytes.len() as u64))
        }
        (answer, false) => answer.map_err(ProxiedError::Failed),
    }
}

/// GET an XRPC endpoint using the OAuth session.
///
/// Parameters are passed as ordered pairs rather than a map so repeated keys
/// survive: `serde_html_form` renders `[("a","1"),("a","2")]` back to
/// `a=1&a=2`, where a map would keep only one.
async fn pds_get_raw(
    session: &HappyViewOAuthSession,
    xrpc_method: &str,
    query: &str,
) -> Result<reqwest::Response, AppError> {
    let parameters: Vec<(String, String)> = query
        .split('&')
        .filter(|pair| !pair.is_empty())
        .map(|pair| match pair.split_once('=') {
            Some((k, v)) => (decode(k), decode(v)),
            None => (decode(pair), String::new()),
        })
        .collect();

    let request = XrpcRequest {
        method: Method::GET,
        nsid: xrpc_method.to_string(),
        parameters: if parameters.is_empty() {
            None
        } else {
            Some(parameters)
        },
        input: None::<InputDataOrBytes<()>>,
        encoding: None,
    };

    // The response headers are read back so a non-JSON answer, such as a blob
    // from `com.atproto.space.getBlob`, keeps the media type the PDS gave it.
    let (result, received): (
        Result<OutputDataOrBytes<Value>, atrium_xrpc::Error<Value>>,
        _,
    ) = crate::http_retry::with_headers(Vec::new(), session.send_xrpc(&request)).await;

    let (bytes, content_type) = match result {
        Ok(OutputDataOrBytes::Data(data)) => (
            serde_json::to_vec(&data)
                .map_err(|e| AppError::Internal(format!("failed to serialize response: {e}")))?,
            "application/json".to_string(),
        ),
        Ok(OutputDataOrBytes::Bytes(bytes)) => (bytes, received_content_type(&received)),
        Err(e) => return Err(AppError::Internal(format!("PDS request failed: {e}"))),
    };

    let http_resp = atrium_xrpc::http::Response::builder()
        .status(200)
        .header("content-type", content_type)
        .body(bytes)
        .map_err(|e| AppError::Internal(format!("failed to build response: {e}")))?;
    Ok(reqwest::Response::from(http_resp))
}

/// The media type a response declared, or `application/octet-stream` when it
/// declared none a header can carry.
fn received_content_type(headers: &atrium_xrpc::http::HeaderMap) -> String {
    headers
        .get(atrium_xrpc::http::header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("application/octet-stream")
        .to_string()
}

/// GET a query that answers with raw bytes, such as `com.atproto.space.getBlob`,
/// on the user's PDS with their OAuth session.
///
/// Answers the bytes and the media type the PDS reported. A host labels a blob
/// with the type it was uploaded as, which may itself be JSON. atrium parses a
/// JSON answer, so that one is serialized again; the caller checks the bytes
/// against the CID it asked for, which catches the rare case where that does
/// not reproduce them exactly.
pub async fn pds_get_bytes(
    session: &(impl XrpcClient + Sync),
    xrpc_method: &str,
    params: &[(&str, String)],
) -> Result<(Bytes, String), AppError> {
    let request = XrpcRequest {
        method: Method::GET,
        nsid: xrpc_method.to_string(),
        parameters: Some(
            params
                .iter()
                .map(|(k, v)| ((*k).to_string(), v.clone()))
                .collect::<Vec<(String, String)>>(),
        ),
        input: None::<InputDataOrBytes<()>>,
        encoding: None,
    };

    let (result, received): (
        Result<OutputDataOrBytes<Value>, atrium_xrpc::Error<Value>>,
        _,
    ) = crate::http_retry::with_headers(
        Vec::new(),
        crate::http_retry::with_body_limit(
            crate::spaces::blob_store::REMOTE_BLOB_MAX_BYTES,
            session.send_xrpc(&request),
        ),
    )
    .await;

    match result {
        Ok(OutputDataOrBytes::Bytes(bytes)) => {
            Ok((Bytes::from(bytes), received_content_type(&received)))
        }
        Ok(OutputDataOrBytes::Data(data)) => {
            let bytes = serde_json::to_vec(&data)
                .map_err(|e| AppError::Internal(format!("failed to serialize response: {e}")))?;
            Ok((Bytes::from(bytes), received_content_type(&received)))
        }
        // Worded as `pds_get_json` words it, so a refusal of the space URI's
        // form is recognised the same way.
        Err(e) => Err(AppError::Internal(format!("PDS query failed: {e}"))),
    }
}

fn decode(value: &str) -> String {
    let plus_decoded = value.replace('+', " ");
    urlencoding::decode(&plus_decoded)
        .map(|c| c.into_owned())
        .unwrap_or(plus_decoded)
}

/// Apply forwarded service-proxy headers to an OAuth session.
///
/// atrium models these two headers as *client configuration* rather than
/// request data, which is why they cannot be passed through `XrpcRequest`.
/// Configuring goes through `&self`, so this is only safe because the session
/// is built per request — `pds_auth_for_claims` calls `get_oauth_session`,
/// which restores a fresh one each time. It must not be applied to a session
/// shared across requests, or a proxy target would leak onto the next one and
/// send it somewhere nobody asked for.
///
/// A header that cannot be parsed is an error rather than a silent drop:
/// dropping `atproto-proxy` turns "relay this onwards" into "handle this
/// yourself", producing a plausible wrong answer instead of a failure.
fn apply_forwarded_headers(
    session: &HappyViewOAuthSession,
    headers: &[(String, String)],
) -> Result<(), AppError> {
    use atrium_api::agent::Configure;

    for (name, value) in headers {
        match name.as_str() {
            "atproto-proxy" => {
                let (did, service_type) = parse_proxy_header(value)?;
                session.configure_proxy_header(did, service_type);
            }
            "atproto-accept-labelers" => {
                let labelers = parse_labelers_header(value)?;
                if !labelers.is_empty() {
                    session.configure_labelers_header(Some(labelers));
                }
            }
            other => {
                return Err(AppError::Internal(format!(
                    "unexpected forwarded header: {other}"
                )));
            }
        }
    }

    Ok(())
}

/// Split `atproto-proxy` into its DID and service-type halves.
///
/// The value is `<did>#<service-type>`, e.g.
/// `did:web:api.bsky.app#bsky_appview`. Split from the right so a DID
/// containing no `#` of its own cannot be mis-parsed, and refuse anything
/// without one rather than guessing a service type.
fn parse_proxy_header(value: &str) -> Result<(atrium_api::types::string::Did, &str), AppError> {
    use atrium_api::types::string::Did;

    let (did, service_type) = value.rsplit_once('#').ok_or_else(|| {
        AppError::BadRequest(format!(
            "atproto-proxy must be <did>#<service-type>, got: {value}"
        ))
    })?;
    if service_type.is_empty() {
        return Err(AppError::BadRequest(format!(
            "atproto-proxy is missing a service type after '#': {value}"
        )));
    }
    let did = Did::new(did.to_string())
        .map_err(|_| AppError::BadRequest(format!("atproto-proxy has an invalid DID: {did}")))?;
    Ok((did, service_type))
}

/// Parse `atproto-accept-labelers`: comma-separated DIDs, each optionally
/// suffixed `;redact`.
fn parse_labelers_header(
    value: &str,
) -> Result<Vec<(atrium_api::types::string::Did, bool)>, AppError> {
    use atrium_api::types::string::Did;

    let mut labelers = Vec::new();
    for entry in value.split(',') {
        let entry = entry.trim();
        if entry.is_empty() {
            continue;
        }
        let (did, redact) = match entry.split_once(';') {
            Some((did, rest)) => (did.trim(), rest.trim() == "redact"),
            None => (entry, false),
        };
        let did = Did::new(did.to_string()).map_err(|_| {
            AppError::BadRequest(format!("atproto-accept-labelers has an invalid DID: {did}"))
        })?;
        labelers.push((did, redact));
    }
    Ok(labelers)
}

/// In a test run every credential lookup answers the in-process PDS, so a
/// forged caller writes without a session and nothing reaches the network.
pub(crate) fn test_pds_auth(state: &AppState) -> Option<PdsAuth> {
    state
        .test
        .as_ref()
        .map(|test| PdsAuth::Fake(test.pds().clone()))
}

/// Build the PDS credentials a request should act with, from its claims.
///
/// Third-party apps present a client key and authenticate with DPoP; the
/// dashboard presents its own OAuth session. Both act strictly as the caller.
pub(crate) async fn pds_auth_for_claims(
    state: &AppState,
    claims: &crate::auth::Claims,
) -> Result<PdsAuth, AppError> {
    if let Some(auth) = test_pds_auth(state) {
        return Ok(auth);
    }
    let Some(client_key) = claims.client_key() else {
        return Ok(PdsAuth::OAuth(std::sync::Arc::new(
            super::session::get_oauth_session(state, claims.did()).await?,
        )));
    };

    let encryption_key = &state
        .config
        .keyring()
        .ok_or_else(|| AppError::Internal("TOKEN_ENCRYPTION_KEY not configured".into()))?;

    let api_client_id = super::session::get_dpop_client_id(state, client_key).await?;
    let dpop_key_id = claims
        .dpop_key_id()
        .ok_or_else(|| AppError::Internal("DPoP key ID not available in claims".into()))?
        .to_string();

    Ok(PdsAuth::Dpop {
        api_client_id,
        dpop_key_id,
        encryption_key: *encryption_key,
    })
}

/// Headers for a body relayed from another server, or stored as its
/// uploader sent it, whose content type that party chose, served from this
/// instance's origin.
///
/// JSON (`application/json` or `application/<name>+json`) keeps its type, as
/// does `text/plain`. Bytes the atproto, blob, plugin, and template methods
/// legitimately answer with (CBOR, CAR, STAR, Wasm, gzip, PNG, JPEG, GIF,
/// WebP and AVIF images, audio and video other than `+xml`, opaque bytes)
/// keep theirs. A kept type is written back as its bare media type, with its
/// charset if it named UTF-8, US-ASCII or ISO-8859-1. Anything else, HTML,
/// SVG and XML among them, and any value naming more than one type, is
/// relabelled `application/octet-stream`. Every such body is marked `nosniff`
/// and given a sandboxing CSP, and anything but JSON and plain text is an
/// attachment, so none is rendered as a page or run as script here. An
/// attachment carries no filename from upstream.
pub(crate) fn guard_relayed_body(headers: &mut axum::http::HeaderMap) {
    use axum::http::{HeaderValue, header};
    let declared = headers
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or_default()
        .to_string();
    // A comma separates several types, which a browser may read differently.
    let parsed = (!declared.contains(',')).then(|| {
        let mut params = declared.split(';');
        let essence = params
            .next()
            .unwrap_or_default()
            .trim()
            .to_ascii_lowercase();
        let charset = params.find_map(|p| {
            let (k, v) = p.split_once('=')?;
            let v = v.trim().trim_matches('"');
            (k.trim().eq_ignore_ascii_case("charset")
                && !v.is_empty()
                && v.chars()
                    .all(|c| c.is_ascii_alphanumeric() || "-_.:".contains(c)))
            .then(|| v.to_ascii_lowercase())
            .filter(|v| matches!(v.as_str(), "utf-8" | "us-ascii" | "iso-8859-1"))
        });
        (essence, charset)
    });
    let is_token = |t: &str| {
        !t.is_empty()
            && t.chars()
                .all(|c| c.is_ascii_alphanumeric() || "!#$&-^_.+".contains(c))
    };
    let (kept, inline) = match &parsed {
        Some((essence, _)) => {
            let json = essence == "application/json"
                || essence
                    .strip_prefix("application/")
                    .and_then(|rest| rest.strip_suffix("+json"))
                    .is_some_and(is_token);
            let text = essence == "text/plain";
            let bytes = matches!(
                essence.as_str(),
                "application/cbor"
                    | "application/vnd.ipld.car"
                    | "application/vnd.dasl.star"
                    | "application/octet-stream"
                    // A plugin module: no browser renders it as a document, and
                    // `WebAssembly.instantiateStreaming` needs the type.
                    | "application/wasm"
                    // A template package, which the registry serves by type.
                    | "application/gzip"
            ) || essence
                .strip_prefix("image/")
                .is_some_and(|sub| matches!(sub, "png" | "jpeg" | "gif" | "webp" | "avif"))
                || ["audio/", "video/"].iter().any(|top| {
                    // A `+xml` type renders as a document, whatever its top level.
                    essence
                        .strip_prefix(top)
                        .is_some_and(|sub| is_token(sub) && !sub.ends_with("+xml"))
                });
            (json || text || bytes, json || text)
        }
        None => (false, false),
    };
    let content_type = match (&parsed, kept) {
        (Some((essence, Some(charset))), true) => format!("{essence}; charset={charset}"),
        (Some((essence, None)), true) => essence.clone(),
        _ => "application/octet-stream".to_string(),
    };
    headers.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_str(&content_type)
            .unwrap_or_else(|_| HeaderValue::from_static("application/octet-stream")),
    );
    headers.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    headers.insert(
        header::CONTENT_SECURITY_POLICY,
        HeaderValue::from_static("default-src 'none'; sandbox"),
    );
    // A foreign filename isn't carried to the user's disk.
    if inline {
        headers.remove(header::CONTENT_DISPOSITION);
    } else {
        headers.insert(
            header::CONTENT_DISPOSITION,
            HeaderValue::from_static("attachment"),
        );
    }
}

/// Forward a PDS response back to the client, preserving status and body.
pub(crate) async fn forward_pds_response(resp: reqwest::Response) -> Result<Response, AppError> {
    use axum::http::{HeaderValue, header};

    let status = resp.status();
    // The type the PDS gave its answer, so a forwarded query that answers with
    // bytes, such as `space.getBlob`, isn't relabelled as JSON. The guards a PDS
    // puts on a blob travel with it; `guard_relayed_body` then makes sure
    // whatever came back is never sniffed, rendered or run on this origin.
    let content_type = resp
        .headers()
        .get(header::CONTENT_TYPE)
        .cloned()
        .unwrap_or_else(|| HeaderValue::from_static("application/json"));
    let guards: Vec<(header::HeaderName, HeaderValue)> = [
        header::X_CONTENT_TYPE_OPTIONS,
        header::CONTENT_DISPOSITION,
        header::CONTENT_SECURITY_POLICY,
    ]
    .into_iter()
    .filter_map(|name| resp.headers().get(&name).cloned().map(|v| (name, v)))
    .collect();
    let body = resp
        .bytes()
        .await
        .map_err(|e| AppError::Internal(format!("failed to read PDS response: {e}")))?;

    let axum_status = StatusCode::from_u16(status.as_u16()).unwrap();

    if status.is_success() {
        let mut response =
            (axum_status, [(header::CONTENT_TYPE, content_type)], body).into_response();
        response.headers_mut().extend(guards);
        guard_relayed_body(response.headers_mut());
        Ok(response)
    } else {
        let body_str = String::from_utf8_lossy(&body);
        tracing::warn!(status = %axum_status, body = %body_str, "PDS returned error");
        Err(AppError::PdsError(axum_status, body))
    }
}

/// GET an XRPC query on the user's PDS with their OAuth session.
///
/// The counterpart to [`pds_post_json_raw`], for reads: every space read method
/// is a query.
pub(crate) async fn pds_get_json(
    _state: &AppState,
    session: &HappyViewOAuthSession,
    xrpc_method: &str,
    params: &[(&str, String)],
) -> Result<Value, AppError> {
    let request = XrpcRequest {
        method: Method::GET,
        nsid: xrpc_method.to_string(),
        parameters: Some(
            params
                .iter()
                .map(|(k, v)| ((*k).to_string(), v.clone()))
                .collect::<std::collections::BTreeMap<String, String>>(),
        ),
        input: None::<InputDataOrBytes<()>>,
        encoding: None,
    };

    let result: Result<OutputDataOrBytes<Value>, atrium_xrpc::Error<Value>> =
        session.send_xrpc(&request).await;

    match result {
        Ok(OutputDataOrBytes::Data(data)) => Ok(data),
        Ok(OutputDataOrBytes::Bytes(bytes)) => serde_json::from_slice(&bytes)
            .map_err(|e| AppError::Internal(format!("PDS returned invalid JSON: {e}"))),
        Err(e) => Err(AppError::Internal(format!("PDS query failed: {e}"))),
    }
}

/// POST JSON to a PDS XRPC endpoint using the OAuth session.
/// Uses `send_xrpc` so the OAuthSession attaches DPoP proof and Bearer token.
pub(crate) async fn pds_post_json_raw(
    _state: &AppState,
    session: &HappyViewOAuthSession,
    xrpc_method: &str,
    body: &Value,
) -> Result<reqwest::Response, AppError> {
    let request = XrpcRequest {
        method: Method::POST,
        nsid: xrpc_method.to_string(),
        parameters: None::<()>,
        input: Some(InputDataOrBytes::Data(body.clone())),
        encoding: Some("application/json".to_string()),
    };

    let result: Result<OutputDataOrBytes<Value>, atrium_xrpc::Error<Value>> =
        session.send_xrpc(&request).await;

    match result {
        Ok(OutputDataOrBytes::Data(data)) => {
            let body_bytes = serde_json::to_vec(&data)
                .map_err(|e| AppError::Internal(format!("failed to serialize response: {e}")))?;
            let http_resp = atrium_xrpc::http::Response::builder()
                .status(200)
                .header("content-type", "application/json")
                .body(body_bytes)
                .map_err(|e| AppError::Internal(format!("failed to build response: {e}")))?;
            Ok(reqwest::Response::from(http_resp))
        }
        Ok(OutputDataOrBytes::Bytes(bytes)) => {
            let http_resp = atrium_xrpc::http::Response::builder()
                .status(200)
                .header("content-type", "application/json")
                .body(bytes)
                .map_err(|e| AppError::Internal(format!("failed to build response: {e}")))?;
            Ok(reqwest::Response::from(http_resp))
        }
        Err(e) => Err(AppError::Internal(format!("PDS request failed: {e}"))),
    }
}

/// Ask the account's PDS to email a PLC operation signature token.
///
/// The lexicon declares no output, so atrium's typed call reads the body as
/// `()` and fails on the `{}` a PDS answers. The body carries nothing, so it is
/// read as whatever it is and dropped.
pub(crate) async fn request_plc_operation_signature(
    client: &(impl XrpcClient + Sync),
) -> Result<(), atrium_xrpc::Error<Value>> {
    let request = XrpcRequest {
        method: Method::POST,
        nsid: "com.atproto.identity.requestPlcOperationSignature".to_string(),
        parameters: None::<()>,
        input: None::<InputDataOrBytes<()>>,
        encoding: None,
    };
    let _: OutputDataOrBytes<Value> = client.send_xrpc(&request).await?;
    Ok(())
}

/// POST a binary blob to the PDS with OAuth session auth.
pub(crate) async fn pds_post_blob(
    _state: &AppState,
    session: &HappyViewOAuthSession,
    content_type: &str,
    blob: Bytes,
) -> Result<Response, AppError> {
    let request = XrpcRequest {
        method: Method::POST,
        nsid: "com.atproto.repo.uploadBlob".to_string(),
        parameters: None::<()>,
        input: Some(InputDataOrBytes::<()>::Bytes(blob.to_vec())),
        encoding: Some(content_type.to_string()),
    };

    let result: Result<OutputDataOrBytes<Value>, atrium_xrpc::Error<Value>> =
        session.send_xrpc(&request).await;

    match result {
        Ok(OutputDataOrBytes::Data(data)) => {
            let body_bytes = serde_json::to_vec(&data)
                .map_err(|e| AppError::Internal(format!("failed to serialize response: {e}")))?;
            Ok((
                StatusCode::OK,
                [(axum::http::header::CONTENT_TYPE, "application/json")],
                Bytes::from(body_bytes),
            )
                .into_response())
        }
        Ok(OutputDataOrBytes::Bytes(bytes)) => Ok((
            StatusCode::OK,
            [(axum::http::header::CONTENT_TYPE, "application/json")],
            Bytes::from(bytes),
        )
            .into_response()),
        Err(e) => Err(AppError::Internal(format!("PDS uploadBlob failed: {e}"))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// With only a little of the run's budget left, a token refresh made on
    /// the way still reads its whole answer, and the call's own answer is
    /// still held to what is left.
    #[tokio::test]
    async fn a_proxied_call_with_little_budget_left_can_still_refresh() {
        let server = wiremock::MockServer::start().await;
        for (route, len) in [
            ("/token", 32 * 1024),
            ("/small", 1024),
            ("/large", 8 * 1024),
        ] {
            wiremock::Mock::given(wiremock::matchers::path(route))
                .respond_with(wiremock::ResponseTemplate::new(200).set_body_bytes(vec![7u8; len]))
                .mount(&server)
                .await;
        }
        let exchange = |route: &'static str| {
            let server = server.uri();
            async move {
                let read = |path: String| async move {
                    let response = reqwest::get(path).await.unwrap();
                    crate::http_retry::read_body(response)
                        .await
                        .map_err(|e| AppError::Internal(e.to_string()))
                };
                let refreshed = read(format!("{server}/token")).await?;
                assert_eq!(refreshed.len(), 32 * 1024);
                Ok((200, read(format!("{server}{route}")).await?))
            }
        };

        let (_, small) = held_to(4096, exchange("/small")).await.unwrap();
        assert_eq!(small.len(), 1024);
        assert!(matches!(
            held_to(4096, exchange("/large")).await,
            Err(ProxiedError::TooLarge(8192))
        ));
    }

    fn relayed(content_type: Option<&str>, disposition: Option<&str>) -> axum::http::HeaderMap {
        let mut headers = axum::http::HeaderMap::new();
        if let Some(ct) = content_type {
            headers.insert(axum::http::header::CONTENT_TYPE, ct.parse().unwrap());
        }
        if let Some(cd) = disposition {
            headers.insert(axum::http::header::CONTENT_DISPOSITION, cd.parse().unwrap());
        }
        guard_relayed_body(&mut headers);
        headers
    }

    #[test]
    fn a_relayed_page_is_opaque_bytes() {
        for ct in [
            "text/html",
            "text/html; charset=utf-8",
            "image/svg+xml",
            "application/xhtml+xml",
            "application/xml",
            "text/javascript",
            "text/html+json",
            "text/html,application/x+json",
            "application/json, text/html",
            "image/svg+xml; charset=utf-8",
            "IMAGE/SVG+XML",
            "image/x+xml",
            "video/x+xml",
            "image/x-icon",
            "application/+json",
            "",
        ] {
            let h = relayed(Some(ct), None);
            assert_eq!(h["content-type"], "application/octet-stream", "{ct}");
            assert_eq!(h["x-content-type-options"], "nosniff", "{ct}");
            assert_eq!(
                h["content-security-policy"], "default-src 'none'; sandbox",
                "{ct}"
            );
            assert_eq!(h["content-disposition"], "attachment", "{ct}");
        }
    }

    #[test]
    fn relayed_json_and_text_keep_their_type_inline() {
        for (ct, written) in [
            ("application/json", "application/json"),
            (
                "Application/JSON; charset=UTF-8",
                "application/json; charset=utf-8",
            ),
            ("application/did+json", "application/did+json"),
            ("text/plain", "text/plain"),
            (
                "text/plain; charset=utf-8; x=y",
                "text/plain; charset=utf-8",
            ),
        ] {
            let h = relayed(Some(ct), Some("inline"));
            assert_eq!(h["content-type"], written, "{ct}");
            assert_eq!(h["x-content-type-options"], "nosniff");
            assert_eq!(h["content-security-policy"], "default-src 'none'; sandbox");
            assert!(h.get("content-disposition").is_none(), "{ct}");
        }
    }

    #[test]
    fn relayed_bytes_keep_their_type_as_attachments() {
        for ct in [
            "image/png",
            "video/mp4",
            "application/vnd.ipld.car",
            "application/cbor",
            "application/octet-stream",
            "application/wasm",
            "application/gzip",
        ] {
            let h = relayed(Some(ct), None);
            assert_eq!(h["content-type"], ct);
            assert_eq!(h["content-disposition"], "attachment", "{ct}");
            assert_eq!(h["content-security-policy"], "default-src 'none'; sandbox");
        }
        // An inline disposition is overridden; an upstream filename is dropped.
        assert_eq!(
            relayed(Some("image/png"), Some("inline"))["content-disposition"],
            "attachment"
        );
        assert_eq!(
            relayed(Some("image/png"), Some("attachment; filename=\"a.html\""))["content-disposition"],
            "attachment"
        );
        // Only a known charset is carried.
        assert_eq!(
            relayed(Some("text/plain; charset=utf-7"), None)["content-type"],
            "text/plain"
        );
        // No type at all is opaque bytes.
        assert_eq!(
            relayed(None, None)["content-type"],
            "application/octet-stream"
        );
    }

    #[tokio::test]
    async fn a_forwarded_wasm_answer_keeps_its_type() {
        let upstream = axum::http::Response::builder()
            .status(200)
            .header("content-type", "application/wasm")
            .body(b"\0asm\x01\0\0\0".to_vec())
            .unwrap();
        let response = forward_pds_response(reqwest::Response::from(upstream))
            .await
            .unwrap();
        let h = response.headers();
        assert_eq!(h["content-type"], "application/wasm");
        assert_eq!(h["x-content-type-options"], "nosniff");
        assert_eq!(h["content-disposition"], "attachment");
    }

    #[tokio::test]
    async fn a_forwarded_html_answer_is_not_served_as_a_page() {
        let upstream = axum::http::Response::builder()
            .status(200)
            .header("content-type", "text/html")
            .body(b"<script>alert(1)</script>".to_vec())
            .unwrap();
        let response = forward_pds_response(reqwest::Response::from(upstream))
            .await
            .unwrap();
        let h = response.headers();
        assert_eq!(h["content-type"], "application/octet-stream");
        assert_eq!(h["x-content-type-options"], "nosniff");
        assert_eq!(h["content-security-policy"], "default-src 'none'; sandbox");
        assert_eq!(h["content-disposition"], "attachment");
    }

    struct MockPds(String);

    impl atrium_xrpc::HttpClient for MockPds {
        async fn send_http(
            &self,
            request: atrium_xrpc::http::Request<Vec<u8>>,
        ) -> Result<
            atrium_xrpc::http::Response<Vec<u8>>,
            Box<dyn std::error::Error + Send + Sync + 'static>,
        > {
            crate::http_retry::HappyViewHttpClient::new(reqwest::Client::new())
                .send_http(request)
                .await
        }
    }

    impl XrpcClient for MockPds {
        fn base_uri(&self) -> String {
            self.0.clone()
        }
    }

    async fn pds_answering(response: wiremock::ResponseTemplate) -> wiremock::MockServer {
        use wiremock::matchers::{method, path};
        let server = wiremock::MockServer::start().await;
        wiremock::Mock::given(method("POST"))
            .and(path(
                "/xrpc/com.atproto.identity.requestPlcOperationSignature",
            ))
            .respond_with(response)
            .expect(1)
            .mount(&server)
            .await;
        server
    }

    #[tokio::test]
    async fn a_plc_signature_request_answered_with_an_empty_object_succeeds() {
        let server = pds_answering(
            wiremock::ResponseTemplate::new(200).set_body_json(serde_json::json!({})),
        )
        .await;
        request_plc_operation_signature(&MockPds(server.uri()))
            .await
            .expect("an empty object is the PDS saying yes");
    }

    #[tokio::test]
    async fn a_plc_signature_request_answered_with_no_body_succeeds() {
        let server = pds_answering(wiremock::ResponseTemplate::new(200)).await;
        request_plc_operation_signature(&MockPds(server.uri()))
            .await
            .expect("an empty body is the PDS saying yes");
    }

    #[tokio::test]
    async fn a_refused_plc_signature_request_is_an_error() {
        let server =
            pds_answering(wiremock::ResponseTemplate::new(400).set_body_json(
                serde_json::json!({"error": "InvalidRequest", "message": "no email"}),
            ))
            .await;
        assert!(
            request_plc_operation_signature(&MockPds(server.uri()))
                .await
                .is_err()
        );
    }

    #[test]
    fn proxy_header_splits_did_and_service_type() {
        let (did, service) = parse_proxy_header("did:web:api.bsky.app#bsky_appview").unwrap();
        assert_eq!(did.as_str(), "did:web:api.bsky.app");
        assert_eq!(service, "bsky_appview");
    }

    #[test]
    fn proxy_header_accepts_a_plc_did() {
        let (did, service) =
            parse_proxy_header("did:plc:6msi3pj7krzih5qxqtryxlzw#atproto_pds").unwrap();
        assert_eq!(did.as_str(), "did:plc:6msi3pj7krzih5qxqtryxlzw");
        assert_eq!(service, "atproto_pds");
    }

    /// Refusing is the point: a dropped `atproto-proxy` would be handled by the
    /// PDS itself, answering a different question than the caller asked.
    #[test]
    fn proxy_header_without_a_fragment_is_refused() {
        assert!(parse_proxy_header("did:web:api.bsky.app").is_err());
        assert!(parse_proxy_header("did:web:api.bsky.app#").is_err());
        assert!(parse_proxy_header("not-a-did#svc").is_err());
        assert!(parse_proxy_header("").is_err());
    }

    #[test]
    fn labelers_header_parses_dids_and_redact_flags() {
        let out = parse_labelers_header(
            "did:plc:6msi3pj7krzih5qxqtryxlzw, did:web:labeler.example.com;redact",
        )
        .unwrap();
        assert_eq!(out.len(), 2);
        assert_eq!(out[0].0.as_str(), "did:plc:6msi3pj7krzih5qxqtryxlzw");
        assert!(!out[0].1);
        assert_eq!(out[1].0.as_str(), "did:web:labeler.example.com");
        assert!(out[1].1);
    }

    #[test]
    fn labelers_header_ignores_empty_entries() {
        let out = parse_labelers_header("did:web:a.example.com,,  ,").unwrap();
        assert_eq!(out.len(), 1);
    }

    #[test]
    fn labelers_header_rejects_an_invalid_did() {
        assert!(parse_labelers_header("did:web:a.example.com,nonsense").is_err());
    }

    #[test]
    fn labelers_header_empty_is_empty_not_an_error() {
        assert!(parse_labelers_header("").unwrap().is_empty());
    }

    async fn state(test: bool) -> AppState {
        let mut state = crate::test_support::test_state_with_pool(
            crate::test_support::migrated_memory_pool().await,
        );
        state.test = test.then(|| Arc::new(crate::testing::TestHarness::new("a.test.lua")));
        state
    }

    /// A caller with no session of any kind still writes in a test run.
    #[tokio::test]
    async fn a_test_runs_credentials_are_the_in_process_pds() {
        let state = state(true).await;
        let claims = crate::auth::Claims::internal("did:plc:alice".into());
        let auth = pds_auth_for_claims(&state, &claims).await.unwrap();
        assert!(matches!(auth, PdsAuth::Fake(_)));
    }

    /// Outside a test run the same caller is looked up as an OAuth session,
    /// which it does not have.
    #[tokio::test]
    async fn a_served_requests_credentials_are_its_own_session() {
        let state = state(false).await;
        assert!(test_pds_auth(&state).is_none());
        let claims = crate::auth::Claims::internal("did:plc:alice".into());
        let Err(err) = pds_auth_for_claims(&state, &claims).await else {
            panic!("a caller with no session found credentials");
        };
        assert!(matches!(err, AppError::Auth(_)), "{err}");
    }

    async fn blob_host(content_type: &str, body: &[u8]) -> wiremock::MockServer {
        use wiremock::matchers::{method, path, query_param};
        let server = wiremock::MockServer::start().await;
        wiremock::Mock::given(method("GET"))
            .and(path("/xrpc/com.atproto.space.getBlob"))
            .and(query_param("repo", "did:plc:alice"))
            .and(query_param("cid", "bafkreiblob"))
            .respond_with(
                wiremock::ResponseTemplate::new(200)
                    .insert_header("content-type", content_type)
                    .set_body_bytes(body.to_vec()),
            )
            .expect(1)
            .mount(&server)
            .await;
        server
    }

    fn blob_params() -> [(&'static str, String); 3] {
        [
            (
                "space",
                "at:space/did:plc:alice/com.example.forum/main".into(),
            ),
            ("repo", "did:plc:alice".into()),
            ("cid", "bafkreiblob".into()),
        ]
    }

    /// The bytes come back as sent, under the type the host gave them, not
    /// relabelled as JSON the way a JSON query's answer is.
    #[tokio::test]
    async fn a_blob_keeps_its_bytes_and_media_type() {
        let png: &[u8] = &[0x89, b'P', b'N', b'G', 0x00, 0xff];
        let server = blob_host("image/png", png).await;
        let (bytes, content_type) = pds_get_bytes(
            &MockPds(server.uri()),
            "com.atproto.space.getBlob",
            &blob_params(),
        )
        .await
        .expect("the host answered");
        assert_eq!(&bytes[..], png);
        assert_eq!(content_type, "image/png");
    }

    /// atrium parses a JSON answer; a JSON blob still arrives as JSON.
    #[tokio::test]
    async fn a_json_blob_is_answered_as_json() {
        let server = blob_host("application/json", br#"{"a":1}"#).await;
        let (bytes, content_type) = pds_get_bytes(
            &MockPds(server.uri()),
            "com.atproto.space.getBlob",
            &blob_params(),
        )
        .await
        .expect("the host answered");
        assert_eq!(&bytes[..], br#"{"a":1}"#);
        assert_eq!(content_type, "application/json");
    }

    /// A refusal is worded as `pds_get_json` words one, so the space URI form
    /// fallback recognises it.
    #[tokio::test]
    async fn a_refused_blob_is_an_error_naming_the_host_answer() {
        use wiremock::matchers::{method, path};
        let server = wiremock::MockServer::start().await;
        wiremock::Mock::given(method("GET"))
            .and(path("/xrpc/com.atproto.space.getBlob"))
            .respond_with(wiremock::ResponseTemplate::new(400).set_body_json(
                serde_json::json!({"error": "BlobNotFound", "message": "Blob not found"}),
            ))
            .mount(&server)
            .await;
        let err = pds_get_bytes(
            &MockPds(server.uri()),
            "com.atproto.space.getBlob",
            &blob_params(),
        )
        .await
        .expect_err("the host refused");
        let text = err.to_string();
        assert!(text.contains("PDS query failed"), "{text}");
        assert!(text.contains("BlobNotFound"), "{text}");
    }
}
