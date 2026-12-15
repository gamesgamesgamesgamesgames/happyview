//! A space's creator adds their own rotation key, ranked first, from
//! HappyView's own page, without an admin (HAP-588 phase b2).
//!
//! Only for a space on a did:plc this instance created, where the operator
//! has turned `space_handoff.owner_rotation_keys` on. No app is in the loop:
//! an app may only link to the page with the space's id.
//!
//! 1. The page (`GET /owner/space-identity?space=<id>`) asks for a handle.
//! 2. `POST /owner/spaces/{id}/start`, from the page alone, records an
//!    intent, sets it in a cookie, and starts a sign-in with this instance's
//!    own client, asking for a fresh login. The intent rides in the OAuth
//!    state.
//! 3. The callback ([`finish_sign_in`]) checks the intent cookie against the
//!    state, marks the intent signed in with the DID, and sets a reauth
//!    token for it in a second cookie.
//! 4. The page, now with both, takes a pasted did:key and the space's DID,
//!    and `POST /owner/spaces/{id}/rotation-keys` checks everything, spends
//!    the token and the intent, and signs the operation, claiming the DID's
//!    one owner add as it is reserved.
//!
//! Refused outright when the instance serves under a base path (it then
//! shares its origin with other apps) or isn't on `https` (no `__Host-`
//! cookies). Served only on `public_url`'s host.
//!
//! It trusts every page on that origin: the dashboard, and any route that
//! serves content there, must stay free of script injection, or a page on
//! it could drive these requests with the creator's own sign-in. A proxy in
//! front of the instance must pass the `Host` it was asked for through (or
//! `public_url` must name the host it rewrites to), or every request here
//! is refused as being for another host.

use axum::Json;
use axum::Router;
use axum::extract::{ConnectInfo, Path, Query, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Redirect, Response};
use axum::routing::{get, post};
use axum_extra::extract::cookie::{Cookie, Key, SameSite, SignedCookieJar};
use base64::Engine;
use sha2::{Digest, Sha256};

use crate::AppState;
use crate::db::{adapt_sql, now_rfc3339};
use crate::error::AppError;
use crate::spaces::types::Space;

/// Whether creators may add their own key. `off` (the default) or `on`,
/// changed only through the super-admin settings route. Separate from the
/// admin settings: neither turns the other on.
pub const SETTING: &str = "space_handoff.owner_rotation_keys";

/// The protected audit event an owner's add writes.
pub const EVENT_ADDED: &str = "space_handoff.owner_key_added";

/// Binds the browser to its intent. No authority of its own: `Lax`, so the
/// callback's top-level navigation carries it.
pub const INTENT_COOKIE: &str = "__Host-owner-intent";
/// The reauth token for the final POST alone: `Strict`.
pub const REAUTH_COOKIE: &str = "__Host-owner-reauth";

const ACTION_KIND: &str = "own-key";
const INTENT_TTL_MINUTES: i64 = 10;
/// Intents any one address may start in [`WINDOW_MINUTES`].
const PER_ADDRESS: i64 = 5;
/// Intents started for any one space in [`WINDOW_MINUTES`].
const PER_SPACE: i64 = 10;
const WINDOW_MINUTES: i64 = 10;
/// Key checks one sign-in may make.
const CHECKS_PER_SIGN_IN: i64 = 10;
/// Intents the whole instance starts in a minute. A client that isn't a
/// browser can fake the same-origin headers, so a few addresses can hold
/// this for a while; it bounds the sign-ins this instance starts, at the cost
/// of making others wait.
const PER_MINUTE: i64 = 30;

const STARTED: &str = "started";
const SIGNED_IN: &str = "signed_in";
const USED: &str = "used";

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/space-identity", get(page))
        .route("/spaces/{id}/start", post(start))
        .route("/spaces/{id}/rotation-keys", post(add_key))
}

/// Whether `action` is an own-key sign-in's.
pub fn is_action(action: &str) -> bool {
    action
        .split_once(':')
        .is_some_and(|(kind, _)| kind == ACTION_KIND)
}

fn action(intent_id: &str) -> String {
    format!("{ACTION_KIND}:{intent_id}")
}

/// Whether owner mode is on and this deployment can serve it.
pub async fn enabled(state: &AppState) -> bool {
    state.config.base_path.is_none()
        && state.config.public_url.starts_with("https://")
        && crate::admin::settings::get_setting(&state.db, SETTING, state.db_backend)
            .await
            .is_some_and(|v| v.trim() == "on")
}

