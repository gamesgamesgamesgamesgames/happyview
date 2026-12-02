use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use p256::ecdsa::SigningKey;
use rand::Rng;
use sha2::{Digest, Sha256};
use uuid::Uuid;

use crate::db::{DatabaseBackend, adapt_sql, now_rfc3339};
use crate::error::AppError;
use crate::plugin::encryption::encrypt;
use crate::spaces::credential::{
    DEFAULT_CREDENTIAL_TTL_SECS, SpaceCredentialClaims, make_jti, sign_credential,
};
use crate::spaces::types::{AppAccess, MemberAccess, Policy, Space};

pub struct IssuedCredential {
    pub token: String,
    pub expires_at: String,
}

/// What the managing-app call needs: the PLC directory to find the app's
/// endpoint, and what it takes to mint the service-auth token the app requires.
///
/// Bundled rather than threaded through as separate parameters.
#[derive(Clone, Copy)]
pub struct ServiceAuthCtx<'a> {
    pub pool: &'a sqlx::AnyPool,
    pub backend: DatabaseBackend,
    pub encryption_key: &'a crate::plugin::encryption::Keyring,
    pub public_url: &'a str,
    pub plc_url: &'a str,
}

#[allow(clippy::too_many_arguments)]
pub async fn issue_credential(
    pool: &sqlx::AnyPool,
    backend: DatabaseBackend,
    http: &reqwest::Client,
    encryption_key: &crate::plugin::encryption::Keyring,
    public_url: &str,
    plc_url: &str,
    space: &Space,
    subject_did: &str,
    client_id: Option<&str>,
    authority_did: &str,
    bound_key: Option<&str>,
) -> Result<IssuedCredential, AppError> {
    issue_credential_as(
        pool,
        backend,
        http,
        encryption_key,
        public_url,
        plc_url,
        space,
        subject_did,
        client_id,
        authority_did,
        bound_key,
        crate::spaces::authority::SIGNING_KID,
        crate::spaces::UriForm::Legacy,
    )
    .await
}

/// [`issue_credential`], naming the credential's key `kid` when the space is
/// on a DID of its own: `#atproto`, or `#atproto_space`, under which the DID
/// publishes the same key for simplespace verifiers.
#[allow(clippy::too_many_arguments)]
pub async fn issue_credential_as(
    pool: &sqlx::AnyPool,
    backend: DatabaseBackend,
    http: &reqwest::Client,
    encryption_key: &crate::plugin::encryption::Keyring,
    public_url: &str,
    plc_url: &str,
    space: &Space,
    subject_did: &str,
    client_id: Option<&str>,
    authority_did: &str,
    bound_key: Option<&str>,
    kid: &str,
    // The form the credential names its space in (`sub`): the form the
    // request did, so the repo hosts it is shown to read it as they write it.
    uri_form: crate::spaces::UriForm,
) -> Result<IssuedCredential, AppError> {
    let auth_ctx = ServiceAuthCtx {
        pool,
        backend,
        encryption_key,
        public_url,
        plc_url,
    };
    // The account first, then the app, so only an account the space admits
    // learns that its app is the obstacle. A refused account is `Forbidden`;
    // a refused app is `AppNotAuthorized`.
    check_mint_policy(http, auth_ctx, space, subject_did, client_id, authority_did).await?;
    check_app_access(space, client_id).map_err(|e| AppError::XrpcError {
        status: axum::http::StatusCode::FORBIDDEN,
        code: "AppNotAuthorized",
        message: e.to_string(),
    })?;

    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs();
    let exp = now + DEFAULT_CREDENTIAL_TTL_SECS;

    let claims = SpaceCredentialClaims {
        iss: space.authority_did.clone(),
        sub: uri_form.write(&format!(
            "at://{}/space/{}/{}",
            space.did, space.type_nsid, space.skey
        )),
        iat: now,
        exp,
        jti: make_jti(),
        cnf: bound_key.map(|kid| crate::spaces::credential::Confirmation {
            kid: kid.to_string(),
        }),
    };

    // A space on its own DID signs with that DID's `#atproto` key. A space
    // this instance is authority for is verified against the `#atproto_space`
    // key in the instance's DID document. Earlier spaces are anchored on their
    // creator's DID and keep their per-space key.
    let token = if let Some(signing_key) =
        crate::spaces::authority::signing_key(pool, backend, encryption_key, &space.authority_did)
            .await?
    {
        crate::spaces::credential::sign_credential_with_kid(&claims, &signing_key, kid)?
    } else if is_instance_authority(pool, backend, public_url, space).await {
        let signing_key =
            crate::spaces::service::load_signing_key(pool, backend, encryption_key).await?;
        crate::spaces::credential::sign_credential_with_key(&claims, &signing_key)?
    } else {
        // A space on its creator's DID that has moved to that creator's PDS
        // is that PDS's to issue for. While it moves, this instance still
        // issues, as it still serves reads.
        refuse_if_delegated(pool, backend, space).await?;
        let private_jwk = get_or_create_signing_key(pool, backend, encryption_key, space).await?;
        sign_credential(&claims, &private_jwk)?
    };

    let token_hash = hex::encode(Sha256::digest(token.as_bytes()));
    store_credential_record(
        pool,
        backend,
        space,
        subject_did,
        client_id,
        &token_hash,
        &claims.jti,
        exp,
    )
    .await?;

    let expires_at = chrono::DateTime::from_timestamp(exp as i64, 0)
        .map(|dt| dt.to_rfc3339())
        .unwrap_or_default();

    Ok(IssuedCredential { token, expires_at })
}

/// The methods a space authority can ask its managing app with, newest
/// first: `checkAccess` (Nov 12), then `checkUserAccess` under
/// `managedspace` (Oct 29) and under `simplespace` (before). An app is asked
/// with the newest it answers, and each service-auth token is scoped to the
/// method it is sent with.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CheckMethod {
    Nov12,
    Oct29,
    Simplespace,
}

impl CheckMethod {
    const NEWEST_FIRST: [Self; 3] = [Self::Nov12, Self::Oct29, Self::Simplespace];

