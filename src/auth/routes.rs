use crate::AppState;
use crate::auth::COOKIE_NAME;
use crate::db::{adapt_sql, now_rfc3339};
use crate::error::AppError;
use crate::event_log::{EventLog, Severity, log_event};
use atrium_oauth::{AuthorizeOptions, KnownScope, Scope};
use axum::{
    Json, Router,
    extract::{Query, State},
    response::{IntoResponse, Redirect, Response},
    routing::{get, post},
};
use axum_extra::extract::cookie::{Cookie, Key, SignedCookieJar};
use serde::Deserialize;

/// Legacy cookie name from the old cookie-based redirect approach.
/// Detected and removed in the callback to clean up stale cookies.
const LEGACY_REDIRECT_COOKIE: &str = "happyview_redirect";

fn is_https(public_url: &str) -> bool {
    public_url.starts_with("https://")
}

#[derive(Deserialize)]
pub struct LoginQuery {
    handle: String,
    redirect_uri: Option<String>,
    scope: Option<String>,
    client_id: Option<String>,
    /// Sign in again to confirm a sensitive action: the PDS is asked to
    /// prompt for a fresh login, and the callback mints a reauth token.
    #[serde(default)]
    reauth: bool,
    /// The one action a reauth sign-in confirms, such as
    /// `rotation-keys:<space id>`.
    reauth_for: Option<String>,
}

/// Whether the account's stored session still works: it is pinned to a key
/// this instance still holds (or to none), and its PDS still accepts it,
/// refreshing it if its access token has expired. A refresh token that
/// expired or was revoked fails here.
async fn kept_session_usable(state: &AppState, did: &str) -> bool {
    let key_held = match crate::auth::oauth_store::lookup_signing_kid(
        &state.db,
        state.db_backend,
        crate::auth::oauth_store::SESSIONS_TABLE,
        did,
    )
    .await
    {
        Ok(Some(kid)) => state
            .oauth
            .get_for_kid(&state.config.instance_client_id_url(), &kid)
            .is_some(),
        Ok(None) => true,
        Err(_) => false,
    };
    if !key_held {
        return false;
    }
    // Only a definite refusal of the session's tokens counts against it. A
    // timeout, a server error or an unreachable PDS says nothing about them,
    // and losing the session over one is what keeping it avoids.
    let check = async {
        let session = crate::repo::get_oauth_session(state, did).await?;
        crate::repo::pds::pds_get_json(state, &session, "com.atproto.server.getSession", &[])
            .await
            .map(|_| ())
    };
    match tokio::time::timeout(KEPT_SESSION_CHECK_TIMEOUT, check).await {
        Ok(Ok(())) | Err(_) => true,
        Ok(Err(e)) => !refuses_the_session(&e),
    }
}

/// How long a sign-in waits to learn whether a kept session still works.
const KEPT_SESSION_CHECK_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(3);

/// Whether an error resuming or using a session says its tokens are refused:
/// a refresh the authorization server turned down, or a token the PDS
/// rejects.
fn refuses_the_session(e: &AppError) -> bool {
    let text = e.to_string();
    [
        "invalid_grant",
        "invalid_token",
        "InvalidToken",
        "ExpiredToken",
        "401",
    ]
    .iter()
    .any(|marker| text.contains(marker))
}

/// Remove `space:` scopes when the user's PDS cannot serve spaces.
///
/// A handle that does not resolve, a DID document we cannot read, or a probe
/// that times out all drop the scopes and continue. Detection problems never
/// fail a login: the user gets a session without spaces instead of no session.
async fn drop_space_scopes_if_unsupported(
    state: &AppState,
    handle: &str,
    scopes: Vec<Scope>,
) -> Vec<Scope> {
    let asks_for_spaces = scopes.iter().any(is_space_scope);
    if !asks_for_spaces {
        return scopes;
    }

    let supported = space_support_for_handle(state, handle).await;
    if supported {
        return scopes;
    }

    tracing::info!(
        handle,
        "PDS does not serve spaces; dropping space: scopes from the authorization request"
    );
    scopes.into_iter().filter(|s| !is_space_scope(s)).collect()
}

fn is_space_scope(scope: &Scope) -> bool {
    match scope {
        Scope::Unknown(value) => happyview_scopes::is_space_scope(value),
        _ => false,
    }
}

/// Whether the account's PDS serves spaces. `false` on any resolution failure.
async fn space_support_for_handle(state: &AppState, handle: &str) -> bool {
    let Ok(resolved) = crate::identity::resolve_identifier(handle).await else {
        return false;
    };
    let Ok(endpoint) = crate::spaces::auth::resolve_did_service_endpoint(
        &state.http,
        &state.config.plc_url,
        &resolved.did,
    )
    .await
    else {
        return false;
    };
    crate::spaces::pds_support::get_support(state, &endpoint, false)
        .await
        .map(|s| s.supported)
        .unwrap_or(false)
}

/// Parse a whitespace-separated OAuth scope string into typed `Scope` values.
/// Known ATProto scope names are mapped to `Scope::Known`; anything else
/// (e.g. `include:*` permission set references) becomes `Scope::Unknown`.
pub fn parse_scope_string(scope_str: &str) -> Vec<Scope> {
    scope_str
        .split_whitespace()
        .map(|s| match s {
            "atproto" => Scope::Known(KnownScope::Atproto),
            "transition:generic" => Scope::Known(KnownScope::TransitionGeneric),
            "transition:chat.bsky" => Scope::Known(KnownScope::TransitionChatBsky),
            other => Scope::Unknown(other.to_string()),
        })
        .collect()
}

#[derive(Deserialize)]
pub struct CallbackQuery {
    code: String,
    state: Option<String>,
    iss: Option<String>,
}

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/login", get(login))
        .route("/callback", get(callback))
        .route("/logout", post(logout))
        .route("/me", get(me))
}