fn public_origin(state: &AppState) -> Option<String> {
    url::Url::parse(&state.config.public_url)
        .ok()
        .map(|u| u.origin().ascii_serialization())
}

/// Whether the request was addressed to `public_url`'s own host: its `Host`
/// header, or the URI's authority (an HTTP/2 request may carry only that).
/// One that names no host at all isn't sent elsewhere; the POSTs' own
/// same-origin check still holds.
fn on_primary(state: &AppState, headers: &HeaderMap, uri: &axum::http::Uri) -> bool {
    let Ok(public) = url::Url::parse(&state.config.public_url) else {
        return false;
    };
    let Some(host) = public.host_str() else {
        return false;
    };
    let expected = match public.port() {
        Some(port) => format!("{host}:{port}"),
        None => host.to_string(),
    };
    let named = headers
        .get(header::HOST)
        .and_then(|h| h.to_str().ok())
        .map(str::to_owned)
        .or_else(|| uri.authority().map(|a| a.as_str().to_owned()));
    match named {
        Some(named) => named.eq_ignore_ascii_case(&expected),
        None => true,
    }
}

/// Whether the request came from this instance's own page:
/// `Sec-Fetch-Site: same-origin` when the browser sends it, else an `Origin`
/// equal to `public_url`'s.
fn same_origin(state: &AppState, headers: &HeaderMap) -> bool {
    match headers.get("sec-fetch-site").and_then(|v| v.to_str().ok()) {
        Some(site) => site == "same-origin",
        None => {
            let origin = headers.get(header::ORIGIN).and_then(|v| v.to_str().ok());
            origin.is_some() && origin.map(str::to_owned) == public_origin(state)
        }
    }
}

fn not_available() -> AppError {
    AppError::NotFound("this isn't available".into())
}

/// The checks every POST here makes before anything else.
async fn guard(
    state: &AppState,
    headers: &HeaderMap,
    uri: &axum::http::Uri,
) -> Result<(), AppError> {
    if !enabled(state).await || !on_primary(state, headers, uri) {
        return Err(not_available());
    }
    if headers.contains_key(header::AUTHORIZATION) {
        return Err(AppError::Forbidden(
            "this is done from the page, not with a token".into(),
        ));
    }
    if !same_origin(state, headers) {
        return Err(AppError::Forbidden(
            "this is done from the space's identity page".into(),
        ));
    }
    Ok(())
}

/// The space `id` names, if it is on a DID this instance holds. Read from
/// the database alone.
async fn held(state: &AppState, id: &str) -> Option<Space> {
    uuid::Uuid::parse_str(id).ok()?;
    let space = crate::spaces::db::get_space(&state.db, state.db_backend, id)
        .await
        .ok()??;
    if space.did != space.authority_did {
        return None;
    }
    crate::spaces::identity::genesis_keys(state, &space.did)
        .await
        .ok()?;
    Some(space)
}

struct Intent {
    id: String,
    space_id: String,
    did: Option<String>,
    state: String,
}

async fn intent(state: &AppState, id: &str) -> Result<Option<Intent>, AppError> {
    let row: Option<(String, String, Option<String>, String)> = crate::db::query_as(&adapt_sql(
        "SELECT id, space_id, did, state FROM happyview_owner_key_intents WHERE id = ? AND expires_at > ?",
        state.db_backend,
    ))
    .bind(id)
    .bind(now_rfc3339())
    .fetch_optional(&state.db)
    .await
    .map_err(|e| AppError::Internal(format!("failed to read an intent: {e}")))?;
    Ok(row.map(|(id, space_id, did, state)| Intent {
        id,
        space_id,
        did,
        state,
    }))
}

fn cookie_value(headers: &HeaderMap, key: &Key, name: &str) -> Option<String> {
    SignedCookieJar::from_headers(headers, key.clone())
        .get(name)
        .map(|c| c.value().to_string())
}

fn host_cookie(
    name: &'static str,
    value: String,
    same_site: SameSite,
    max_age: i64,
) -> Cookie<'static> {
    let mut cookie = Cookie::new(name, value);
    cookie.set_path("/");
    cookie.set_http_only(true);
    cookie.set_secure(true);
    cookie.set_same_site(same_site);
    cookie.set_max_age(time::Duration::seconds(max_age));
    cookie
}