    fn nsid(self) -> &'static str {
        match self {
            Self::Nov12 => "com.atproto.managedspace.checkAccess",
            Self::Oct29 => "com.atproto.managedspace.checkUserAccess",
            Self::Simplespace => "com.atproto.simplespace.checkUserAccess",
        }
    }

    /// The query parameters for this method, or `None` when it cannot ask the
    /// question. Only `checkAccess` can ask about a read with no user (a
    /// request with no delegation token); the older methods require one.
    fn params(
        self,
        space_uri: &str,
        user_did: Option<&str>,
        client_id: Option<&str>,
        access: AccessKind,
    ) -> Option<Vec<(&'static str, String)>> {
        let mut params = vec![("space", space_uri.to_string())];
        match self {
            Self::Nov12 => {
                if let Some(user) = user_did {
                    params.push(("repo", user.to_string()));
                }
            }
            Self::Oct29 | Self::Simplespace => {
                params.push(("user", user_did?.to_string()));
                params.push(("access", access.as_str().to_string()));
            }
        }
        // Omitted for write checks: a write notification does not identify
        // the application that originated the write, so there is no client to
        // name.
        if access == AccessKind::Read
            && let Some(cid) = client_id
        {
            params.push(("clientId", cid.to_string()));
        }
        Some(params)
    }

    /// The decision an answer gives, or `None` for an answer not in the
    /// method's shape: `checkAccess` answers both `read` and `write` as
    /// booleans, the older methods `authorized`.
    fn decision(self, answer: &serde_json::Value, access: AccessKind) -> Option<bool> {
        let flag = |field: &str| answer.get(field).and_then(|v| v.as_bool());
        match self {
            Self::Nov12 => {
                let (read, write) = (flag("read")?, flag("write")?);
                Some(if access.as_str() == "read" {
                    read
                } else {
                    write
                })
            }
            Self::Oct29 | Self::Simplespace => flag("authorized"),
        }
    }
}

/// Whether an answer says the app does not implement the method asked, so
/// the next older one should be tried. A 400 counts only when it names
/// `MethodNotImplemented`, since a 400 is also how an app refuses a request
/// it understood.
fn method_not_implemented(status: reqwest::StatusCode, body: &serde_json::Value) -> bool {
    status == reqwest::StatusCode::NOT_FOUND
        || status == reqwest::StatusCode::NOT_IMPLEMENTED
        || (status == reqwest::StatusCode::BAD_REQUEST
            && body.get("error").and_then(|e| e.as_str()) == Some("MethodNotImplemented"))
}

/// Which permission a policy check is about.
///
/// `read_policy` and `write_policy` are independent and are never substituted
/// for one another: read gates whether a credential is minted, write gates
/// whether the authority tracks a writer and forwards their notifications.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AccessKind {
    Read,
    Write,
}

impl AccessKind {
    pub fn as_str(self) -> &'static str {
        match self {
            AccessKind::Read => "read",
            AccessKind::Write => "write",
        }
    }
}

/// Evaluate one policy for one user.
#[allow(clippy::too_many_arguments)]
async fn policy_allows(
    http: &reqwest::Client,
    auth_ctx: ServiceAuthCtx<'_>,
    policy: &Policy,
    space: &Space,
    subject_did: &str,
    client_id: Option<&str>,
    authority_did: &str,
    access: AccessKind,
) -> Result<bool, AppError> {
    // Proposal 0016 authorizes the authority's own account under every policy.
    // The authority here is a DID no one signs in as, and its creator stands
    // in for it.
    if subject_did == space.creator_did {
        return Ok(true);
    }
    match policy {
        Policy::Public => Ok(true),
        Policy::MemberList => {
            let member = crate::spaces::members::is_member(
                auth_ctx.pool,
                auth_ctx.backend,
                &space.id,
                subject_did,
            )
            .await?;
            Ok(match (member, access) {
                // A credential reads the whole space, so own-records-only
                // members do not qualify.
                (Some(m), AccessKind::Read) => m.can_read() && !m.restricted_to_own_records(),
                (Some(m), AccessKind::Write) => m.can_write(),
                (None, _) => false,
            })
        }
        Policy::ManagingApp { managing_app } => {
            let space_uri = format!(
                "at://{}/space/{}/{}",
                space.did, space.type_nsid, space.skey
            );
            check_user_access_with_managing_app(
                http,
                auth_ctx,
                managing_app,
                &space_uri,
                // An empty subject is a request with no delegation token.
                (!subject_did.is_empty()).then_some(subject_did),
                client_id,
                authority_did,
                access,
            )
            .await
        }
    }
}

/// Whether the authority tracks this writer and forwards their notifications,
/// per `write_policy`.
pub(crate) async fn writer_admitted(
    state: &crate::AppState,
    space: &Space,
    writer_did: &str,
) -> Result<bool, AppError> {
    let encryption_key = &state.config.keyring().ok_or_else(|| {
        AppError::Internal("TOKEN_ENCRYPTION_KEY is required for space policy checks".into())
    })?;
    let auth_ctx = ServiceAuthCtx {
        pool: &state.db,
        backend: state.db_backend,
        encryption_key,
        public_url: &state.config.public_url,
        plc_url: &state.config.plc_url,
    };
    policy_allows(
        &state.http,
        auth_ctx,
        &space.write_policy,
        space,
        writer_did,
        None,
        &space.authority_did,
        AccessKind::Write,
    )
    .await
}

/// `repo`'s read and write access to `space` under the policy stored here, as
/// a managing app answers `checkAccess` for a space another host now serves.
///
/// - The space authority's own account may read and write, as Proposal 0016
///   has under every policy. The creator, who stands in for the authority
///   while HappyView hosts the space, keeps the same access.
/// - `None` asks about a read with no user, which only a public read policy
///   allows. Write is false for it: with no account, there is no writer to
///   track, whatever the write policy.
/// - Read also needs `client_id` to pass the space's app access. Write
///   doesn't, since a write check names no client.
///
/// A stored policy that is itself delegated to a managing app is refused
/// rather than passed on: HappyView answers only for spaces whose access it
/// decides.
pub(crate) async fn managed_access(
    state: &crate::AppState,
    space: &Space,
    repo: Option<&str>,
    client_id: Option<&str>,
) -> Result<(bool, bool), AppError> {
    if matches!(space.read_policy, Policy::ManagingApp { .. })
        || matches!(space.write_policy, Policy::ManagingApp { .. })
    {
        return Err(AppError::XrpcError {
            status: axum::http::StatusCode::BAD_REQUEST,
            code: "InvalidRequest",
            message: "this space's access is decided by another managing app".into(),
        });
    }
    let encryption_key = &state.config.keyring().ok_or_else(|| {
        AppError::Internal("TOKEN_ENCRYPTION_KEY is required for space policy checks".into())
    })?;
    let auth_ctx = ServiceAuthCtx {
        pool: &state.db,
        backend: state.db_backend,
        encryption_key,
        public_url: &state.config.public_url,
        plc_url: &state.config.plc_url,
    };
    let app_allowed = check_app_access(space, client_id).is_ok();
    if repo == Some(space.authority_did.as_str()) {
        return Ok((app_allowed, true));
    }
    let subject = repo.unwrap_or_default();
    let check = |policy, access| {
        policy_allows(
            &state.http,
            auth_ctx,
            policy,
            space,
            subject,
            client_id,
            &space.authority_did,
            access,
        )
    };
    let read = check(&space.read_policy, AccessKind::Read).await? && app_allowed;
    let write = repo.is_some() && check(&space.write_policy, AccessKind::Write).await?;
    Ok((read, write))
}