async fn login(
    State(state): State<AppState>,
    jar: SignedCookieJar<Key>,
    domain: Option<axum::extract::Extension<std::sync::Arc<crate::domain::Domain>>>,
    Query(query): Query<LoginQuery>,
) -> Result<(SignedCookieJar<Key>, Json<serde_json::Value>), AppError> {
    // Refuse to start a login flow we cannot finish securely: the session cookie
    // set by the callback is signed with the SESSION_SECRET-derived key.
    if !state.config.session_secret_secure() {
        return Err(AppError::ServerMisconfigured(
            crate::auth::COOKIE_AUTH_DISABLED_MSG.into(),
        ));
    }

    // An attach step's sign-in is started only by the admin API.
    if query
        .redirect_uri
        .as_deref()
        .is_some_and(|uri| uri.starts_with(crate::admin::identity_setup::ATTACH_REDIRECT_PREFIX))
    {
        return Err(AppError::BadRequest(
            "this sign-in can only be started from the identity settings".into(),
        ));
    }

    // A creator's own-key sign-in is started only by its own page's
    // `start`, which runs the authorization itself; never from here.
    if query
        .reauth_for
        .as_deref()
        .is_some_and(crate::spaces::owner_key::is_action)
    {
        return Err(AppError::BadRequest(
            "this sign-in can only be started from the space's identity page".into(),
        ));
    }

    // A reauth sign-in returns only to this instance's own dashboard. Checked
    // before anything reaches the network.

    if query.reauth {
        let own: Vec<String> = std::iter::once(state.config.public_url.clone())
            .chain(domain.as_ref().map(|d| d.0.url.clone()))
            .collect();
        if !crate::auth::reauth::redirect_allowed(
            query.redirect_uri.as_deref().unwrap_or(""),
            &own,
            state.config.base_path.as_deref(),
        ) {
            return Err(AppError::BadRequest(
                "a reauth sign-in must return to this instance's dashboard".into(),
            ));
        }
        if !query
            .reauth_for
            .as_deref()
            .is_some_and(crate::auth::reauth::valid_action)
        {
            return Err(AppError::BadRequest(
                "a reauth sign-in must name the action it confirms, as reauth_for".into(),
            ));
        }
    }

    if let Some(id) = query.client_id.as_deref()
        && state.oauth.get(id).is_none()
        && crate::auth::client_registry::is_key_only_client(&state.db, state.db_backend, id).await?
    {
        return Err(AppError::BadRequest(
            crate::auth::client_registry::KEY_ONLY_SIGN_IN.into(),
        ));
    }

    tracing::debug!(handle = %query.handle, redirect_uri = ?query.redirect_uri, scope = ?query.scope, "login request");

    // Use scopes from the query param if provided, otherwise fall back to the
    // settings DB. The client metadata advertises all possible scopes, but each
    // login request can ask for a subset.
    let scopes = if let Some(ref scope_str) = query.scope {
        let parsed = parse_scope_string(scope_str);
        if parsed.is_empty() {
            vec![Scope::Known(KnownScope::Atproto)]
        } else {
            parsed
        }
    } else {
        vec![Scope::Known(KnownScope::Atproto)]
    };

    // A PDS that does not implement spaces rejects an authorization request
    // carrying `space:` scopes, which fails the whole login. So unsupported
    // scopes are removed before the request is built.
    let scopes = drop_space_scopes_if_unsupported(&state, &query.handle, scopes).await;
    let scopes = login_scopes(scopes, query.reauth);

    tracing::debug!(scopes = ?scopes, client_id = ?query.client_id, "resolved oauth scopes");

    // For dashboard logins (no explicit client_id), use the domain's OAuth client
    let domain_url = domain.map(|d| d.0.url.clone());
    let effective_client_id = if query.client_id.is_some() {
        query.client_id.clone()
    } else {
        domain_url
            .as_ref()
            .map(|du| format!("{}/oauth-client-metadata.json", du.trim_end_matches('/')))
    };

    // Select the appropriate OAuth client based on client_id. Its kid is
    // kept for the callback: a key promotion while the user is at their PDS
    // must not change the key that finishes this authorization.
    let (oauth_client, authorize_kid) = state
        .oauth
        .get_or_default_with_kid(effective_client_id.as_deref());

    // Hold the authorize lock so that authorize() + take_last_state_key() are atomic.
    // This prevents concurrent logins from swapping each other's state keys.
    let _authorize_guard = state.oauth_state_store.authorize_lock.lock().await;

    let options = AuthorizeOptions {
        scopes,
        prompt: query
            .reauth
            .then_some(atrium_oauth::AuthorizeOptionPrompt::Login),
        // Carried in the sign-in's own state, which has no expiry of its own:
        // the callback knows a reauth for what it is even if the redirect row
        // has lapsed.
        state: query
            .reauth
            .then(|| query.reauth_for.as_deref().map(reauth_state))
            .flatten(),
        ..Default::default()
    };

    let url = crate::auth::atrium_panic::catch(oauth_client.authorize(&query.handle, options))
        .await
        .map_err(|panic| {
            tracing::warn!(handle = %query.handle, panic = %panic, "OAuth authorize panicked");
            AppError::BadGateway(crate::auth::atrium_panic::NO_PAR_ENDPOINT.into())
        })?
        .map_err(|e| AppError::Internal(format!("OAuth authorize failed: {e}")))?;

    // Capture the state key immediately after authorize(). We can't parse it from the URL
    // because atrium uses PAR (Pushed Authorization Requests), so the state is embedded
    // in the pushed request, not visible in the URL.
    let oauth_state = state.oauth_state_store.take_last_state_key();

    drop(_authorize_guard);

    tracing::debug!(authorize_url = %url, "authorize URL generated");

    // Store the redirect URI in the database, keyed by the OAuth state parameter.
    // This avoids third-party cookie issues when Pentaract (cross-origin) calls this endpoint.
    // Store redirect URI and client_id for the callback to use
    if query.redirect_uri.is_some()
        || effective_client_id.is_some()
        || authorize_kid.is_some()
        || query.reauth
    {
        let redirect_uri = query.redirect_uri.as_deref().unwrap_or("");
        tracing::debug!(oauth_state = ?oauth_state, redirect_uri = %redirect_uri, client_id = ?effective_client_id, "storing redirect for state");

        let stored = match oauth_state {
            Some(oauth_state) => store_login_redirect(
                &state,
                &oauth_state,
                redirect_uri,
                effective_client_id.as_deref(),
                authorize_kid.as_deref(),
                query
                    .reauth
                    .then_some(query.reauth_for.as_deref())
                    .flatten(),
            )
            .await
            .map_err(|e| format!("failed to store the sign-in's redirect: {e}")),
            None => Err("no state key captured from OAuth authorize".to_string()),
        };
        // A reauth sign-in that loses its record would finish as an
        // ordinary one, and the action it was started for would never be
        // confirmed, so it fails here instead. An ordinary sign-in only
        // loses its redirect, as before.
        if let Err(e) = stored {
            if query.reauth {
                return Err(AppError::Internal(e));
            }
            tracing::warn!(error = %e, "the redirect will be lost");
        }
    }

    Ok((jar, Json(serde_json::json!({ "url": url }))))
}