pub fn no_store(mut response: Response) -> Response {
    let h = response.headers_mut();
    h.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    h.insert(
        header::REFERRER_POLICY,
        HeaderValue::from_static("no-referrer"),
    );
    h.insert(
        "x-content-type-options",
        HeaderValue::from_static("nosniff"),
    );
    response
}

#[derive(serde::Deserialize)]
struct PageQuery {
    space: Option<String>,
}

/// `GET /owner/space-identity?space=<id>`
async fn page(
    State(state): State<AppState>,
    State(key): State<Key>,
    headers: HeaderMap,
    uri: axum::http::Uri,
    Query(query): Query<PageQuery>,
) -> Response {
    // Sent to the primary host whatever the setting, so no other host says
    // whether owner mode is on.
    if !on_primary(&state, &headers, &uri)
        && let Some(space) = query
            .space
            .as_deref()
            .filter(|s| uuid::Uuid::parse_str(s).is_ok())
    {
        let to = format!(
            "{}/owner/space-identity?space={space}",
            state.config.public_url.trim_end_matches('/')
        );
        return no_store(Redirect::to(&to).into_response());
    }
    let space = match query.space.as_deref() {
        Some(id) if enabled(&state).await => held(&state, id).await,
        _ => None,
    };
    let Some(space) = space else {
        return html(StatusCode::NOT_FOUND, &render(&View::NotAvailable));
    };
    let signed_in = match cookie_value(&headers, &key, INTENT_COOKIE) {
        Some(id) => intent(&state, &id)
            .await
            .ok()
            .flatten()
            .filter(|i| i.state == SIGNED_IN && i.space_id == space.id),
        None => None,
    };
    let view = match signed_in {
        Some(_) => View::Confirm { space: &space },
        None => View::Start { space: &space },
    };
    html(StatusCode::OK, &render(&view))
}

#[derive(serde::Deserialize)]
struct StartBody {
    handle: String,
}

fn address_of(state: &AppState, peer: Option<std::net::SocketAddr>, headers: &HeaderMap) -> String {
    let forwarded = headers
        .get_all("x-forwarded-for")
        .iter()
        .filter_map(|v| v.to_str().ok())
        .collect::<Vec<_>>()
        .join(",");
    crate::rate_limit::client_ip(
        peer.map(|p| p.ip()),
        (!forwarded.is_empty()).then_some(forwarded.as_str()),
        &state.config.trusted_proxies,
    )
    .map(crate::rate_limit::address_key)
    .unwrap_or_else(|| "unknown".into())
}

/// `POST /owner/spaces/{id}/start`
async fn start(
    State(state): State<AppState>,
    jar: SignedCookieJar<Key>,
    headers: HeaderMap,
    uri: axum::http::Uri,
    peer: Option<axum::Extension<ConnectInfo<std::net::SocketAddr>>>,
    Path(id): Path<String>,
    Json(body): Json<StartBody>,
) -> Result<Response, AppError> {
    guard(&state, &headers, &uri).await?;
    let space = held(&state, &id).await.ok_or_else(not_available)?;
    let handle = body.handle.trim().trim_start_matches('@');
    if handle.is_empty() || handle.len() > 253 {
        return Err(AppError::BadRequest("enter your handle".into()));
    }
    let address = address_of(&state, peer.map(|p| (p.0).0), &headers);
    let intent_id = reserve_intent(&state, &space.id, &address).await?;
    let url = crate::auth::routes::start_owner_sign_in(&state, handle, &action(&intent_id)).await?;
    let jar = jar.add(host_cookie(
        INTENT_COOKIE,
        intent_id,
        SameSite::Lax,
        INTENT_TTL_MINUTES * 60,
    ));
    Ok(no_store(
        (jar, Json(serde_json::json!({ "url": url }))).into_response(),
    ))
}