/// Whether a space credential may be minted for this user, per `read_policy`.
async fn check_mint_policy(
    http: &reqwest::Client,
    auth_ctx: ServiceAuthCtx<'_>,
    space: &Space,
    subject_did: &str,
    client_id: Option<&str>,
    authority_did: &str,
) -> Result<(), AppError> {
    let granted = policy_allows(
        http,
        auth_ctx,
        &space.read_policy,
        space,
        subject_did,
        client_id,
        authority_did,
        AccessKind::Read,
    )
    .await?;
    if granted { Ok(()) } else { Err(refused()) }
}

/// Ask a managing app whether `user_did` may read or write the space, with
/// the newest method it answers (see [`CheckMethod`]). `None` asks about a
/// read with no user, which only `checkAccess` can express; an app that
/// answers only an older method is taken to refuse it, as those revisions
/// did.
#[allow(clippy::too_many_arguments)]
async fn check_user_access_with_managing_app(
    http: &reqwest::Client,
    auth_ctx: ServiceAuthCtx<'_>,
    managing_app: &str,
    space_uri: &str,
    user_did: Option<&str>,
    client_id: Option<&str>,
    authority_did: &str,
    access: AccessKind,
) -> Result<bool, AppError> {
    // The managing app is a service identifier; its fragment names the service
    // entry to call, and a bare DID means the account's PDS.
    let endpoint = resolve_service_identifier(http, auth_ctx.plc_url, managing_app)
        .await
        .ok_or_else(|| {
            upstream_failure(format!(
                "could not resolve the managing app {managing_app} to an endpoint"
            ))
        })?;

    // Every check starts from the newest method rather than one remembered,
    // so an app that upgrades is asked its new way at once. An app on an
    // earlier revision costs one unanswered request per method it lacks.
    for method in &CheckMethod::NEWEST_FIRST {
        // `checkAccess` names the space as `at:space/`, as Proposal 0016 has
        // since Nov 24, 2026, and once more as `at://…/space/…` if the app
        // refuses that request as malformed or denies it: an app written
        // before the change may not recognise the space in the new form. The
        // older methods predate `at:space/`.
        let forms: &[crate::spaces::UriForm] = match method {
            CheckMethod::Nov12 => &[
                crate::spaces::UriForm::AtSpace,
                crate::spaces::UriForm::Legacy,
            ],
            CheckMethod::Oct29 | CheckMethod::Simplespace => &[crate::spaces::UriForm::Legacy],
        };
        let mut answer = None;
        for (i, form) in forms.iter().enumerate() {
            let space = form.write(space_uri);
            let Some(params) = method.params(&space, user_did, client_id, access) else {
                return Ok(false);
            };
            match ask_managing_app(
                http,
                auth_ctx,
                &endpoint,
                managing_app,
                authority_did,
                *method,
                &params,
            )
            .await
            {
                Err(AppError::XrpcError { message, .. })
                    if i + 1 < forms.len() && message.ends_with(" with 400 Bad Request") =>
                {
                    continue;
                }
                // The earlier form was refused or denied; this form's failure
                // leaves that answer standing.
                Err(_) if answer.is_some() => break,
                other => {
                    let this = other?;
                    // Only a decision replaces the earlier form's denial: an
                    // app that doesn't implement the method in this form, or
                    // refuses it, leaves that denial final, rather than
                    // sending the check on to an older method.
                    if answer.is_some() && !matches!(this, Answer::Decided(_)) {
                        break;
                    }
                    let denied = matches!(&this, Answer::Decided(a)
                        if method.decision(a, access) == Some(false));
                    answer = Some(this);
                    if denied && i + 1 < forms.len() {
                        continue;
                    }
                    break;
                }
            }
        }
        let Some(answer) = answer else {
            unreachable!("the last form's answer always breaks the loop")
        };
        match answer {
            Answer::Decided(answer) => {
                return method.decision(&answer, access).ok_or_else(|| {
                    upstream_failure(format!(
                        "the managing app {managing_app} sent a {} answer without its decision",
                        method.nsid()
                    ))
                });
            }
            Answer::Refused => return Ok(false),
            Answer::NotImplemented => continue,
        }
    }
    Err(upstream_failure(format!(
        "the managing app {managing_app} implements none of {}",
        CheckMethod::NEWEST_FIRST.map(CheckMethod::nsid).join(", ")
    )))
}

/// How long a managing app has to answer, as the reference space host allows.
const MANAGING_APP_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(10);

/// A managing app that couldn't be reached, timed out, failed, or answered
/// outside its method's shape. The check fails as an upstream failure rather
/// than a denial, so nothing is decided on it.
fn upstream_failure(message: String) -> AppError {
    AppError::XrpcError {
        status: axum::http::StatusCode::BAD_GATEWAY,
        code: "UpstreamFailure",
        message,
    }
}

/// A managing app's answer to one method.
enum Answer {
    Decided(serde_json::Value),
    /// It refused the check, or our authentication. A denial, not an error.
    Refused,
    /// It does not implement the method.
    NotImplemented,
}