/// Start `identifier`'s sign-in as the attached account, for the admin API's
/// attach step `attach`: the scopes the attached account works with, its
/// session stored when it finishes, and the callback handing the browser to
/// [`crate::admin::identity_setup::finish_attach`].
pub(crate) async fn start_attach_sign_in(
    state: &AppState,
    identifier: &str,
    attach: &str,
) -> Result<String, AppError> {
    let client_id = state.config.instance_client_id_url();
    let (oauth_client, authorize_kid) = state.oauth.get_or_default_with_kid(Some(&client_id));
    let _authorize_guard = state.oauth_state_store.authorize_lock.lock().await;
    let options = AuthorizeOptions {
        scopes: parse_scope_string(&crate::admin::identity_setup::attached_account_scope()),
        prompt: Some(atrium_oauth::AuthorizeOptionPrompt::Login),
        state: Some(format!(
            "{}{attach}",
            crate::admin::identity_setup::ATTACH_REDIRECT_PREFIX
        )),
        ..Default::default()
    };
    let url = crate::auth::atrium_panic::catch(oauth_client.authorize(identifier, options))
        .await
        .map_err(|panic| {
            tracing::warn!(panic = %panic, "OAuth authorize panicked");
            AppError::BadGateway(crate::auth::atrium_panic::NO_PAR_ENDPOINT.into())
        })?
        .map_err(|e| {
            AppError::BadRequest(format!("couldn't start a sign-in for that account: {e}"))
        })?;
    let oauth_state = state
        .oauth_state_store
        .take_last_state_key()
        .ok_or_else(|| AppError::Internal("no state key captured from OAuth authorize".into()))?;
    drop(_authorize_guard);
    store_login_redirect(
        state,
        &oauth_state,
        &format!(
            "{}{attach}",
            crate::admin::identity_setup::ATTACH_REDIRECT_PREFIX
        ),
        Some(&client_id),
        authorize_kid.as_deref(),
        None,
    )
    .await
    .map_err(|e| AppError::Internal(format!("failed to store the sign-in: {e}")))?;
    Ok(url)
}

/// Start the sign-in a space's creator confirms adding their own key with:
/// this instance's own OAuth client, plain `atproto`, a fresh login asked
/// for, and `action` carried in the OAuth state. Answers the URL to send the
/// browser to.
pub(crate) async fn start_owner_sign_in(
    state: &AppState,
    handle: &str,
    action: &str,
) -> Result<String, AppError> {
    let client_id = state.config.instance_client_id_url();
    let (oauth_client, authorize_kid) = state.oauth.get_or_default_with_kid(Some(&client_id));
    let _authorize_guard = state.oauth_state_store.authorize_lock.lock().await;
    let options = AuthorizeOptions {
        scopes: vec![Scope::Known(KnownScope::Atproto)],
        prompt: Some(atrium_oauth::AuthorizeOptionPrompt::Login),
        state: Some(reauth_state(action)),
        ..Default::default()
    };
    let url = crate::auth::atrium_panic::catch(oauth_client.authorize(handle, options))
        .await
        .map_err(|panic| {
            tracing::warn!(panic = %panic, "OAuth authorize panicked");
            AppError::BadGateway(crate::auth::atrium_panic::NO_PAR_ENDPOINT.into())
        })?
        .map_err(|e| {
            AppError::BadRequest(format!("couldn't start a sign-in for that handle: {e}"))
        })?;
    let oauth_state = state
        .oauth_state_store
        .take_last_state_key()
        .ok_or_else(|| AppError::Internal("no state key captured from OAuth authorize".into()))?;
    drop(_authorize_guard);
    store_login_redirect(
        state,
        &oauth_state,
        "",
        Some(&client_id),
        authorize_kid.as_deref(),
        Some(action),
    )
    .await
    .map_err(|e| AppError::Internal(format!("failed to store the sign-in: {e}")))?;
    Ok(url)
}

/// What a sign-in leaves of the account's stored session once its exchange
/// is done. A reauth sign-in stored nothing, so it has nothing to keep or
/// re-pin. Otherwise a kept wider session must still be usable (one pinned
/// to a key no longer held can't be resumed, so the new session is stored
/// after all), and a session that was replaced is re-pinned to the key the
/// exchange used.
async fn settle_signed_in_session(
    state: &AppState,
    did: &str,
    kept_wider: Option<String>,
    reauthenticating: bool,
    exchange_kid: Option<&str>,
) {
    if reauthenticating {
        return;
    }
    let kept_wider = match kept_wider {
        Some(new_json) if !kept_session_usable(state, did).await => {
            let store = crate::auth::oauth_store::DbSessionStore::new(
                state.db.clone(),
                state.db_backend,
                state.config.keyring(),
            );
            if let Err(e) = store.set_json(did, &new_json).await {
                tracing::error!(did, error = %e, "failed to store the new session");
            }
            false
        }
        kept => kept.is_some(),
    };
    if !kept_wider
        && let Err(e) = crate::auth::oauth_store::repin_signing_kid(
            &state.db,
            state.db_backend,
            "happyview_oauth_sessions",
            "did",
            did,
            exchange_kid,
        )
        .await
    {
        tracing::error!(
            did,
            error = %e,
            "failed to re-pin OAuth session signing_kid after re-authorization"
        );
    }
}