/// Count the intents started recently, overall, from `address` and for
/// `space_id`, and record a new one if none of the caps is reached, in one
/// write transaction (SQLite takes its write lock first; Postgres locks the
/// table), so concurrent starts can't both slip under a cap. Answers the new
/// intent's id.
async fn reserve_intent(
    state: &AppState,
    space_id: &str,
    address: &str,
) -> Result<String, AppError> {
    let failed = |e: sqlx::Error| AppError::Internal(format!("failed to record an intent: {e}"));
    let backend = state.db_backend;
    let now = chrono::Utc::now();
    let mut tx = crate::db::begin_write(&state.db, backend)
        .await
        .map_err(failed)?;
    if backend == crate::db::DatabaseBackend::Postgres {
        crate::db::query("LOCK TABLE happyview_owner_key_intents IN SHARE ROW EXCLUSIVE MODE")
            .execute(&mut *tx)
            .await
            .map_err(failed)?;
    }
    crate::db::query(&adapt_sql(
        "DELETE FROM happyview_owner_key_intents WHERE expires_at <= ? AND created_at <= ?",
        backend,
    ))
    .bind(now.to_rfc3339())
    .bind((now - chrono::Duration::minutes(WINDOW_MINUTES)).to_rfc3339())
    .execute(&mut *tx)
    .await
    .map_err(failed)?;
    let window = (now - chrono::Duration::minutes(WINDOW_MINUTES)).to_rfc3339();
    let minute = (now - chrono::Duration::minutes(1)).to_rfc3339();
    let (overall, from_address, for_space): (i64, i64, i64) = crate::db::query_as(&adapt_sql(
        "SELECT \
           (SELECT COUNT(*) FROM happyview_owner_key_intents WHERE created_at > ?), \
           (SELECT COUNT(*) FROM happyview_owner_key_intents WHERE created_at > ? AND address = ?), \
           (SELECT COUNT(*) FROM happyview_owner_key_intents WHERE created_at > ? AND space_id = ?)",
        backend,
    ))
    .bind(&minute)
    .bind(&window)
    .bind(address)
    .bind(&window)
    .bind(space_id)
    .fetch_one(&mut *tx)
    .await
    .map_err(failed)?;
    if overall >= PER_MINUTE || from_address >= PER_ADDRESS || for_space >= PER_SPACE {
        return Err(AppError::Unavailable {
            code: "TryLater",
            message: "too many sign-ins were started; try again in a few minutes".into(),
            retry_after: 60,
        });
    }
    let mut raw = [0u8; 16];
    rand::Rng::fill_bytes(&mut rand::rng(), &mut raw);
    let id = hex::encode(raw);
    crate::db::query(&adapt_sql(
        "INSERT INTO happyview_owner_key_intents (id, space_id, did, state, address, created_at, expires_at) VALUES (?, ?, NULL, ?, ?, ?, ?)",
        backend,
    ))
    .bind(&id)
    .bind(space_id)
    .bind(STARTED)
    .bind(address)
    .bind(now.to_rfc3339())
    .bind((now + chrono::Duration::minutes(INTENT_TTL_MINUTES)).to_rfc3339())
    .execute(&mut *tx)
    .await
    .map_err(failed)?;
    tx.commit().await.map_err(failed)?;
    Ok(id)
}

/// Check, before the sign-in's code is exchanged, that the browser
/// finishing it is the one that started it: its intent cookie names the
/// intent `action` carries, and that intent is still waiting. Answers the
/// intent's id.
pub async fn check_binding(
    state: &AppState,
    jar: &SignedCookieJar<Key>,
    action: &str,
) -> Result<String, AppError> {
    let Some((_, intent_id)) = action.split_once(':') else {
        return Err(not_available());
    };
    if jar
        .get(INTENT_COOKIE)
        .map(|c| c.value().to_string())
        .as_deref()
        != Some(intent_id)
    {
        return Err(AppError::Forbidden(
            "this sign-in wasn't started from this browser".into(),
        ));
    }
    match intent(state, intent_id).await? {
        Some(i) if i.state == STARTED => Ok(intent_id.to_string()),
        _ => Err(AppError::Forbidden(
            "this sign-in has expired or was already used; start again from the page".into(),
        )),
    }
}