async fn ask_managing_app(
    http: &reqwest::Client,
    auth_ctx: ServiceAuthCtx<'_>,
    endpoint: &str,
    managing_app: &str,
    authority_did: &str,
    method: CheckMethod,
    params: &[(&'static str, String)],
) -> Result<Answer, AppError> {
    let nsid = method.nsid();
    let url = format!("{}/xrpc/{nsid}", endpoint.trim_end_matches('/'));

    // The lexicon requires service auth from the authority, and the reference
    // managing app verifies it and rejects anything without one. `aud` is the
    // managing app's service identifier and `lxm` pins the token to this single
    // method.
    let token = match crate::spaces::authority::mint_service_auth(
        auth_ctx.pool,
        auth_ctx.backend,
        auth_ctx.encryption_key,
        authority_did,
        managing_app,
        nsid,
    )
    .await?
    {
        Some(token) => token,
        None => {
            // The managing app expects the space authority as `iss`. A space
            // created before space DIDs existed can be signed for only when its
            // authority is this instance, so fail rather than send a token the
            // app will reject as the wrong issuer.
            let instance_did = crate::auth::service_auth::instance_did(
                auth_ctx.pool,
                auth_ctx.backend,
                auth_ctx.public_url,
            )
            .await?;
            if instance_did != authority_did {
                return Err(AppError::Internal(format!(
                    "cannot authenticate a managing-app check for authority {authority_did}: \
                     this instance signs as {instance_did}"
                )));
            }
            crate::auth::service_auth::mint_service_auth(
                auth_ctx.pool,
                auth_ctx.backend,
                auth_ctx.encryption_key,
                auth_ctx.public_url,
                managing_app,
                nsid,
            )
            .await?
        }
    };

    let resp = http
        .get(&url)
        .query(params)
        .bearer_auth(&token)
        .timeout(MANAGING_APP_TIMEOUT)
        .send()
        .await
        .map_err(|e| {
            // The transport error can name the app's endpoint; it goes to the
            // log, not to the caller.
            tracing::warn!(managing_app, error = %e, "could not reach the managing app");
            upstream_failure(format!(
                "the managing app {managing_app} could not be reached"
            ))
        })?;
    let status = resp.status();

    // A managing app refusing is a denial, not an error. This also covers our
    // own auth being rejected, hence the warn.
    if status == reqwest::StatusCode::FORBIDDEN || status == reqwest::StatusCode::UNAUTHORIZED {
        tracing::warn!(
            %status,
            managing_app,
            method = nsid,
            "managing app refused the access check; this is a denial, but check service auth"
        );
        return Ok(Answer::Refused);
    }

    let body = resp.bytes().await.unwrap_or_default();
    let json: Option<serde_json::Value> = serde_json::from_slice(&body).ok();
    if method_not_implemented(status, json.as_ref().unwrap_or(&serde_json::Value::Null)) {
        return Ok(Answer::NotImplemented);
    }

    // Anything else is the managing app failing to answer, not a decision:
    // an upstream error, never one of ours.
    if !status.is_success() {
        return Err(upstream_failure(format!(
            "the managing app {managing_app} answered {nsid} with {status}"
        )));
    }
    json.map(Answer::Decided).ok_or_else(|| {
        tracing::warn!(managing_app, "the managing app's answer is unreadable");
        upstream_failure(format!(
            "the managing app {managing_app} sent an unreadable {nsid} answer"
        ))
    })
}

/// Resolve a DID's `#atproto_pds` service endpoint from its DID document.
///
/// Shared with the login flow, which needs a PDS endpoint before it can ask
/// whether that PDS serves spaces.
pub(crate) async fn resolve_did_service_endpoint(
    http: &reqwest::Client,
    plc_url: &str,
    did: &str,
) -> Result<String, AppError> {
    find_service(
        &fetch_did_services(http, plc_url, did).await?,
        did,
        "atproto_pds",
    )
    .ok_or_else(|| AppError::Internal(format!("no #atproto_pds service in DID doc for {did}")))
}

/// Resolve a service identifier, a DID with an optional service fragment such
/// as `did:web:syncer.example#atproto_space_syncer`, to its endpoint. A bare DID
/// names an account, which is served by its PDS.
///
/// `None` when the DID does not resolve or publishes no such service.
pub(crate) async fn resolve_service_identifier(
    http: &reqwest::Client,
    plc_url: &str,
    service: &str,
) -> Option<String> {
    let (did, fragment) = service.split_once('#').unwrap_or((service, "atproto_pds"));
    match fetch_did_services(http, plc_url, did).await {
        Ok(services) => find_service(&services, did, fragment),
        Err(e) => {
            tracing::warn!(service, error = %e, "could not resolve service identifier");
            None
        }
    }
}

/// Whether `did`'s document lists a service endpoint with the same origin
/// (scheme, host and port) as `endpoint`. A fragment on `did` is ignored. Any
/// resolution failure, or an endpoint that isn't a URL, answers `false`.
pub(crate) async fn did_lists_endpoint_origin(
    http: &reqwest::Client,
    plc_url: &str,
    did: &str,
    endpoint: &str,
) -> bool {
    let did = did.split_once('#').map_or(did, |(did, _)| did);
    let Some(wanted) = endpoint_origin(endpoint) else {
        return false;
    };
    match fetch_did_services(http, plc_url, did).await {
        Ok(services) => services
            .iter()
            .any(|(_, listed)| endpoint_origin(listed).as_ref() == Some(&wanted)),
        Err(e) => {
            tracing::warn!(did, error = %e, "could not resolve a DID to check a webhook endpoint");
            false
        }
    }
}

/// The origin of a URL, or `None` when it isn't one with a host.
fn endpoint_origin(url: &str) -> Option<url::Origin> {
    let origin = url::Url::parse(url).ok()?.origin();
    origin.is_tuple().then_some(origin)
}

/// A service entry's id may be relative (`#frag`) or carry the DID.
fn find_service(services: &[(String, String)], did: &str, fragment: &str) -> Option<String> {
    let relative = format!("#{fragment}");
    let absolute = format!("{did}#{fragment}");
    services
        .iter()
        .find(|(id, _)| *id == relative || *id == absolute)
        .map(|(_, endpoint)| endpoint.clone())
}

/// The `(id, serviceEndpoint)` pairs in a DID's document.
async fn fetch_did_services(
    http: &reqwest::Client,
    plc_url: &str,
    did: &str,
) -> Result<Vec<(String, String)>, AppError> {
    let url = if did.starts_with("did:plc:") {
        format!("{}/{did}", plc_url.trim_end_matches('/'))
    } else if did.starts_with("did:web:") {
        let identifier = did.strip_prefix("did:web:").unwrap();
        let mut segments = identifier.split(':');
        let host = segments.next().unwrap();
        let path_segments: Vec<&str> = segments.collect();
        if path_segments.is_empty() {
            format!("https://{host}/.well-known/did.json")
        } else {
            format!("https://{host}/{}/did.json", path_segments.join("/"))
        }
    } else {
        return Err(AppError::BadRequest(format!(
            "unsupported DID method: {did}"
        )));
    };

    #[derive(serde::Deserialize)]
    struct DidDoc {
        #[serde(default)]
        service: Vec<DidService>,
    }
    #[derive(serde::Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct DidService {
        id: String,
        service_endpoint: String,
    }

    let resp = http
        .get(&url)
        .send()
        .await
        .map_err(|e| AppError::Internal(format!("DID resolution failed for {did}: {e}")))?;

    if !resp.status().is_success() {
        return Err(AppError::Internal(format!(
            "DID resolution returned {} for {did}",
            resp.status()
        )));
    }

    let doc: DidDoc = resp
        .json()
        .await
        .map_err(|e| AppError::Internal(format!("invalid DID document for {did}: {e}")))?;

    Ok(doc
        .service
        .into_iter()
        .map(|s| (s.id, s.service_endpoint))
        .collect())
}

pub fn check_app_access(space: &Space, attested_client_id: Option<&str>) -> Result<(), AppError> {
    match &space.app_access {
        AppAccess::Open => Ok(()),
        AppAccess::AllowList { allowed } => {
            let client_id = attested_client_id
                .ok_or_else(|| AppError::Auth("space requires client attestation".into()))?;
            if allowed.iter().any(|id| id == client_id) {
                Ok(())
            } else {
                Err(AppError::Forbidden(
                    "this app is not authorized to access this space".into(),
                ))
            }
        }
    }
}

/// The key this instance's credentials for a space verify against. Read-only:
/// a space with no key has minted no credentials.
pub(crate) async fn space_verifying_key(
    pool: &sqlx::AnyPool,
    backend: DatabaseBackend,
    encryption_key: &crate::plugin::encryption::Keyring,
    public_url: &str,
    space: &Space,
) -> Result<crate::spaces::commit::SpaceVerifyingKey, AppError> {
    if let Some(signing_key) =
        crate::spaces::authority::signing_key(pool, backend, encryption_key, &space.authority_did)
            .await?
    {
        return Ok(crate::spaces::commit::SpaceVerifyingKey::P256(
            *signing_key.verifying_key(),
        ));
    }
    if is_instance_authority(pool, backend, public_url, space).await {
        let method =
            crate::verification_methods::get_method_by_fragment(pool, backend, "#atproto_space")
                .await?
                .ok_or_else(|| AppError::Auth("this instance has no #atproto_space key".into()))?;
        return crate::spaces::credential::multikey_to_space_key(&method.public_key_multibase);
    }

    // Credentials this instance issued for a space since moved to its
    // creator's PDS are no longer honoured here.
    refuse_if_delegated(pool, backend, space).await?;
    let row: Option<(Vec<u8>,)> = crate::db::query_as(&adapt_sql(
        "SELECT signing_key_enc FROM happyview_space_dids WHERE space_id = ?",
        backend,
    ))
    .bind(&space.id)
    .fetch_optional(pool)
    .await
    .map_err(|e| AppError::Internal(format!("failed to look up space signing key: {e}")))?;
    let (encrypted,) =
        row.ok_or_else(|| AppError::Auth("this space has issued no credentials".into()))?;
    let decrypted = encryption_key
        .decrypt(&encrypted)
        .map_err(|e| AppError::Internal(format!("failed to decrypt signing key: {e}")))?;
    let jwk: serde_json::Value = serde_json::from_slice(&decrypted)
        .map_err(|e| AppError::Internal(format!("failed to parse signing key: {e}")))?;
    let d = jwk["d"]
        .as_str()
        .and_then(|d| URL_SAFE_NO_PAD.decode(d).ok())
        .ok_or_else(|| AppError::Internal("space signing key missing d parameter".into()))?;
    let signing_key = SigningKey::from_slice(&d)
        .map_err(|e| AppError::Internal(format!("invalid space signing key: {e}")))?;
    Ok(crate::spaces::commit::SpaceVerifyingKey::P256(
        *signing_key.verifying_key(),
    ))
}

async fn refuse_if_delegated(
    pool: &sqlx::AnyPool,
    backend: DatabaseBackend,
    space: &Space,
) -> Result<(), AppError> {
    if crate::spaces::hosting::of(pool, backend, &space.id).await?
        == crate::spaces::hosting::Hosting::Delegated
    {
        return Err(crate::spaces::authority::space_delegated());
    }
    Ok(())
}

pub(crate) async fn is_instance_authority(
    pool: &sqlx::AnyPool,
    backend: DatabaseBackend,
    public_url: &str,
    space: &Space,
) -> bool {
    crate::auth::service_auth::instance_did(pool, backend, public_url)
        .await
        .is_ok_and(|did| did == space.authority_did)
}

async fn get_or_create_signing_key(
    pool: &sqlx::AnyPool,
    backend: DatabaseBackend,
    encryption_key: &crate::plugin::encryption::Keyring,
    space: &Space,
) -> Result<serde_json::Value, AppError> {
    let sql = adapt_sql(
        "SELECT signing_key_enc FROM happyview_space_dids WHERE space_id = ?",
        backend,
    );
    let row: Option<(Vec<u8>,)> = crate::db::query_as(&sql)
        .bind(&space.id)
        .fetch_optional(pool)
        .await
        .map_err(|e| AppError::Internal(format!("failed to look up space signing key: {e}")))?;

    if let Some((encrypted,)) = row {
        let decrypted = encryption_key
            .decrypt(&encrypted)
            .map_err(|e| AppError::Internal(format!("failed to decrypt signing key: {e}")))?;
        let jwk: serde_json::Value = serde_json::from_slice(&decrypted)
            .map_err(|e| AppError::Internal(format!("failed to parse signing key: {e}")))?;
        return Ok(jwk);
    }

    let keypair = generate_space_keypair()?;
    let key_bytes = serde_json::to_vec(&keypair.private_jwk)
        .map_err(|e| AppError::Internal(format!("failed to serialize signing key: {e}")))?;
    let encrypted_signing = encrypt(encryption_key.current(), &key_bytes)
        .map_err(|e| AppError::Internal(format!("failed to encrypt signing key: {e}")))?;

    // Rotation key is a separate keypair for recovery
    let rotation_keypair = generate_space_keypair()?;
    let rotation_bytes = serde_json::to_vec(&rotation_keypair.private_jwk)
        .map_err(|e| AppError::Internal(format!("failed to serialize rotation key: {e}")))?;
    let encrypted_rotation = encrypt(encryption_key.current(), &rotation_bytes)
        .map_err(|e| AppError::Internal(format!("failed to encrypt rotation key: {e}")))?;

    let now = now_rfc3339();
    let insert_sql = adapt_sql(
        "INSERT INTO happyview_space_dids (id, did, space_id, signing_key_enc, rotation_key_enc, created_by, created_at) VALUES (?, ?, ?, ?, ?, ?, ?)",
        backend,
    );

    crate::db::query(&insert_sql)
        .bind(Uuid::new_v4().to_string())
        .bind(&space.did)
        .bind(&space.id)
        .bind(&encrypted_signing)
        .bind(&encrypted_rotation)
        .bind(&space.authority_did)
        .bind(&now)
        .execute(pool)
        .await
        .map_err(|e| AppError::Internal(format!("failed to store space signing key: {e}")))?;

    Ok(keypair.private_jwk)
}

struct SpaceKeypair {
    private_jwk: serde_json::Value,
}

fn generate_space_keypair() -> Result<SpaceKeypair, AppError> {
    let mut rng_bytes = [0u8; 32];
    rand::rng().fill_bytes(&mut rng_bytes);

    let signing_key = SigningKey::from_slice(&rng_bytes[..])
        .map_err(|e| AppError::Internal(format!("failed to generate signing key: {e}")))?;

    let verifying_key = signing_key.verifying_key();
    let public_point = verifying_key.to_sec1_point(false);

    let x_bytes = public_point
        .x()
        .ok_or_else(|| AppError::Internal("missing x coordinate".into()))?;
    let y_bytes = public_point
        .y()
        .ok_or_else(|| AppError::Internal("missing y coordinate".into()))?;

    let x_b64 = URL_SAFE_NO_PAD.encode(x_bytes);
    let y_b64 = URL_SAFE_NO_PAD.encode(y_bytes);
    let d_b64 = URL_SAFE_NO_PAD.encode(rng_bytes);

    let private_jwk = serde_json::json!({
        "kty": "EC",
        "crv": "P-256",
        "x": x_b64,
        "y": y_b64,
        "d": d_b64,
    });

    Ok(SpaceKeypair { private_jwk })
}

/// Record an issued credential, in a transaction that reads the space again
/// under a share lock on its row and checks the subject is still admitted
/// before the insert.
///
/// Member changes and policy updates take the same row for update, so they
/// and the insert are ordered: a member change that commits first is seen
/// here, and one that commits after finds this credential and revokes it.
/// A member list is checked again in full ([`members::is_member_locked`]).
/// A managing app's answer can't be asked again under the lock (it is a
/// network call), so it stands as long as the space still names that app.
/// The app access rules are checked again too. A refusal is `Forbidden`
/// or `AppNotAuthorized`, as the first check's would be.
///
/// [`members::is_member_locked`]: crate::spaces::members::is_member_locked
#[allow(clippy::too_many_arguments)]
async fn store_credential_record(
    pool: &sqlx::AnyPool,
    backend: DatabaseBackend,
    checked: &Space,
    issued_to: &str,
    client_id: Option<&str>,
    token_hash: &str,
    jti: &str,
    expires_at_epoch: u64,
) -> Result<(), AppError> {
    let now = now_rfc3339();
    let expires_at = chrono::DateTime::from_timestamp(expires_at_epoch as i64, 0)
        .map(|dt| dt.to_rfc3339())
        .unwrap_or_default();

    let lock = match backend {
        DatabaseBackend::Postgres => " FOR SHARE",
        DatabaseBackend::Sqlite => "",
    };
    let insert = adapt_sql(
        "INSERT INTO happyview_space_credentials (id, space_id, issued_to, token_hash, jti, expires_at, created_at) VALUES (?, ?, ?, ?, ?, ?, ?)",
        backend,
    );
    crate::db::retry_on_busy(|| async {
        let mut tx = crate::db::begin_write(pool, backend).await?;
        let current =
            crate::spaces::db::get_space_locked(&mut *tx, backend, &checked.id, lock).await;
        let current = match current {
            Ok(Some(space)) => space,
            Ok(None) => return Ok(Err(refused())),
            Err(e) => return Ok(Err(e)),
        };
        match still_admitted(&mut tx, backend, checked, &current, issued_to, client_id).await {
            Ok(()) => {}
            Err(e) => return Ok(Err(e)),
        }
        crate::db::query(&insert)
            .bind(Uuid::new_v4().to_string())
            .bind(&checked.id)
            .bind(issued_to)
            .bind(token_hash)
            .bind(jti)
            .bind(&expires_at)
            .bind(&now)
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
        Ok(Ok(()))
    })
    .await
    .map_err(|e| AppError::Internal(format!("failed to store credential record: {e}")))?
}

/// The refusal [`check_mint_policy`] gives, so a refusal under the lock reads
/// the same.
fn refused() -> AppError {
    AppError::Forbidden("managing app denied access to this space".into())
}

/// Whether a member list admits a member with `access` (as resolved, through
/// delegation entries too) to a credential: whole-space read access. The
/// creator is admitted apart from this.
pub(crate) fn member_list_admits(access: Option<MemberAccess>) -> bool {
    access.is_some_and(|m| m.can_read() && !m.restricted_to_own_records())
}

/// Whether `subject_did` is still admitted to read `current`, the space as
/// read again under its row lock, having been admitted to `checked`.
async fn still_admitted(
    tx: &mut sqlx::Transaction<'static, sqlx::Any>,
    backend: DatabaseBackend,
    checked: &Space,
    current: &Space,
    subject_did: &str,
    client_id: Option<&str>,
) -> Result<(), AppError> {
    // The creator stands in for the authority under every policy.
    let admitted = subject_did == current.creator_did
        || match &current.read_policy {
            Policy::Public => true,
            Policy::MemberList => member_list_admits(
                crate::spaces::members::is_member_locked(
                    &mut *tx,
                    backend,
                    &current.id,
                    subject_did,
                )
                .await?,
            ),
            // The app's answer was about the app the space named then.
            Policy::ManagingApp { .. } => current.read_policy == checked.read_policy,
        };
    if !admitted {
        return Err(refused());
    }
    check_app_access(current, client_id).map_err(|e| AppError::XrpcError {
        status: axum::http::StatusCode::FORBIDDEN,
        code: "AppNotAuthorized",
        message: e.to_string(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::spaces::types::{AppAccess, MemberAccess, Policy, Space, SpaceConfig};

    fn test_space(app_access: AppAccess) -> Space {
        Space {
            id: "test-space".into(),
            did: "did:plc:owner".into(),
            authority_did: "did:plc:owner".into(),
            creator_did: "did:plc:owner".into(),
            type_nsid: "com.example.forum".into(),
            skey: "main".into(),
            display_name: None,
            description: None,
            read_policy: Policy::MemberList,
            write_policy: Policy::MemberList,
            app_access,
            config: SpaceConfig::default(),
            revision: None,
            created_at: String::new(),
            updated_at: String::new(),
        }
    }

    #[test]
    fn app_access_open_allows_any() {
        let space = test_space(AppAccess::Open);
        assert!(check_app_access(&space, Some("any-app")).is_ok());
    }

    #[test]
    fn app_access_allowlist_permits_listed() {
        let space = test_space(AppAccess::AllowList {
            allowed: vec!["good-app".into()],
        });
        assert!(check_app_access(&space, Some("good-app")).is_ok());
        assert!(check_app_access(&space, Some("other-app")).is_err());
    }

    #[test]
    fn app_access_allowlist_requires_client_id() {
        let space = test_space(AppAccess::AllowList { allowed: vec![] });
        assert!(check_app_access(&space, None).is_err());
    }

    #[test]
    fn app_access_open_allows_none_client_id() {
        let space = test_space(AppAccess::Open);
        assert!(check_app_access(&space, None).is_ok());
    }

    #[test]
    fn app_access_empty_allowlist_rejects() {
        let space = test_space(AppAccess::AllowList { allowed: vec![] });
        assert!(check_app_access(&space, Some("any-client")).is_err());
    }

    #[tokio::test]
    async fn a_did_plc_endpoint_is_resolved_through_the_configured_directory() {
        use wiremock::matchers::{method, path};
        use wiremock::{Mock, MockServer, ResponseTemplate};

        let plc = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/did:plc:resolveme"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "id": "did:plc:resolveme",
                "service": [{
                    "id": "#atproto_pds",
                    "type": "AtprotoPersonalDataServer",
                    "serviceEndpoint": "http://pds.test",
                }],
            })))
            .expect(1)
            .mount(&plc)
            .await;

        let endpoint =
            resolve_did_service_endpoint(&reqwest::Client::new(), &plc.uri(), "did:plc:resolveme")
                .await
                .expect("resolves");
        assert_eq!(endpoint, "http://pds.test");
    }

    async fn mint_for_member(access: MemberAccess) -> Result<IssuedCredential, AppError> {
        let pool = crate::test_support::migrated_memory_pool().await;
        let backend = DatabaseBackend::Sqlite;
        let mut space = test_space(AppAccess::Open);
        space.id = uuid::Uuid::new_v4().to_string();
        crate::spaces::db::create_space(&pool, backend, &space)
            .await
            .unwrap();
        crate::spaces::db::add_member(
            &pool,
            backend,
            &crate::spaces::types::SpaceMember {
                id: uuid::Uuid::new_v4().to_string(),
                space_id: space.id.clone(),
                did: "did:plc:member".into(),
                access,
                is_delegation: false,
                granted_by: None,
                created_at: now_rfc3339(),
            },
        )
        .await
        .unwrap();

        issue_credential(
            &pool,
            backend,
            &reqwest::Client::new(),
            &crate::plugin::encryption::Keyring::from(crate::test_support::TEST_ENCRYPTION_KEY),
            "http://happyview.test",
            "http://plc.test",
            &space,
            "did:plc:member",
            None,
            &space.authority_did,
            None,
        )
        .await
    }

    #[tokio::test]
    async fn member_list_mints_for_a_reader() {
        assert!(mint_for_member(MemberAccess::READ).await.is_ok());
    }

    #[tokio::test]
    async fn credentials_last_ten_minutes() {
        let issued = mint_for_member(MemberAccess::READ).await.unwrap();
        let claims: crate::spaces::credential::SpaceCredentialClaims = serde_json::from_slice(
            &URL_SAFE_NO_PAD
                .decode(issued.token.split('.').nth(1).unwrap())
                .unwrap(),
        )
        .unwrap();
        assert_eq!(claims.exp - claims.iat, 600);
    }

    #[tokio::test]
    async fn member_list_refuses_a_write_only_member() {
        let write_only = MemberAccess {
            read: false,
            write: true,
            read_self: false,
        };
        assert!(matches!(
            mint_for_member(write_only).await,
            Err(AppError::Forbidden(_))
        ));
    }

    #[tokio::test]
    async fn member_list_refuses_an_own_records_only_member() {
        // A credential reads the whole space, which is more than read_self grants.
        assert!(matches!(
            mint_for_member(MemberAccess::READ_SELF).await,
            Err(AppError::Forbidden(_))
        ));
    }

    #[tokio::test]
    async fn credentials_for_this_instances_spaces_verify_against_its_published_key() {
        const INSTANCE_DID: &str = "did:plc:happyviewinstance";
        let pool = crate::test_support::migrated_memory_pool().await;
        let backend = DatabaseBackend::Sqlite;
        let key = crate::test_support::TEST_ENCRYPTION_KEY;
        crate::service_identity::upsert_identity(
            &pool,
            backend,
            &crate::service_identity::IdentityMode::DidPlc,
            Some(INSTANCE_DID),
            None,
            None,
            None,
        )
        .await
        .unwrap();
        let published =
            crate::verification_methods::ensure_atproto_space_method(&pool, backend, &key)
                .await
                .unwrap();

        let mut space = test_space(AppAccess::Open);
        space.id = uuid::Uuid::new_v4().to_string();
        space.did = INSTANCE_DID.into();
        space.authority_did = INSTANCE_DID.into();
        space.read_policy = Policy::Public;
        crate::spaces::db::create_space(&pool, backend, &space)
            .await
            .unwrap();

        let issued = issue_credential(
            &pool,
            backend,
            &reqwest::Client::new(),
            &crate::plugin::encryption::Keyring::from(key),
            "http://happyview.test",
            "http://plc.test",
            &space,
            "did:plc:reader",
            None,
            &space.authority_did,
            None,
        )
        .await
        .unwrap();

        let verifying =
            crate::spaces::credential::multikey_to_space_key(&published.public_key_multibase)
                .unwrap();
        let claims =
            crate::spaces::credential::verify_credential_with_key(&issued.token, &verifying)
                .expect("credential should verify against the published #atproto_space key");
        assert_eq!(claims.iss, INSTANCE_DID);
    }

    #[tokio::test]
    async fn member_list_refuses_a_non_member() {
        let pool = crate::test_support::migrated_memory_pool().await;
        let mut space = test_space(AppAccess::Open);
        space.id = uuid::Uuid::new_v4().to_string();
        crate::spaces::db::create_space(&pool, DatabaseBackend::Sqlite, &space)
            .await
            .unwrap();
        let result = issue_credential(
            &pool,
            DatabaseBackend::Sqlite,
            &reqwest::Client::new(),
            &crate::plugin::encryption::Keyring::from(crate::test_support::TEST_ENCRYPTION_KEY),
            "http://happyview.test",
            "http://plc.test",
            &space,
            "did:plc:stranger",
            None,
            &space.authority_did,
            None,
        )
        .await;
        assert!(matches!(result, Err(AppError::Forbidden(_))));
    }

    /// The account is weighed before the app: one the space does not admit
    /// is refused as an account, whatever app it comes through, and only one
    /// it admits is told the app is not allowed.
    #[tokio::test]
    async fn the_account_is_weighed_before_the_app() {
        let pool = crate::test_support::migrated_memory_pool().await;
        let mut space = test_space(AppAccess::AllowList {
            allowed: vec!["good-app".into()],
        });
        space.id = uuid::Uuid::new_v4().to_string();
        crate::spaces::db::create_space(&pool, DatabaseBackend::Sqlite, &space)
            .await
            .unwrap();
        let issue = |subject: String| {
            let (pool, space) = (pool.clone(), space.clone());
            async move {
                issue_credential(
                    &pool,
                    DatabaseBackend::Sqlite,
                    &reqwest::Client::new(),
                    &crate::plugin::encryption::Keyring::from(
                        crate::test_support::TEST_ENCRYPTION_KEY,
                    ),
                    "http://happyview.test",
                    "http://plc.test",
                    &space,
                    &subject,
                    Some("other-app"),
                    &space.authority_did,
                    None,
                )
                .await
            }
        };

        let stranger = issue("did:plc:stranger".into()).await;
        assert!(
            matches!(stranger, Err(AppError::Forbidden(_))),
            "{:?}",
            stranger.err()
        );

        // The creator stands in for the authority, which every policy admits.
        let admitted = issue(space.creator_did.clone()).await;
        assert!(
            matches!(
                admitted,
                Err(AppError::XrpcError {
                    code: "AppNotAuthorized",
                    ..
                })
            ),
            "{:?}",
            admitted.err()
        );
    }

    #[test]
    fn generate_keypair_produces_valid_jwk() {
        let kp = generate_space_keypair().unwrap();
        assert_eq!(kp.private_jwk["kty"], "EC");
        assert_eq!(kp.private_jwk["crv"], "P-256");
        assert!(kp.private_jwk["d"].is_string());
        assert!(kp.private_jwk["x"].is_string());
        assert!(kp.private_jwk["y"].is_string());
    }
}