/// The prefix a reauth sign-in's OAuth `state` carries its action under.
const REAUTH_STATE_PREFIX: &str = "happyview-reauth:";

fn reauth_state(action: &str) -> String {
    format!("{REAUTH_STATE_PREFIX}{action}")
}

/// The action a sign-in's OAuth `state` says it re-authenticates for.
fn reauth_from_state(app_state: Option<&str>) -> Option<String> {
    app_state
        .and_then(|s| s.strip_prefix(REAUTH_STATE_PREFIX))
        .filter(|a| crate::auth::reauth::valid_action(a))
        .map(str::to_owned)
}

/// The scopes a sign-in asks for. A reauth sign-in only proves the user is
/// present, and its session is never stored, so it asks for nothing more
/// than `atproto`.
fn login_scopes(requested: Vec<Scope>, reauth: bool) -> Vec<Scope> {
    if reauth {
        vec![Scope::Known(KnownScope::Atproto)]
    } else {
        requested
    }
}

/// Record where the sign-in started under `oauth_state` returns to, and, for
/// a reauth sign-in, the action it confirms.
async fn store_login_redirect(
    state: &AppState,
    oauth_state: &str,
    redirect_uri: &str,
    client_id: Option<&str>,
    kid: Option<&str>,
    reauth_for: Option<&str>,
) -> Result<(), sqlx::Error> {
    let now = now_rfc3339();
    let expires_at = (chrono::Utc::now() + chrono::Duration::minutes(10)).to_rfc3339();
    crate::db::query(&adapt_sql(
        "INSERT INTO happyview_auth_login_redirects (state, redirect_uri, client_id, kid, reauth, reauth_for, created_at, expires_at) VALUES (?, ?, ?, ?, ?, ?, ?, ?)",
        state.db_backend,
    ))
    .bind(oauth_state)
    .bind(redirect_uri)
    .bind(client_id)
    .bind(kid)
    .bind(i64::from(reauth_for.is_some()))
    .bind(reauth_for)
    .bind(&now)
    .bind(&expires_at)
    .execute(&state.db)
    .await
    .map(|_| ())
}