/// The callback's end of an own-key sign-in, for `action`, signed in as
/// `did`. The intent cookie must name the intent the OAuth state carried,
/// and the intent must be waiting for this sign-in.
pub async fn finish_sign_in(
    state: &AppState,
    jar: SignedCookieJar<Key>,
    action: &str,
    did: &str,
) -> Result<Response, AppError> {
    let intent_id = check_binding(state, &jar, action).await?;
    let pending = intent(state, &intent_id).await?.ok_or_else(not_available)?;
    let space = crate::spaces::db::get_space(&state.db, state.db_backend, &pending.space_id)
        .await?
        .ok_or_else(not_available)?;
    // Only the space's creator gets a token; anyone else is told so now.
    if did != space.creator_did {
        return Err(AppError::Forbidden(
            "only the account that created this space can add a key to it; sign in with that account".into(),
        ));
    }
    let intent_id = intent_id.as_str();
    let claimed = crate::db::query(&adapt_sql(
        "UPDATE happyview_owner_key_intents SET state = ?, did = ? WHERE id = ? AND state = ? AND expires_at > ?",
        state.db_backend,
    ))
    .bind(SIGNED_IN)
    .bind(did)
    .bind(intent_id)
    .bind(STARTED)
    .bind(now_rfc3339())
    .execute(&state.db)
    .await
    .map_err(|e| AppError::Internal(format!("failed to record a sign-in: {e}")))?;
    if claimed.rows_affected() != 1 {
        return Err(AppError::Forbidden(
            "this sign-in has expired or was already used; start again from the page".into(),
        ));
    }
    let Some(intent) = intent(state, intent_id).await? else {
        return Err(not_available());
    };
    let token = crate::auth::reauth::mint(state, did, action).await?;
    let jar = jar.add(host_cookie(
        REAUTH_COOKIE,
        token,
        SameSite::Strict,
        crate::auth::reauth::TTL_SECS,
    ));
    let to = format!(
        "{}/owner/space-identity?space={}",
        state.config.public_url.trim_end_matches('/'),
        intent.space_id
    );
    Ok(no_store((jar, Redirect::to(&to)).into_response()))
}

/// The curve and a short fingerprint of a canonical `did:key`, or why it
/// isn't one: `z` base58btc, a P-256 (`0x8024`) or secp256k1 (`0xe701`)
/// multicodec, a 33-byte compressed point on the curve, and nothing that
/// re-encodes differently.
pub fn canonical_key(key: &str) -> Result<(&'static str, String), AppError> {
    let bad = |why: &str| AppError::BadRequest(format!("that isn't a usable did:key: {why}"));
    let encoded = key
        .strip_prefix("did:key:")
        .ok_or_else(|| bad("it must start with did:key:"))?;
    if !encoded.starts_with('z') {
        return Err(bad("it must be base58btc (a z prefix)"));
    }
    let (_, bytes) = multibase::decode(encoded).map_err(|_| bad("it doesn't decode"))?;
    let (curve, point) = match bytes.as_slice() {
        [0x80, 0x24, rest @ ..] => ("P-256", rest),
        [0xe7, 0x01, rest @ ..] => ("secp256k1", rest),
        _ => return Err(bad("only P-256 and secp256k1 keys can be rotation keys")),
    };
    if point.len() != 33 || !matches!(point[0], 0x02 | 0x03) {
        return Err(bad("the key must be a compressed point"));
    }
    let valid = match curve {
        "P-256" => p256::PublicKey::from_sec1_bytes(point).is_ok(),
        _ => k256::PublicKey::from_sec1_bytes(point).is_ok(),
    };
    if !valid {
        return Err(bad("the point isn't on the curve"));
    }
    if format!(
        "did:key:{}",
        multibase::encode(multibase::Base::Base58Btc, &bytes)
    ) != key
    {
        return Err(bad("it isn't written the one canonical way"));
    }
    let digest = Sha256::digest(&bytes);
    let fingerprint = hex::encode(&digest[..6]);
    let fingerprint = fingerprint
        .as_bytes()
        .chunks(4)
        .map(|c| std::str::from_utf8(c).unwrap_or(""))
        .collect::<Vec<_>>()
        .join(" ");
    Ok((curve, fingerprint))
}

#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase")]
struct AddBody {
    key: String,
    confirm_did: Option<String>,
    /// Check everything and echo the key's curve and fingerprint, spending
    /// nothing.
    #[serde(default)]
    check_only: bool,
}