#[cfg(test)]
mod managing_app_tests {
    use super::*;

    fn get(params: &[(&str, String)], key: &str) -> Option<String> {
        params
            .iter()
            .find(|(k, _)| *k == key)
            .map(|(_, v)| v.clone())
    }

    const SPACE: &str = "at://did:plc:auth/space/com.example.forum/main";

    fn params(
        method: CheckMethod,
        user: Option<&str>,
        client: Option<&str>,
        access: AccessKind,
    ) -> Vec<(&'static str, String)> {
        method
            .params(SPACE, user, client, access)
            .expect("expressible")
    }

    #[test]
    fn check_access_names_the_account_repo_and_asks_no_access_kind() {
        let p = params(
            CheckMethod::Nov12,
            Some("did:plc:user"),
            Some("https://app"),
            AccessKind::Read,
        );
        assert_eq!(get(&p, "space").as_deref(), Some(SPACE));
        assert_eq!(get(&p, "repo").as_deref(), Some("did:plc:user"));
        assert_eq!(get(&p, "clientId").as_deref(), Some("https://app"));
        assert!(get(&p, "user").is_none());
        assert!(get(&p, "access").is_none(), "checkAccess answers both");
    }

    #[test]
    fn check_access_can_ask_about_a_read_with_no_user() {
        let p = params(CheckMethod::Nov12, None, None, AccessKind::Read);
        assert!(get(&p, "repo").is_none());
        for older in [CheckMethod::Oct29, CheckMethod::Simplespace] {
            assert!(
                older.params(SPACE, None, None, AccessKind::Read).is_none(),
                "{older:?} requires a user"
            );
        }
    }