async fn callback(
    State(state): State<AppState>,
    jar: SignedCookieJar<Key>,
    Query(query): Query<CallbackQuery>,
) -> Result<Response, AppError> {
    // The callback sets the session cookie; refuse when its signing key is not
    // secure (mirrors the guard in `login`).
    if !state.config.session_secret_secure() {
        return Err(AppError::ServerMisconfigured(
            crate::auth::COOKIE_AUTH_DISABLED_MSG.into(),
        ));
    }

    tracing::debug!(state = ?query.state, "callback received");

    if let Some(ref oauth_state) = query.state {
        use crate::linked_repos::flow::PendingGrant;
        match crate::linked_repos::flow::take_pending_grant(&state, oauth_state).await? {
            PendingGrant::Grant {
                grant_id,
                origin,
                kid,
            } => {
                return linked_repo_callback(&state, &grant_id, origin, kid.as_deref(), query)
                    .await;
            }
            PendingGrant::Expired => {
                tracing::warn!(
                    state = %oauth_state,
                    "linked-repo callback arrived for an expired or already-claimed authorization"
                );
                return Ok(crate::linked_repos::flow::link_result_redirect(
                    &state, "expired", None,
                ));
            }
            PendingGrant::NotLinked => {}
        }
    }

    // Look up the redirect URI and client_id from the database before the OAuth library consumes the state
    let (redirect_url, client_id, authorize_kid, reauth_for) = if let Some(oauth_state) =
        &query.state
    {
        let sql = adapt_sql(
            "SELECT redirect_uri, client_id, kid, reauth_for FROM happyview_auth_login_redirects WHERE state = ? AND expires_at > ?",
            state.db_backend,
        );
        let now = now_rfc3339();
        // redirect_uri, client_id, kid, reauth_for
        type RedirectRow = (String, Option<String>, Option<String>, Option<String>);
        let row: Option<RedirectRow> = crate::db::query_as(&sql)
            .bind(oauth_state)
            .bind(&now)
            .fetch_optional(&state.db)
            .await
            .unwrap_or(None);

        // Clean up the row (one-time use)
        if row.is_some() {
            let delete_sql = adapt_sql(
                "DELETE FROM happyview_auth_login_redirects WHERE state = ?",
                state.db_backend,
            );
            let _ = crate::db::query(&delete_sql)
                .bind(oauth_state)
                .execute(&state.db)
                .await;
        }

        tracing::debug!(found_redirect = ?row, "redirect lookup result");
        match row {
            Some((uri, cid, kid, reauth_for)) => {
                let uri = if uri.is_empty() { None } else { Some(uri) };
                (uri, cid, kid, reauth_for)
            }
            None => (None, None, None, None),
        }
    } else {
        tracing::debug!("no state in callback query");
        (None, None, None, None)
    };

    // Use the same OAuth client that was used for authorize, and the same
    // key: the reference provider refuses a code exchange signed by another
    // key than the request was, so a promotion in between must not show.
    let (oauth_client, exchange_kid) = authorize_kid
        .as_deref()
        .and_then(|kid| {
            let url = client_id
                .clone()
                .unwrap_or_else(|| state.config.instance_client_id_url());
            state
                .oauth
                .get_for_kid(&url, kid)
                .map(|client| (client, Some(kid.to_string())))
        })
        .unwrap_or_else(|| state.oauth.get_or_default_with_kid(client_id.as_deref()));

    // Whether this sign-in re-authenticates, and for what, comes from its
    // OAuth state, which atrium consumes in the exchange below: a lapsed
    // redirect row must not turn a reauth into an ordinary sign-in.
    let oauth_app_state = match &query.state {
        Some(key) => {
            use atrium_common::store::Store;
            state
                .oauth_state_store
                .get(key)
                .await
                .ok()
                .flatten()
                .and_then(|s| s.app_state)
        }
        None => None,
    };
    let reauth_for = reauth_from_state(oauth_app_state.as_deref()).or(reauth_for);
    // An attach step's sign-in, by its OAuth state: that outlives the
    // redirect row, so a slow sign-in is still handed back as one.
    let attach_from_state = oauth_app_state
        .as_deref()
        .and_then(|s| s.strip_prefix(crate::admin::identity_setup::ATTACH_REDIRECT_PREFIX))
        .map(str::to_string);

    // A space creator's own-key sign-in is checked against the browser that
    // started it before its code is exchanged.
    if let Some(action) = reauth_for.as_deref()
        && crate::spaces::owner_key::is_action(action)
        && let Err(e) = crate::spaces::owner_key::check_binding(&state, &jar, action).await
    {
        return Ok(crate::spaces::owner_key::no_store(e.into_response()));
    }

    let params = atrium_oauth::CallbackParams {
        code: query.code,
        state: query.state,
        iss: query.iss,
    };

    // A reauth sign-in stores no session at all: the account's stored one,
    // and the key it is pinned to, stay as they were. Otherwise a sign-in
    // that grants fewer space scopes than the stored session keeps that
    // session (`keep_wider_session`), and with it the key it is pinned to.
    let reauthenticating = reauth_for.is_some();
    let (exchanged, kept_wider) = if reauthenticating {
        let exchange = async {
            let out = crate::auth::atrium_panic::catch(oauth_client.callback(params)).await;
            // Its tokens aren't needed past this point, so they're revoked
            // at the PDS, best effort. This runs inside the scope, where the
            // session atrium reads and deletes is the reauth's own, never the
            // stored one.
            if let Ok(Ok((session, _))) = &out {
                use atrium_api::agent::SessionManager;
                if let Some(sub) = session.did().await {
                    match crate::auth::atrium_panic::catch(oauth_client.revoke(&sub)).await {
                        Ok(Ok(())) => {}
                        _ => tracing::debug!("could not revoke a reauth sign-in's tokens"),
                    }
                }
            }
            out
        };
        (
            crate::auth::oauth_store::without_storing_session(exchange).await,
            None,
        )
    } else {
        crate::auth::oauth_store::keep_wider_session(crate::auth::atrium_panic::catch(
            oauth_client.callback(params),
        ))
        .await
    };
    let (session, _app_state) = exchanged
        .map_err(|panic| {
            tracing::warn!(panic = %panic, "OAuth token exchange failed");
            AppError::BadGateway(crate::auth::atrium_panic::EXCHANGE_REFUSED.into())
        })?
        .map_err(|e| AppError::Internal(format!("OAuth callback failed: {e}")))?;

    use atrium_api::agent::SessionManager;
    let did = session
        .did()
        .await
        .ok_or_else(|| AppError::Internal("no DID in OAuth session".into()))?;

    settle_signed_in_session(
        &state,
        did.as_ref(),
        kept_wider,
        reauthenticating,
        exchange_kid.as_deref(),
    )
    .await;

    // A space creator's own-key sign-in: no users-table check and no
    // dashboard session. Its page takes it from here.
    if let Some(action) = reauth_for.as_deref()
        && crate::spaces::owner_key::is_action(action)
    {
        return Ok(
            match crate::spaces::owner_key::finish_sign_in(&state, jar, action, did.as_ref()).await
            {
                Ok(response) => response,
                Err(e) => crate::spaces::owner_key::no_store(e.into_response()),
            },
        );
    }

    // An attached account's sign-in started through the admin API: its
    // session is stored above, and the browser goes back to the dashboard
    // that started it, with no HappyView session of its own.
    if let Some(attach) = attach_from_state.or_else(|| {
        redirect_url
            .as_deref()
            .and_then(|uri| uri.strip_prefix(crate::admin::identity_setup::ATTACH_REDIRECT_PREFIX))
            .map(str::to_string)
    }) {
        return Ok(
            crate::admin::identity_setup::finish_attach(&state, &attach, did.as_ref()).await,
        );
    }

    // Check if the user is authorized to access the dashboard.
    // Allow login when no users exist yet (first user will be bootstrapped as admin).
    // Also allow login for the configured attached account DID (setup attach-auth flow).
    // Otherwise, only allow users already in the users table.
    let user_count: (i64,) = crate::db::query_as("SELECT COUNT(*) FROM happyview_users")
        .fetch_one(&state.db)
        .await
        .map_err(|e| AppError::Internal(format!("user count query failed: {e}")))?;

    if user_count.0 > 0 {
        let user_exists: Option<(i32,)> = crate::db::query_as(&adapt_sql(
            "SELECT 1 FROM happyview_users WHERE did = ?",
            state.db_backend,
        ))
        .bind(did.as_ref())
        .fetch_optional(&state.db)
        .await
        .map_err(|e| AppError::Internal(format!("user lookup failed: {e}")))?;

        if user_exists.is_none() {
            // Allow login if this DID is the configured attached account (setup flow)
            let is_attached_account: Option<(i32,)> = crate::db::query_as(&adapt_sql(
                "SELECT 1 FROM happyview_service_identity WHERE attached_account_did = ?",
                state.db_backend,
            ))
            .bind(did.as_ref())
            .fetch_optional(&state.db)
            .await
            .unwrap_or(None);

            if is_attached_account.is_none() {
                // Name the refused account so the person can tell which one
                // they signed in with. Its handle is shown only when it
                // verifies both ways; a slow or failed lookup leaves just the
                // DID rather than hold the redirect.
                let handle = tokio::time::timeout(
                    std::time::Duration::from_secs(3),
                    crate::identity::resolve_verified(
                        &state.http,
                        &state.config.plc_url,
                        did.as_ref(),
                    ),
                )
                .await
                .ok()
                .and_then(Result::ok)
                .and_then(|identity| identity.handle);
                let login_url = not_authorized_url(
                    state.config.base_path.as_deref(),
                    did.as_ref(),
                    handle.as_deref(),
                    crate::auth::client_registry::is_loopback_url(&state.config.public_url),
                );
                return Ok((jar, Redirect::to(&login_url)).into_response());
            }
        }
    }

    // Signing in as the attached account to verify it: note who is doing so,
    // from the session this request still carries, so the confirm step
    // returns to that user. Only a user who may manage settings is noted.
    let jar = crate::setup::note_attach_signer(&state, jar, did.as_ref()).await;

    // Look up the client_key for the API client so we can store it in the session cookie
    // for per-client rate limiting.
    let client_key = if let Some(ref cid) = client_id {
        let sql = adapt_sql(
            "SELECT client_key FROM happyview_api_clients WHERE client_id_url = ? AND is_active = 1",
            state.db_backend,
        );
        let row: Option<(String,)> = crate::db::query_as(&sql)
            .bind(cid)
            .fetch_optional(&state.db)
            .await
            .unwrap_or(None);
        row.map(|(k,)| k)
    } else {
        None
    };

    let default_redirect = state
        .config
        .base_path
        .as_ref()
        .map(|bp| format!("{}/dashboard/", bp))
        .unwrap_or_else(|| "/dashboard/".into());
    let redirect_url = redirect_url.unwrap_or(default_redirect);
    tracing::debug!(redirect_url = %redirect_url, "redirecting after callback");
    // Minted only now, once the account is known to be a user of this
    // instance. It goes back in a cookie for the admin API alone, never in
    // the redirect, and is never logged.
    let reauth_cookie = if let Some(action) = reauth_for.as_deref() {
        let token = crate::auth::reauth::mint(&state, did.as_ref(), action).await?;
        log_event(
            &state.db,
            EventLog {
                event_type: "auth.reauthenticated".into(),
                severity: Severity::Info,
                actor_did: Some(did.as_ref().to_string()),
                subject: None,
                detail: serde_json::json!({ "for": action }),
            },
            state.db_backend,
        )
        .await;
        Some(crate::auth::reauth::cookie(
            token,
            &state.config.public_url,
            state.config.base_path.as_deref(),
        ))
    } else {
        None
    };

    // Set the session cookie. Encode did and optional client_key separated by
    // newline.
    let did_str = did.as_ref();
    let cookie_value = if let Some(ref ck) = client_key {
        format!("{did_str}\n{ck}")
    } else {
        did_str.to_string()
    };
    let session_cookie = crate::auth::session_cookie(cookie_value, &state.config.public_url);

    // Remove the legacy redirect cookie if present (old cookie-based approach)
    let jar = if jar.get(LEGACY_REDIRECT_COOKIE).is_some() {
        let mut removal = Cookie::from(LEGACY_REDIRECT_COOKIE);
        removal.set_path("/");
        removal.set_same_site(axum_extra::extract::cookie::SameSite::Lax);
        removal.set_secure(is_https(&state.config.public_url));
        jar.add(session_cookie).remove(removal)
    } else {
        jar.add(session_cookie)
    };
    let jar = match reauth_cookie {
        Some(cookie) => jar.add(cookie),
        None => jar,
    };

    Ok((jar, Redirect::to(&redirect_url)).into_response())
}