/// `POST /owner/spaces/{id}/rotation-keys`
async fn add_key(
    State(state): State<AppState>,
    State(cookie_key): State<Key>,
    headers: HeaderMap,
    uri: axum::http::Uri,
    Path(id): Path<String>,
    Json(body): Json<AddBody>,
) -> Result<Response, AppError> {
    guard(&state, &headers, &uri).await?;
    let space = held(&state, &id).await.ok_or_else(not_available)?;
    let gone = || AppError::Forbidden("sign in again from the page".into());

    let intent_id = cookie_value(&headers, &cookie_key, INTENT_COOKIE).ok_or_else(gone)?;
    let intent = intent(&state, &intent_id).await?.ok_or_else(gone)?;
    if intent.state != SIGNED_IN || intent.space_id != space.id {
        return Err(gone());
    }
    let signed_in = intent.did.clone().ok_or_else(gone)?;
    let token = cookie_value(&headers, &cookie_key, REAUTH_COOKIE).ok_or_else(gone)?;
    let action = action(&intent.id);
    let token_hash = hex::encode(Sha256::digest(token.as_bytes()));
    let holder: Option<(String,)> = crate::db::query_as(&adapt_sql(
        "SELECT did FROM happyview_reauth_tokens WHERE token_hash = ? AND action = ? AND expires_at > ?",
        state.db_backend,
    ))
    .bind(&token_hash)
    .bind(&action)
    .bind(now_rfc3339())
    .fetch_optional(&state.db)
    .await
    .map_err(|e| AppError::Internal(format!("failed to check a token: {e}")))?;
    if holder.map(|(d,)| d).as_deref() != Some(signed_in.as_str()) {
        return Err(gone());
    }
    if signed_in != space.creator_did {
        return Err(AppError::Forbidden(
            "only the account that created this space can add a key to it".into(),
        ));
    }
    if body.confirm_did.as_deref() != Some(space.did.as_str()) {
        return Err(AppError::BadRequest(
            "type the space's DID to confirm".into(),
        ));
    }
    let (curve, fingerprint) = canonical_key(body.key.trim())?;
    let key = body.key.trim();
    if crate::spaces::identity::owner_key_claimed(&state, &space.did).await? {
        return Err(one_add());
    }
    if body.check_only {
        // A few checks per sign-in, to paste a key and correct it.
        let counted = crate::db::query(&adapt_sql(
            "UPDATE happyview_owner_key_intents SET checks = checks + 1 WHERE id = ? AND state = ? AND checks < ?",
            state.db_backend,
        ))
        .bind(&intent.id)
        .bind(SIGNED_IN)
        .bind(CHECKS_PER_SIGN_IN)
        .execute(&state.db)
        .await
        .map_err(|e| AppError::Internal(format!("failed to count a check: {e}")))?;
        if counted.rows_affected() != 1 {
            return Err(AppError::Unavailable {
                code: "TryLater",
                message: "too many checks for this sign-in; sign in again from the page".into(),
                retry_after: 60,
            });
        }
        return Ok(no_store(
            Json(serde_json::json!({ "curve": curve, "fingerprint": fingerprint })).into_response(),
        ));
    }
    crate::spaces::identity::check_limit(&state, &space.did).await?;
    let prepared = crate::spaces::identity::prepare(
        &state,
        &space.did,
        &crate::spaces::identity::Edit::AddRotationKey {
            key: key.to_string(),
            position: Some(0),
        },
        crate::spaces::identity::Confirmations {
            relinquish: false,
            warnings: true,
        },
    )
    .await?;
    // One owner add, ever: none once anything outranks this instance's key.
    // Checked on the head the operation was built over, so nothing an admin
    // signs in between slips under the new key.
    let (ours, _, _) = crate::spaces::identity::genesis_keys(&state, &space.did).await?;
    let ranked = prepared.rotation_keys();
    match ranked.iter().position(|k| *k == ours) {
        Some(1) => {}
        Some(_) => return Err(one_add()),
        None => {
            return Err(AppError::Conflict(
                "this instance no longer holds a key for this space's DID".into(),
            ));
        }
    }

    let spent = crate::db::query(&adapt_sql(
        "DELETE FROM happyview_reauth_tokens WHERE token_hash = ? AND did = ? AND action = ? AND expires_at > ?",
        state.db_backend,
    ))
    .bind(&token_hash)
    .bind(&signed_in)
    .bind(&action)
    .bind(now_rfc3339())
    .execute(&state.db)
    .await
    .map_err(|e| AppError::Internal(format!("failed to spend a token: {e}")))?;
    if spent.rows_affected() != 1 {
        return Err(gone());
    }
    let used = crate::db::query(&adapt_sql(
        "UPDATE happyview_owner_key_intents SET state = ? WHERE id = ? AND state = ?",
        state.db_backend,
    ))
    .bind(USED)
    .bind(&intent.id)
    .bind(SIGNED_IN)
    .execute(&state.db)
    .await
    .map_err(|e| AppError::Internal(format!("failed to spend an intent: {e}")))?;
    if used.rows_affected() != 1 {
        return Err(gone());
    }

    let summary = crate::spaces::identity::commit_owner_add(
        &state,
        &space.creator_did,
        prepared,
        crate::spaces::identity::OwnerClaim {
            intent_id: &intent.id,
            rotation_key: key,
            ours: &ours,
        },
    )
    .await?;
    crate::event_log::log_event(
        &state.db,
        crate::event_log::EventLog {
            event_type: EVENT_ADDED.into(),
            severity: crate::event_log::Severity::Warn,
            actor_did: Some(space.creator_did.clone()),
            subject: Some(space.did.clone()),
            detail: serde_json::json!({ "space": space.id, "key": key, "curve": curve }),
        },
        state.db_backend,
    )
    .await;
    Ok(no_store(Json(summary).into_response()))
}