    #[test]
    fn older_checks_carry_space_user_access_and_client() {
        for method in [CheckMethod::Oct29, CheckMethod::Simplespace] {
            let p = params(
                method,
                Some("did:plc:user"),
                Some("https://app"),
                AccessKind::Read,
            );
            assert_eq!(get(&p, "space").as_deref(), Some(SPACE));
            // The lexicon names this parameter `user`, and the reference
            // managing app reads that key.
            assert_eq!(get(&p, "user").as_deref(), Some("did:plc:user"));
            assert_eq!(get(&p, "access").as_deref(), Some("read"));
            assert_eq!(get(&p, "clientId").as_deref(), Some("https://app"));
            assert!(get(&p, "did").is_none());
            assert!(get(&p, "repo").is_none());
            // Required by the lexicon: bulletin 400s without it.
            let p = params(method, Some("did:plc:user"), None, AccessKind::Write);
            assert_eq!(get(&p, "access").as_deref(), Some("write"));
        }
    }

    #[test]
    fn write_checks_omit_the_client_id() {
        for method in CheckMethod::NEWEST_FIRST {
            let p = params(
                method,
                Some("did:plc:user"),
                Some("https://app"),
                AccessKind::Write,
            );
            assert!(get(&p, "clientId").is_none(), "{method:?}");
        }
    }