async fn linked_repo_callback(
    state: &AppState,
    grant_id: &str,
    origin: crate::linked_repos::flow::AuthOrigin,
    authorize_kid: Option<&str>,
    query: CallbackQuery,
) -> Result<Response, AppError> {
    use crate::linked_repos::flow;
    use crate::linked_repos::flow::AuthOrigin;

    let finish = |status: &str, handle: Option<&str>| -> Response {
        match origin {
            AuthOrigin::Admin if status == "success" => {
                let dashboard = format!(
                    "{}/dashboard/settings/linked-repos",
                    state.config.effective_public_url().trim_end_matches('/')
                );
                Redirect::to(&dashboard).into_response()
            }
            _ => flow::link_result_redirect(state, status, handle),
        }
    };

    let grant = match crate::linked_repos::db::get(state, grant_id).await? {
        Some(grant) => grant,
        None => return Ok(finish("gone", None)),
    };

    let (client, exchange_kid) =
        flow::client_and_kid_for_callback(state, &grant, authorize_kid).await?;

    let params = atrium_oauth::CallbackParams {
        code: query.code,
        state: query.state,
        iss: query.iss,
    };

    let (session, _app_state) = match crate::auth::atrium_panic::catch(client.callback(params))
        .await
    {
        Ok(Ok(v)) => v,
        Ok(Err(e)) => {
            tracing::warn!(%grant_id, error = %e, "linked repo OAuth callback failed");
            return Ok(finish("failed", None));
        }
        Err(panic) => {
            tracing::warn!(%grant_id, panic = %panic, "linked repo OAuth token exchange failed");
            return Ok(finish("failed", None));
        }
    };

    use atrium_api::agent::SessionManager;
    let did = session
        .did()
        .await
        .ok_or_else(|| AppError::Internal("linked repo session has no DID".into()))?
        .as_ref()
        .to_string();

    if let Err(e) = crate::auth::oauth_store::repin_signing_kid(
        &state.db,
        state.db_backend,
        crate::linked_repos::client::LINKED_SESSIONS_TABLE,
        "did",
        &did,
        exchange_kid.as_deref(),
    )
    .await
    {
        tracing::error!(
            %did,
            error = %e,
            "failed to re-pin linked-repo session signing_kid after re-authorization"
        );
    }

    if let Err(e) = flow::complete(state, grant_id, &did).await {
        if let Err(cleanup) = flow::discard_session(state, &did).await {
            tracing::error!(%did, error = %cleanup, "failed to discard refused linked-repo session");
        }
        let status = match &e {
            AppError::Conflict(_) => "already_linked",
            _ => "mismatch",
        };
        tracing::warn!(%grant_id, %did, error = %e, "linked repo completion refused");
        return Ok(finish(status, None));
    }

    match flow::invalidate_invites_for_grant(state, grant_id).await {
        Ok(n) if n > 0 => {
            tracing::debug!(%grant_id, count = n, "cleared invites for a now-linked grant")
        }
        Ok(_) => {}
        Err(e) => {
            tracing::error!(%grant_id, error = %e, "failed to clear invites after linking")
        }
    }

    Ok(finish(
        "success",
        grant.handle.as_deref().or(Some(did.as_str())),
    ))
}