fn one_add() -> AppError {
    AppError::Conflict(
        "a key already ranks above this instance's for this space's DID; an admin can make further changes".into(),
    )
}

enum View<'a> {
    NotAvailable,
    Start { space: &'a Space },
    Confirm { space: &'a Space },
}

const STYLE: &str = ":root{color-scheme:dark light;--bg:#060606;--surface:#0d0d0d;--fg:#f5f5f5;--muted:#a4a4a4;--input:#666;--accent:#2fcdfb;--accent-surface:#042e3a;--accent-surface-fg:#f5f5f5;--focus:#2fcdfb;--danger:#e88780;--sans:\"Space Grotesk\",ui-sans-serif,system-ui,sans-serif;--mono:\"Space Mono\",ui-monospace,\"SF Mono\",Menlo,monospace}\
@media (prefers-color-scheme:light){:root{--bg:#f5f5f5;--surface:#fff;--fg:#060606;--muted:#595959;--input:#767676;--accent-surface:#042e3a;--focus:#042e3a;--danger:#a8322b}}\
*{box-sizing:border-box}\
body{margin:0;background:var(--bg);color:var(--fg);font:14px/1.5 var(--sans)}\
main{max-width:36rem;margin:0 auto;padding:4rem 1.5rem}\
h1{margin:0 0 1.5rem;font:400 2rem/1.15 var(--mono);letter-spacing:-.02em}\
p{margin:0 0 1rem}\
code{font-family:var(--mono);font-size:12px;overflow-wrap:anywhere}\
label{display:block;margin:1.25rem 0 .375rem;font:12px/16px var(--mono);color:var(--muted)}\
input{display:block;width:100%;min-height:36px;padding:0 .75rem;border:1px solid var(--input);border-radius:6px;background:var(--surface);color:var(--fg);font:13px var(--mono)}\
input:focus-visible,button:focus-visible{outline:2px solid var(--focus);outline-offset:2px}\
button{margin-top:1.25rem;min-height:36px;padding:0 1rem;border:1px solid var(--accent-surface);border-radius:5px;background:var(--accent-surface);color:var(--accent-surface-fg);font:500 12px var(--sans);cursor:pointer}\
button:hover{background:var(--accent);border-color:var(--accent);color:#060606}\
.warn{padding-left:.625rem;border-left:2px solid var(--danger);font:12px/16px var(--mono)}\
#echo,#out{font:12px/16px var(--mono);color:var(--muted)}\
#out{margin-top:1rem}\
#echo:empty{margin:0}";

const SCRIPT: &str = r#"(function(){
var body=document.body,space=body.getAttribute("data-space"),out=document.getElementById("out");
function say(t){out.textContent=t;}
function post(path,data){return fetch(path,{method:"POST",credentials:"same-origin",headers:{"content-type":"application/json"},body:JSON.stringify(data)}).then(function(r){return r.json().then(function(j){if(!r.ok){throw new Error(j.message||j.error||("failed: "+r.status));}return j;});});}
var start=document.getElementById("start");
if(start){start.addEventListener("submit",function(e){e.preventDefault();say("Starting sign-in…");post("/owner/spaces/"+space+"/start",{handle:document.getElementById("handle").value}).then(function(j){window.location.assign(j.url);}).catch(function(err){say(err.message);});});}
var add=document.getElementById("add"),checked=null;
if(add){add.addEventListener("submit",function(e){e.preventDefault();var data={key:document.getElementById("key").value.trim(),confirmDid:document.getElementById("did").value.trim()};
if(checked===null||checked.key!==data.key){post("/owner/spaces/"+space+"/rotation-keys",{key:data.key,confirmDid:data.confirmDid,checkOnly:true}).then(function(j){checked={key:data.key};document.getElementById("echo").textContent=j.curve+" key, fingerprint "+j.fingerprint+". Press Add key again to add it.";say("");}).catch(function(err){say(err.message);});return;}
say("Adding…");post("/owner/spaces/"+space+"/rotation-keys",data).then(function(){add.hidden=true;say("Added. Your key now ranks first for this space's DID.");}).catch(function(err){say(err.message);});});}
})();"#;