    #[test]
    fn each_method_is_decided_by_its_own_answer() {
        let both = serde_json::json!({ "read": true, "write": false });
        assert_eq!(
            CheckMethod::Nov12.decision(&both, AccessKind::Read),
            Some(true)
        );
        assert_eq!(
            CheckMethod::Nov12.decision(&both, AccessKind::Write),
            Some(false)
        );
        let authorized = serde_json::json!({ "authorized": true });
        // An answer outside the method's shape decides nothing.
        assert_eq!(
            CheckMethod::Nov12.decision(&authorized, AccessKind::Read),
            None
        );
        let read_only = serde_json::json!({ "read": true });
        assert_eq!(
            CheckMethod::Nov12.decision(&read_only, AccessKind::Read),
            None
        );
        let not_bools = serde_json::json!({ "read": "yes", "write": false });
        assert_eq!(
            CheckMethod::Nov12.decision(&not_bools, AccessKind::Write),
            None
        );
        for method in [CheckMethod::Oct29, CheckMethod::Simplespace] {
            assert_eq!(method.decision(&authorized, AccessKind::Read), Some(true));
            assert_eq!(method.decision(&both, AccessKind::Read), None);
        }
    }

    #[test]
    fn only_a_missing_method_moves_to_an_older_one() {
        use reqwest::StatusCode;
        let none = serde_json::Value::Null;
        assert!(method_not_implemented(StatusCode::NOT_FOUND, &none));
        assert!(method_not_implemented(StatusCode::NOT_IMPLEMENTED, &none));
        assert!(method_not_implemented(
            StatusCode::BAD_REQUEST,
            &serde_json::json!({ "error": "MethodNotImplemented" })
        ));
        assert!(!method_not_implemented(
            StatusCode::BAD_REQUEST,
            &serde_json::json!({ "error": "InvalidRequest" })
        ));
        assert!(!method_not_implemented(StatusCode::BAD_GATEWAY, &none));
        assert!(!method_not_implemented(StatusCode::OK, &none));
    }

    #[test]
    fn access_kind_uses_the_lexicon_known_values() {
        assert_eq!(AccessKind::Read.as_str(), "read");
        assert_eq!(AccessKind::Write.as_str(), "write");
    }
}