async fn logout(
    State(state): State<AppState>,
    jar: SignedCookieJar<Key>,
) -> Result<SignedCookieJar<Key>, AppError> {
    if let Some(cookie) = jar.get(COOKIE_NAME) {
        let raw = cookie.value().to_string();
        let did_str = raw.split('\n').next().unwrap_or(&raw).to_string();
        if let Ok(did) = atrium_api::types::string::Did::new(did_str) {
            let _ = state.oauth.primary_client().revoke(&did).await;
        }
    }

    let jar = jar.remove(crate::auth::session_cookie(
        String::new(),
        &state.config.public_url,
    ));
    // A note left by an attached account's sign-in goes with the session.
    let jar = crate::setup::clear_attach_signer(jar);
    Ok(jar)
}

#[derive(serde::Serialize)]
struct MeResponse {
    did: String,
    is_admin: bool,
}

async fn me(
    State(state): State<AppState>,
    jar: SignedCookieJar<Key>,
) -> Result<Json<MeResponse>, AppError> {
    let cookie = jar
        .get(COOKIE_NAME)
        .ok_or(AppError::Auth("not authenticated".into()))?;
    let raw = cookie.value().to_string();
    let did = raw.split('\n').next().unwrap_or(&raw).to_string();

    let backend = state.db_backend;
    let user: Option<(i32,)> = crate::db::query_as(&adapt_sql(
        "SELECT 1 FROM happyview_users WHERE did = ?",
        backend,
    ))
    .bind(&did)
    .fetch_optional(&state.db)
    .await
    .map_err(|e| AppError::Internal(format!("user lookup failed: {e}")))?;

    Ok(Json(MeResponse {
        did,
        is_admin: user.is_some(),
    }))
}

/// Where a sign-in by an account that isn't a dashboard user is sent back
/// to: the login page, naming that account. It never says who *is* allowed.
/// `local` adds a hint for an instance reachable only from this machine,
/// such as one under `happyview dev`, where the usual cause is a project
/// whose `[instance] superadmin` is another account.
fn not_authorized_url(
    base_path: Option<&str>,
    did: &str,
    handle: Option<&str>,
    local: bool,
) -> String {
    let mut url = format!(
        "{}/login?error=not_authorized&did={}",
        base_path.unwrap_or(""),
        urlencoding::encode(did)
    );
    if let Some(handle) = handle {
        url.push_str(&format!("&handle={}", urlencoding::encode(handle)));
    }
    if local {
        url.push_str("&hint=local");
    }
    url
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn not_authorized_url_names_the_account() {
        assert_eq!(
            not_authorized_url(None, "did:plc:abc", Some("alice.test"), false),
            "/login?error=not_authorized&did=did%3Aplc%3Aabc&handle=alice.test"
        );
        assert_eq!(
            not_authorized_url(Some("/hv"), "did:plc:abc", None, false),
            "/hv/login?error=not_authorized&did=did%3Aplc%3Aabc"
        );
    }

    #[test]
    fn not_authorized_url_hints_only_on_a_local_instance() {
        assert_eq!(
            not_authorized_url(None, "did:plc:abc", None, true),
            "/login?error=not_authorized&did=did%3Aplc%3Aabc&hint=local"
        );
    }

    #[test]
    fn parse_scope_string_maps_known_scopes() {
        let scopes = parse_scope_string("atproto transition:generic transition:chat.bsky");
        assert_eq!(scopes.len(), 3);
        assert!(matches!(scopes[0], Scope::Known(KnownScope::Atproto)));
        assert!(matches!(
            scopes[1],
            Scope::Known(KnownScope::TransitionGeneric)
        ));
        assert!(matches!(
            scopes[2],
            Scope::Known(KnownScope::TransitionChatBsky)
        ));
    }

    #[test]
    fn parse_scope_string_treats_unknown_as_unknown() {
        let scopes = parse_scope_string("atproto include:games.gamesgamesgamesgames.authBasic");
        assert_eq!(scopes.len(), 2);
        assert!(matches!(scopes[0], Scope::Known(KnownScope::Atproto)));
        match &scopes[1] {
            Scope::Unknown(s) => {
                assert_eq!(s, "include:games.gamesgamesgamesgames.authBasic");
            }
            _ => panic!("expected Scope::Unknown for include: reference"),
        }
    }

    #[test]
    fn parse_scope_string_handles_extra_whitespace_and_empty_input() {
        let scopes = parse_scope_string("   atproto   \n\t  transition:generic  ");
        assert_eq!(scopes.len(), 2);
        assert!(matches!(scopes[0], Scope::Known(KnownScope::Atproto)));
        assert!(matches!(
            scopes[1],
            Scope::Known(KnownScope::TransitionGeneric)
        ));

        let empty = parse_scope_string("   \n  \t  ");
        assert!(empty.is_empty());
    }
}

#[cfg(test)]
mod space_scope_gate_tests {
    use super::*;

    fn scopes(values: &[&str]) -> Vec<Scope> {
        values
            .iter()
            .map(|v| {
                if *v == "atproto" {
                    Scope::Known(KnownScope::Atproto)
                } else {
                    Scope::Unknown((*v).to_string())
                }
            })
            .collect()
    }

    fn names(scopes: &[Scope]) -> Vec<String> {
        scopes
            .iter()
            .map(|s| match s {
                Scope::Known(KnownScope::Atproto) => "atproto".to_string(),
                Scope::Unknown(v) => v.clone(),
                other => format!("{other:?}"),
            })
            .collect()
    }

    #[test]
    fn recognises_space_scopes() {
        assert!(is_space_scope(&Scope::Unknown(
            "space:com.example.forum".into()
        )));
        assert!(is_space_scope(&Scope::Unknown(
            "space:com.example.forum?action=read".into()
        )));
        // The named form, by the Nov 12 parameter name.
        assert!(is_space_scope(&Scope::Unknown(
            "space?spaceType=com.example.forum&authority=*".into()
        )));
        // `spaces:` is HappyView's internal admin permission prefix, not an
        // OAuth scope.
        assert!(!is_space_scope(&Scope::Unknown("spaces:manage".into())));
        assert!(!is_space_scope(&Scope::Unknown(
            "repo:com.example.post".into()
        )));
        assert!(!is_space_scope(&Scope::Known(KnownScope::Atproto)));
    }