fn csp_hash(source: &str) -> String {
    format!(
        "'sha256-{}'",
        base64::engine::general_purpose::STANDARD.encode(Sha256::digest(source.as_bytes()))
    )
}

fn escape(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&#39;")
}

fn render(view: &View<'_>) -> String {
    let (space_id, main) = match view {
        View::NotAvailable => (
            String::new(),
            "<h1>Not available</h1><p>This page isn't available.</p>".to_string(),
        ),
        View::Start { space } => (
            space.id.clone(),
            format!(
                "<h1>Add a rotation key</h1><p>Space DID: <code>{}</code></p>\
                 <form id=\"start\"><label for=\"handle\">Your handle</label>\
                 <input id=\"handle\" autocomplete=\"username\" required>\
                 <button>Sign in</button></form>",
                escape(&space.did)
            ),
        ),
        View::Confirm { space } => (
            space.id.clone(),
            format!(
                "<h1>Add a rotation key</h1><p>Space DID: <code>{}</code></p>\
                 <p class=\"warn\">This key will rank first, above HappyView's. Whoever holds its private key can take over this space's identity and, for 72 hours, undo changes HappyView makes. HappyView can't recover the space if you lose it. You can add one key this way.</p>\
                 <p class=\"warn\">Only paste a key you created yourself. If an app or website gave you this key, stop: whoever made it controls this space.</p>\
                 <form id=\"add\"><label for=\"key\">Your did:key</label>\
                 <input id=\"key\" autocomplete=\"off\" spellcheck=\"false\" required>\
                 <label for=\"did\">Type the space's DID to confirm</label>\
                 <input id=\"did\" autocomplete=\"off\" spellcheck=\"false\" required>\
                 <p id=\"echo\"></p><button>Add key</button></form>",
                escape(&space.did)
            ),
        ),
    };
    format!(
        "<!doctype html><html lang=\"en\"><head><meta charset=\"utf-8\">\
         <meta name=\"viewport\" content=\"width=device-width, initial-scale=1\">\
         <title>Space identity</title><style>{STYLE}</style></head>\
         <body data-space=\"{}\"><main>{main}<p id=\"out\" role=\"status\"></p></main>\
         <script>{SCRIPT}</script></body></html>",
        escape(&space_id)
    )
}

fn html(status: StatusCode, body: &str) -> Response {
    let csp = format!(
        "default-src 'none'; script-src {}; style-src {}; connect-src 'self'; form-action 'self'; base-uri 'none'; frame-ancestors 'none'; require-trusted-types-for 'script'",
        csp_hash(SCRIPT),
        csp_hash(STYLE)
    );
    let mut response = (status, body.to_string()).into_response();
    let h = response.headers_mut();
    h.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("text/html; charset=utf-8"),
    );
    if let Ok(v) = HeaderValue::from_str(&csp) {
        h.insert(header::CONTENT_SECURITY_POLICY, v);
    }
    h.insert(
        "cross-origin-opener-policy",
        HeaderValue::from_static("same-origin"),
    );
    h.insert(
        "cross-origin-resource-policy",
        HeaderValue::from_static("same-origin"),
    );
    h.insert(header::X_FRAME_OPTIONS, HeaderValue::from_static("DENY"));
    no_store(response)
}

#[cfg(test)]
mod tests;