    #[test]
    fn a_reauth_sign_in_asks_only_for_atproto() {
        let requested = vec![
            Scope::Known(KnownScope::Atproto),
            Scope::Unknown("repo:*".into()),
        ];
        assert_eq!(
            super::login_scopes(requested.clone(), true),
            vec![Scope::Known(KnownScope::Atproto)]
        );
        assert_eq!(super::login_scopes(requested.clone(), false), requested);
    }

    #[test]
    fn a_reauth_is_known_from_the_sign_ins_own_state() {
        let state = super::reauth_state("export:space-1");
        assert_eq!(
            super::reauth_from_state(Some(&state)).as_deref(),
            Some("export:space-1")
        );
        assert_eq!(super::reauth_from_state(None), None);
        assert_eq!(super::reauth_from_state(Some("something-else")), None);
        assert_eq!(
            super::reauth_from_state(Some(&super::reauth_state("not an action"))),
            None
        );
    }

    #[tokio::test]
    async fn a_reauth_sign_in_leaves_the_sessions_pin_alone() {
        let state = crate::test_support::test_state_with_pool(
            crate::test_support::migrated_memory_pool().await,
        );
        crate::db::query(
            "INSERT INTO happyview_oauth_sessions (did, session_data, encrypted, signing_kid, updated_at) \
             VALUES ('did:plc:admin', '{}', 0, 'kid-old', '2026-12-01T00:00:00+00:00')",
        )
        .execute(&state.db)
        .await
        .unwrap();
        let kid = || async {
            let (kid,): (Option<String>,) = crate::db::query_as(
                "SELECT signing_kid FROM happyview_oauth_sessions WHERE did = 'did:plc:admin'",
            )
            .fetch_one(&state.db)
            .await
            .unwrap();
            kid
        };

        super::settle_signed_in_session(&state, "did:plc:admin", None, true, Some("kid-new")).await;
        assert_eq!(kid().await.as_deref(), Some("kid-old"));

        // An ordinary sign-in that replaced the session re-pins it.
        super::settle_signed_in_session(&state, "did:plc:admin", None, false, Some("kid-new"))
            .await;
        assert_eq!(kid().await.as_deref(), Some("kid-new"));
    }

    #[tokio::test]
    async fn a_failure_to_store_a_sign_ins_redirect_is_reported() {
        let state = crate::test_support::test_state_with_pool(
            crate::test_support::migrated_memory_pool().await,
        );
        super::store_login_redirect(&state, "s1", "/dashboard/", None, None, Some("export:x"))
            .await
            .unwrap();
        let (reauth, reauth_for): (i64, Option<String>) = crate::db::query_as(
            "SELECT reauth, reauth_for FROM happyview_auth_login_redirects WHERE state = 's1'",
        )
        .fetch_one(&state.db)
        .await
        .unwrap();
        assert_eq!((reauth, reauth_for.as_deref()), (1, Some("export:x")));
        // The same state twice can't be stored, and says so.
        assert!(
            super::store_login_redirect(&state, "s1", "/dashboard/", None, None, Some("export:x"))
                .await
                .is_err()
        );
    }

    #[tokio::test]
    async fn a_request_without_space_scopes_is_left_alone() {
        let state = crate::test_support::test_state_with_pool(
            crate::test_support::migrated_memory_pool().await,
        );
        let input = scopes(&["atproto", "repo:com.example.post"]);
        let out = drop_space_scopes_if_unsupported(&state, "alice.example", input.clone()).await;
        assert_eq!(names(&out), names(&input));
    }

    #[tokio::test]
    async fn space_scopes_are_dropped_when_detection_fails() {
        // An unresolvable handle drops the space scopes rather than failing the
        // login.
        let state = crate::test_support::test_state_with_pool(
            crate::test_support::migrated_memory_pool().await,
        );
        let input = scopes(&[
            "atproto",
            "space:com.example.forum",
            "space?spaceType=com.example.forum&authority=*",
            "repo:com.example.post",
        ]);
        let out = drop_space_scopes_if_unsupported(&state, "not a handle", input).await;

        assert_eq!(names(&out), vec!["atproto", "repo:com.example.post"]);
    }

    #[tokio::test]
    async fn a_kept_session_must_be_pinned_to_a_held_key() {
        let state = crate::test_support::test_state_with_pool(
            crate::test_support::migrated_memory_pool().await,
        );
        for (did, kid) in [
            ("did:plc:keptgonekid", Some("a-key-no-longer-held")),
            ("did:plc:keptnokid", None),
        ] {
            crate::db::query(
                "INSERT INTO happyview_oauth_sessions (did, session_data, signing_kid) VALUES (?, '{}', ?)",
            )
            .bind(did)
            .bind(kid)
            .execute(&state.db)
            .await
            .unwrap();
        }
        assert!(!kept_session_usable(&state, "did:plc:keptgonekid").await);
    }

    /// Only a refusal of the session's tokens makes it unusable; a PDS that
    /// can't be reached or fails says nothing about them.
    #[test]
    fn only_a_refusal_of_its_tokens_makes_a_session_unusable() {
        for refused in [
            AppError::Auth("no OAuth session for did:plc:a: invalid_grant".into()),
            AppError::Internal("PDS query failed: 401 InvalidToken".into()),
            AppError::Internal("PDS query failed: ExpiredToken".into()),
        ] {
            assert!(refuses_the_session(&refused), "{refused}");
        }
        for transient in [
            AppError::Internal(
                "PDS query failed: error sending request: connection refused".into(),
            ),
            AppError::Internal("PDS query failed: 502 Bad Gateway".into()),
        ] {
            assert!(!refuses_the_session(&transient), "{transient}");
        }
    }

    #[tokio::test]
    async fn dropping_space_scopes_never_empties_the_request() {
        let state = crate::test_support::test_state_with_pool(
            crate::test_support::migrated_memory_pool().await,
        );
        let out =
            drop_space_scopes_if_unsupported(&state, "not a handle", scopes(&["atproto"])).await;
        assert_eq!(names(&out), vec!["atproto"]);
    }
}
