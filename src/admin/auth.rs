use std::collections::HashSet;

use axum::extract::FromRequestParts;
use axum::http::request::Parts;
use sha2::{Digest, Sha256};

use crate::AppState;
use crate::auth::admin_scope;
use crate::auth::middleware::Claims;
use crate::constant_time::ct_eq_str;
use crate::db::{DatabaseBackend, adapt_sql, now_rfc3339};
use crate::error::AppError;
use crate::event_log::{EventLog, Severity, log_event};

use super::permissions::Permission;

/// The `did` recorded in event logs for actions taken by the managed-hosting
/// platform principal. It is not a DID and never resolves; it marks the actor.
pub const PLATFORM_ACTOR: &str = "platform";

/// What the platform principal may do, beyond its dedicated checks
/// (`require_domain_read`, `require_domain_write`, `require_rotation_read`,
/// `is_platform`). Deliberately tiny: aggregate reads its managed-hosting
/// dashboard shows, stats and script and ingest metrics. Routes still opt in
/// with `AllowPlatform`, so `metrics:read` here does not open the live view.
const PLATFORM_PERMISSIONS: &[Permission] = &[Permission::StatsRead, Permission::MetricsRead];

#[derive(Clone)]
pub struct UserAuth {
    pub did: String,
    pub user_id: String,
    pub is_super: bool,
    /// The request was authenticated with the managed-hosting platform key
    /// (`PLATFORM_API_KEY_HASH`). Never true for a user or a user's API key.
    pub is_platform: bool,
    /// Set when the request authenticated with a management ticket
    /// (`auth::ticket`). Such a caller never has `Claims`, so nothing reached
    /// through `UserAuth` can act with a stored OAuth session on their
    /// behalf. A v1 ticket's caller is an ordinary user of this instance; a
    /// v2 ticket's caller has its role's permissions and no user row, so
    /// `user_id` is empty.
    pub ticket: Option<TicketCaller>,
    pub permissions: HashSet<Permission>,
    pub db: sqlx::AnyPool,
    pub db_backend: DatabaseBackend,
}

impl UserAuth {
    pub fn has(&self, permission: Permission) -> bool {
        self.is_super || self.permissions.contains(&permission)
    }

    /// The caller's user row, for what has to be recorded against a user of
    /// this instance (an API key's owner, an inspector grant) and for
    /// managing users. Refused for a caller with none, a v2 management
    /// ticket's role holder.
    pub fn require_user_row(&self) -> Result<&str, AppError> {
        if self.user_id.is_empty() {
            return Err(AppError::Forbidden(
                "this needs a user of this instance, and a role ticket's holder isn't one".into(),
            ));
        }
        Ok(&self.user_id)
    }

    /// Reading domains: the platform principal, or anyone holding
    /// `settings:manage`. Kept separate from `require` so the platform principal
    /// can manage domains without receiving `settings:manage`, which covers far
    /// more than domains.
    pub async fn require_domain_read(&self) -> Result<(), AppError> {
        if self.is_platform {
            return Ok(());
        }
        self.require(Permission::SettingsManage).await
    }

    /// Reading what a key rotation still has to re-seal: the platform
    /// principal, so its hosting platform can tell when the previous key can
    /// go, or anyone holding `settings:manage`. It sees counts only, never a
    /// value, and starting a re-seal still needs `settings:manage`.
    pub async fn require_rotation_read(&self) -> Result<(), AppError> {
        if self.is_platform {
            return Ok(());
        }
        self.require(Permission::SettingsManage).await
    }

    /// Adding, removing or promoting a domain. On a platform-managed instance
    /// the platform decides which hostnames reach it and which one is its
    /// public URL, so only the platform principal may: a domain added here
    /// would be one the platform never routes, and a primary set here one it
    /// never adopts. Anywhere else, the same as reading.
    pub async fn require_domain_write(&self, platform_managed: bool) -> Result<(), AppError> {
        if self.is_platform {
            return Ok(());
        }
        if platform_managed {
            self.log_permission_denied("platform").await;
            return Err(AppError::Forbidden(
                "this instance's domains are managed by its hosting platform".into(),
            ));
        }
        self.require(Permission::SettingsManage).await
    }

    pub async fn require(&self, permission: Permission) -> Result<(), AppError> {
        if self.has(permission) {
            Ok(())
        } else {
            self.log_permission_denied(permission.as_str()).await;

            Err(AppError::InsufficientPermissions(
                permission.as_str().to_string(),
            ))
        }
    }

    /// The `auth.permission_denied` event for a refusal for want of
    /// `permission`.
    pub(crate) async fn log_permission_denied(&self, permission: &str) {
        log_event(
            &self.db,
            EventLog {
                event_type: "auth.permission_denied".to_string(),
                severity: Severity::Warn,
                actor_did: Some(self.did.clone()),
                subject: Some(permission.to_string()),
                detail: serde_json::json!({
                    "user_id": self.user_id,
                    "required_permission": permission,
                }),
            },
            self.db_backend,
        )
        .await;
    }

    async fn load_permissions(
        db: &sqlx::AnyPool,
        user_id: &str,
        backend: DatabaseBackend,
    ) -> Result<HashSet<Permission>, AppError> {
        let sql = adapt_sql(
            "SELECT permission FROM happyview_user_permissions WHERE user_id = ?",
            backend,
        );
        let rows: Vec<(String,)> = crate::db::query_as(&sql)
            .bind(user_id)
            .fetch_all(db)
            .await
            .map_err(|e| AppError::Internal(format!("permission query failed: {e}")))?;

        let mut perms = HashSet::new();
        for (perm_str,) in rows {
            if let Ok(p) = serde_json::from_value::<Permission>(serde_json::Value::String(perm_str))
            {
                perms.insert(p);
            }
        }
        Ok(perms)
    }

    async fn load_api_key_permissions(
        db: &sqlx::AnyPool,
        user_id: &str,
        key_permissions: &[String],
        backend: DatabaseBackend,
    ) -> Result<HashSet<Permission>, AppError> {
        let user_perms = Self::load_permissions(db, user_id, backend).await?;
        let mut effective = HashSet::new();
        for perm_str in key_permissions {
            #[allow(clippy::collapsible_if)]
            if let Ok(p) =
                serde_json::from_value::<Permission>(serde_json::Value::String(perm_str.clone()))
            {
                if user_perms.contains(&p) {
                    effective.insert(p);
                }
            }
        }
        Ok(effective)
    }
}

impl UserAuth {
    /// Authenticate the request, platform principal included. Callers decide
    /// whether the platform principal is acceptable; see `UserAuth`'s extractor
    /// and `AllowPlatform`.
    async fn authenticate(parts: &mut Parts, state: &AppState) -> Result<Self, AppError> {
        // First, ahead of the cookie: a ticket request must not be decided by
        // anything else it carries, and `check_alone` refuses one that carries
        // more.
        if crate::auth::ticket::presents_ticket(&parts.headers) {
            return Self::ticket_auth(parts, state).await;
        }
        if let Some(auth) = Self::try_api_key_auth(parts, state).await? {
            return Ok(auth);
        }

        let claims = Claims::from_request_parts(parts, state).await?;
        // Ahead of the bootstrap below, so an app without the grant cannot
        // become the first admin either.
        require_admin_grant(state, &claims).await?;
        let did = claims.did().to_string();
        let backend = state.db_backend;

        let count: (i64,) = crate::db::query_as("SELECT COUNT(*) FROM happyview_users")
            .fetch_one(&state.db)
            .await
            .map_err(|e| AppError::Internal(format!("user count query failed: {e}")))?;

        // A configured superadmin is seeded at boot. If that seeding failed the
        // table is still empty, and promoting whoever signs in first would hand
        // the instance to a stranger instead of the account the file names.
        if count.0 == 0 && state.config.superadmin_did.is_none() {
            // Bootstrap first user
            let id = uuid::Uuid::new_v4().to_string();
            let now = now_rfc3339();

            let insert_sql = adapt_sql(
                "INSERT INTO happyview_users (id, did, is_super, created_at) VALUES (?, ?, ?, ?)",
                backend,
            );

            let result = crate::db::query(&insert_sql)
                .bind(&id)
                .bind(&did)
                .bind(1_i32)
                .bind(&now)
                .execute(&state.db)
                .await;

            if result.is_ok() {
                let perm_sql = adapt_sql(
                    "INSERT INTO happyview_user_permissions (user_id, permission, granted_at) VALUES (?, ?, ?)",
                    backend,
                );
                for perm in Permission::all() {
                    let _ = crate::db::query(&perm_sql)
                        .bind(&id)
                        .bind(perm.as_str())
                        .bind(&now)
                        .execute(&state.db)
                        .await;
                }

                tracing::info!(did = %did, "auto-bootstrapped first super user");

                log_event(
                    &state.db,
                    EventLog {
                        event_type: "user.bootstrapped".to_string(),
                        severity: Severity::Info,
                        actor_did: None,
                        subject: Some(did.clone()),
                        detail: serde_json::json!({}),
                    },
                    backend,
                )
                .await;
            }
        }

        let select_sql = adapt_sql(
            "SELECT id, is_super FROM happyview_users WHERE did = ?",
            backend,
        );
        let found: Option<(String, i32)> = crate::db::query_as(&select_sql)
            .bind(&did)
            .fetch_optional(&state.db)
            .await
            .map_err(|e| AppError::Internal(format!("user auth query failed: {e}")))?;

        let Some((user_id, is_super_int)) = found else {
            return Err(AppError::Forbidden("not a user".into()));
        };
        let is_super = is_super_int != 0;

        let permissions = if is_super {
            HashSet::new()
        } else {
            Self::load_permissions(&state.db, &user_id, backend).await?
        };

        let db = state.db.clone();
        let uid = user_id.clone();
        let now = now_rfc3339();
        let update_sql = adapt_sql(
            "UPDATE happyview_users SET last_used_at = ? WHERE id = ?",
            backend,
        );
        tokio::spawn(async move {
            let _ = crate::db::query(&update_sql)
                .bind(&now)
                .bind(&uid)
                .execute(&db)
                .await;
        });

        Ok(UserAuth {
            did,
            user_id,
            is_super,
            is_platform: false,
            ticket: None,
            permissions,
            db: state.db.clone(),
            db_backend: backend,
        })
    }
}

/// Who presented a management ticket, for the request's trace.
#[derive(Clone, Debug)]
pub struct TicketCaller {
    pub issuer: String,
    pub jkt: String,
    pub ticket_jti: String,
    /// The ticket's role; `None` for a ticket naming a user of this instance.
    pub role: Option<crate::auth::ticket::TicketRole>,
    /// The v3 ticket's limit; `None` for an unlimited ticket.
    pub max_role: Option<crate::auth::ticket::TicketRole>,
}

impl UserAuth {
    /// Authenticate a request presenting a management ticket. Never builds
    /// `Claims`, and never bootstraps a first user or stores one. A v1
    /// ticket's DID must already be a user here, and gets that user's
    /// permissions. A v2 ticket's DID gets its role's fixed permissions,
    /// whether or not it is also a user: the issuer's role is what counts.
    /// A v3 ticket gets either of those, limited to its `max_role`'s
    /// permissions, and is never the super user.
    async fn ticket_auth(parts: &Parts, state: &AppState) -> Result<Self, AppError> {
        use crate::auth::ticket::{Refusal, Verified};

        // `auth::ticket::gate` verified the ticket, its proof, the body and
        // replay before the request got here, and left what it verified.
        // A route outside the gated router never had its ticket checked, so
        // the ticket isn't accepted there: a refusal, not a server error.
        let verified = parts.extensions.get::<Verified>().cloned().ok_or_else(|| {
            tracing::warn!("a management ticket reached a route without the ticket gate");
            AppError::Auth("management tickets aren't accepted here".into())
        })?;
        let uri = parts
            .extensions
            .get::<axum::extract::OriginalUri>()
            .map(|u| u.0.clone())
            .unwrap_or_else(|| parts.uri.clone());
        let refuse = |r: Refusal| {
            tracing::warn!(
                step = r.step(),
                path = uri.path(),
                "refused a management ticket"
            );
            r.into_app_error()
        };

        let backend = state.db_backend;
        let caller = TicketCaller {
            issuer: verified.issuer.clone(),
            jkt: verified.jkt.clone(),
            ticket_jti: verified.ticket_jti.clone(),
            role: verified.role,
            max_role: verified.max_role,
        };
        let limit = |permissions: HashSet<Permission>| match verified.max_role {
            Some(max_role) => max_role.limit(permissions),
            None => permissions,
        };

        if let Some(role) = verified.role {
            tracing::info!(
                did = %verified.did,
                issuer = %verified.issuer,
                jkt = %verified.jkt,
                ticket_jti = %verified.ticket_jti,
                role = role.as_str(),
                max_role = verified.max_role.map(|r| r.as_str()),
                method = %parts.method,
                path = uri.path(),
                "admin request by management ticket"
            );
            return Ok(UserAuth {
                did: verified.did,
                user_id: String::new(),
                is_super: false,
                is_platform: false,
                ticket: Some(caller),
                permissions: limit(role.permissions()),
                db: state.db.clone(),
                db_backend: backend,
            });
        }

        let found: Option<(String, i32)> = crate::db::query_as(&adapt_sql(
            "SELECT id, is_super FROM happyview_users WHERE did = ?",
            backend,
        ))
        .bind(&verified.did)
        .fetch_optional(&state.db)
        .await
        .map_err(|e| AppError::Internal(format!("user auth query failed: {e}")))?;
        let Some((user_id, is_super_int)) = found else {
            let r = Refusal::NotAUser;
            // Within the ticket's request, so the event log adds the ticket.
            crate::event_log::log_event(
                &state.db,
                crate::event_log::EventLog {
                    event_type: "ticket.refused".to_string(),
                    severity: crate::event_log::Severity::Warn,
                    actor_did: Some(verified.did.clone()),
                    subject: None,
                    detail: serde_json::json!({
                        "step": r.step(),
                        "method": parts.method.as_str(),
                        "path": uri.path(),
                    }),
                },
                backend,
            )
            .await;
            return Err(refuse(r));
        };
        let is_super = is_super_int != 0;
        let permissions = match (is_super, verified.max_role) {
            (true, Some(max_role)) => max_role.permissions(),
            (true, None) => HashSet::new(),
            (false, _) => limit(Self::load_permissions(&state.db, &user_id, backend).await?),
        };
        let is_super = is_super && verified.max_role.is_none();

        tracing::info!(
            did = %verified.did,
            issuer = %verified.issuer,
            jkt = %verified.jkt,
            ticket_jti = %verified.ticket_jti,
            max_role = verified.max_role.map(|r| r.as_str()),
            method = %parts.method,
            path = uri.path(),
            "admin request by management ticket"
        );

        Ok(UserAuth {
            did: verified.did,
            user_id,
            is_super,
            is_platform: false,
            ticket: Some(caller),
            permissions,
            db: state.db.clone(),
            db_backend: backend,
        })
    }
}

/// An app's DPoP session reaches the admin API only with the grant
/// `auth::admin_scope` describes, and a service-auth JWT never does. A cookie
/// is the dashboard's and needs none.
async fn require_admin_grant(state: &AppState, claims: &Claims) -> Result<(), AppError> {
    if claims.service_auth_lxm().is_some() {
        return Err(AppError::Forbidden(
            "the admin API does not accept service-auth tokens; sign in with an app granted \
             dev.happyview.adminFull, or use an API key"
                .into(),
        ));
    }

    let (Some(client_key), Some(dpop_key_id)) = (claims.client_key(), claims.dpop_key_id()) else {
        return Ok(());
    };
    let encryption_key = &state
        .config
        .keyring()
        .ok_or_else(|| AppError::Internal("TOKEN_ENCRYPTION_KEY not configured".into()))?;
    let client =
        crate::oauth::client_auth::resolve_client_by_key(&state.db, state.db_backend, client_key)
            .await?;
    let granted = crate::oauth::pds_write::verified_granted_scope(
        &state.http,
        &state.db,
        state.db_backend,
        encryption_key,
        &state.oauth,
        &state.config.plc_url,
        &client.id,
        claims.did(),
        dpop_key_id,
    )
    .await?;
    if !admin_scope::grants_admin(&granted) {
        return Err(AppError::Forbidden(format!(
            "this sign-in did not grant {}; sign in again and approve managing your HappyView instances",
            admin_scope::PERMISSION_SET
        )));
    }
    Ok(())
}

/// Deny by default: every handler that takes `UserAuth` refuses the managed-
/// hosting platform principal, so a new route can never be reachable with the
/// platform key by accident. Routes it may call opt in with `AllowPlatform`.
impl FromRequestParts<AppState> for UserAuth {
    type Rejection = AppError;

    async fn from_request_parts(
        parts: &mut Parts,
        state: &AppState,
    ) -> Result<Self, Self::Rejection> {
        let auth = Self::authenticate(parts, state).await?;
        if auth.is_platform {
            return Err(AppError::Forbidden(
                "the platform key cannot use this endpoint".into(),
            ));
        }
        Ok(auth)
    }
}

/// Whether the user `did` holds `permission`, a super user holding every
/// one. `false` for a DID that is no user.
pub(crate) async fn user_holds(
    state: &AppState,
    did: &str,
    permission: Permission,
) -> Result<bool, AppError> {
    let sql = adapt_sql(
        "SELECT id, is_super FROM happyview_users WHERE did = ?",
        state.db_backend,
    );
    let found: Option<(String, i32)> = crate::db::query_as(&sql)
        .bind(did)
        .fetch_optional(&state.db)
        .await
        .map_err(|e| AppError::Internal(format!("user lookup failed: {e}")))?;
    let Some((user_id, is_super)) = found else {
        return Ok(false);
    };
    if is_super != 0 {
        return Ok(true);
    }
    Ok(
        UserAuth::load_permissions(&state.db, &user_id, state.db_backend)
            .await?
            .contains(&permission),
    )
}

/// In front of a record source's admin routes: authenticate the request as
/// `AllowPlatform` does, refuse it as a handler would when that fails, and
/// hand the source an [`AdminCaller`](happyview_provider::AdminCaller). The
/// source checks the caller's permissions itself (and refuses the platform
/// principal through `AdminUser`); a refusal it marks with
/// [`PermissionDenied`](happyview_provider::PermissionDenied) is logged here
/// as `UserAuth::require` logs one.
pub(crate) async fn require_admin_caller(
    axum::extract::State(state): axum::extract::State<AppState>,
    request: axum::extract::Request,
    next: axum::middleware::Next,
) -> axum::response::Response {
    use axum::response::IntoResponse;

    let (mut parts, body) = request.into_parts();
    let auth = match UserAuth::authenticate(&mut parts, &state).await {
        Ok(auth) => auth,
        Err(e) => return e.into_response(),
    };
    let permissions = if auth.is_super {
        Permission::all()
    } else {
        auth.permissions.clone()
    };
    let mut permissions: Vec<String> = permissions.iter().map(|p| p.as_str().to_string()).collect();
    permissions.sort();
    parts.extensions.insert(happyview_provider::AdminCaller {
        did: auth.did.clone(),
        permissions,
        platform: auth.is_platform,
    });
    let response = next
        .run(axum::extract::Request::from_parts(parts, body))
        .await;
    // A source refused the caller for a permission: log it as `require`
    // logs a refusal by HappyView's own routes.
    if let Some(happyview_provider::PermissionDenied(permission)) =
        response
            .extensions()
            .get::<happyview_provider::PermissionDenied>()
    {
        auth.log_permission_denied(permission).await;
    }
    response
}

/// Explicit opt-in for routes the managed-hosting platform may call. Behaves
/// like `UserAuth` but also accepts the platform principal; the handler must
/// still check what that principal is allowed to do.
pub struct AllowPlatform(pub UserAuth);

impl FromRequestParts<AppState> for AllowPlatform {
    type Rejection = AppError;

    async fn from_request_parts(
        parts: &mut Parts,
        state: &AppState,
    ) -> Result<Self, Self::Rejection> {
        UserAuth::authenticate(parts, state).await.map(Self)
    }
}

impl UserAuth {
    async fn try_api_key_auth(parts: &Parts, state: &AppState) -> Result<Option<Self>, AppError> {
        let header = match parts
            .headers
            .get("authorization")
            .and_then(|v| v.to_str().ok())
        {
            Some(h) => h,
            None => return Ok(None),
        };

        let token = header
            .strip_prefix("Bearer ")
            .or_else(|| header.strip_prefix("DPoP "));

        let token = match token {
            Some(t) if t.starts_with("hv_") => t,
            _ => return Ok(None),
        };

        let hash = hex::encode(Sha256::digest(token.as_bytes()));

        if let Some(platform_hash) = state.config.platform_api_key_hash.as_deref()
            && ct_eq_str(&hash, platform_hash)
        {
            return Ok(Some(UserAuth {
                did: PLATFORM_ACTOR.to_string(),
                user_id: String::new(),
                is_super: false,
                is_platform: true,
                ticket: None,
                permissions: PLATFORM_PERMISSIONS.iter().copied().collect(),
                db: state.db.clone(),
                db_backend: state.db_backend,
            }));
        }
        let backend = state.db_backend;

        let select_sql = adapt_sql(
            "SELECT k.id, u.id, u.did, u.is_super, k.permissions FROM happyview_api_keys k JOIN happyview_users u ON u.id = k.user_id WHERE k.key_hash = ? AND k.revoked_at IS NULL",
            backend,
        );

        let row: Option<(String, String, String, i32, String)> = crate::db::query_as(&select_sql)
            .bind(&hash)
            .fetch_optional(&state.db)
            .await
            .map_err(|e| AppError::Internal(format!("api key lookup failed: {e}")))?;

        let Some((key_id, user_id, did, is_super_int, permissions_json)) = row else {
            return Err(AppError::Auth("invalid or revoked API key".into()));
        };
        let is_super = is_super_int != 0;

        // Parse permissions from JSON string (stored as JSON array)
        let key_permissions: Vec<String> =
            serde_json::from_str(&permissions_json).unwrap_or_default();

        // An API key is bounded by its own stored permission list and never
        // carries super privileges — otherwise a super admin's "read-only" key
        // would grant full admin (H5). A super user implicitly holds every
        // permission, so their key's list is used as-is; a non-super user's key
        // is additionally intersected with what that user actually holds.
        let permissions = if is_super {
            parse_permissions(&key_permissions)
        } else {
            Self::load_api_key_permissions(&state.db, &user_id, &key_permissions, backend).await?
        };

        let db = state.db.clone();
        let now = now_rfc3339();
        let update_sql = adapt_sql(
            "UPDATE happyview_api_keys SET last_used_at = ? WHERE id = ?",
            backend,
        );
        tokio::spawn(async move {
            let _ = crate::db::query(&update_sql)
                .bind(&now)
                .bind(&key_id)
                .execute(&db)
                .await;
        });

        Ok(Some(UserAuth {
            did,
            user_id,
            // A key is never super, regardless of its owner: `require()` must
            // consult the key's permissions, and super-only operations (user
            // management, transfer_super) stay unavailable via API keys.
            is_super: false,
            is_platform: false,
            ticket: None,
            permissions,
            db: state.db.clone(),
            db_backend: backend,
        }))
    }
}

/// Parse a stored key permission list (JSON strings) into a permission set,
/// dropping any unrecognized entries. Used for super-user keys, whose owner
/// implicitly holds every permission so no intersection is needed.
fn parse_permissions(key_permissions: &[String]) -> HashSet<Permission> {
    key_permissions
        .iter()
        .filter_map(|s| {
            serde_json::from_value::<Permission>(serde_json::Value::String(s.clone())).ok()
        })
        .collect()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum SuperadminSeed {
    Created,
    Promoted,
    Unchanged,
}

/// Make the configured account a super user. Additive only: other super
/// users keep their role, because the configuration names who must be an
/// admin, not who must not be.
pub(crate) async fn ensure_configured_superadmin(
    db: &sqlx::AnyPool,
    backend: DatabaseBackend,
    did: &str,
) -> Result<SuperadminSeed, sqlx::Error> {
    let now = now_rfc3339();
    let mut tx = crate::db::begin_write(db, backend).await?;

    let existing: Option<(String, i32)> = crate::db::query_as(&adapt_sql(
        "SELECT id, is_super FROM happyview_users WHERE did = ?",
        backend,
    ))
    .bind(did)
    .fetch_optional(&mut *tx)
    .await?;

    let (user_id, seed) = match existing {
        Some((_, is_super)) if is_super != 0 => return Ok(SuperadminSeed::Unchanged),
        Some((id, _)) => {
            crate::db::query(&adapt_sql(
                "UPDATE happyview_users SET is_super = ? WHERE id = ?",
                backend,
            ))
            .bind(1_i32)
            .bind(&id)
            .execute(&mut *tx)
            .await?;
            (id, SuperadminSeed::Promoted)
        }
        None => {
            let id = uuid::Uuid::new_v4().to_string();
            crate::db::query(&adapt_sql(
                "INSERT INTO happyview_users (id, did, is_super, created_at) VALUES (?, ?, ?, ?)",
                backend,
            ))
            .bind(&id)
            .bind(did)
            .bind(1_i32)
            .bind(&now)
            .execute(&mut *tx)
            .await?;
            (id, SuperadminSeed::Created)
        }
    };

    let perm_sql = adapt_sql(
        "INSERT INTO happyview_user_permissions (user_id, permission, granted_at) VALUES (?, ?, ?) ON CONFLICT DO NOTHING",
        backend,
    );
    for perm in Permission::all() {
        crate::db::query(&perm_sql)
            .bind(&user_id)
            .bind(perm.as_str())
            .bind(&now)
            .execute(&mut *tx)
            .await?;
    }
    tx.commit().await?;

    log_event(
        db,
        EventLog {
            event_type: "user.bootstrapped".to_string(),
            severity: Severity::Info,
            actor_did: None,
            subject: Some(did.to_string()),
            detail: serde_json::json!({ "source": "config" }),
        },
        backend,
    )
    .await;

    Ok(seed)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::migrated_memory_pool;

    async fn user(db: &sqlx::AnyPool, did: &str) -> Option<(String, i32)> {
        crate::db::query_as("SELECT id, is_super FROM happyview_users WHERE did = ?")
            .bind(did)
            .fetch_optional(db)
            .await
            .unwrap()
    }

    async fn insert_user(db: &sqlx::AnyPool, did: &str, is_super: i32) {
        crate::db::query(
            "INSERT INTO happyview_users (id, did, is_super, created_at) VALUES (?, ?, ?, ?)",
        )
        .bind(uuid::Uuid::new_v4().to_string())
        .bind(did)
        .bind(is_super)
        .bind(now_rfc3339())
        .execute(db)
        .await
        .unwrap();
    }

    #[tokio::test]
    async fn an_absent_superadmin_is_created_with_every_permission() {
        let db = migrated_memory_pool().await;
        let seed = ensure_configured_superadmin(&db, DatabaseBackend::Sqlite, "did:plc:boss")
            .await
            .unwrap();
        assert_eq!(seed, SuperadminSeed::Created);
        let (id, is_super) = user(&db, "did:plc:boss").await.unwrap();
        assert_eq!(is_super, 1);
        let (granted,): (i64,) = crate::db::query_as(
            "SELECT COUNT(*) FROM happyview_user_permissions WHERE user_id = ?",
        )
        .bind(&id)
        .fetch_one(&db)
        .await
        .unwrap();
        assert_eq!(granted as usize, Permission::all().len());
    }

    #[tokio::test]
    async fn an_existing_user_is_promoted_and_others_keep_their_role() {
        let db = migrated_memory_pool().await;
        insert_user(&db, "did:plc:boss", 0).await;
        insert_user(&db, "did:plc:other-super", 1).await;
        let seed = ensure_configured_superadmin(&db, DatabaseBackend::Sqlite, "did:plc:boss")
            .await
            .unwrap();
        assert_eq!(seed, SuperadminSeed::Promoted);
        assert_eq!(user(&db, "did:plc:boss").await.unwrap().1, 1);
        assert_eq!(user(&db, "did:plc:other-super").await.unwrap().1, 1);
    }

    /// SQLite in WAL mode: another writer commits while the seed waits to
    /// write. A deferred `BEGIN` read the user under the old snapshot, so its
    /// write fails with `SQLITE_BUSY` at once; holding the write lock from
    /// the start, the seed waits its turn and lands.
    #[tokio::test]
    async fn a_seed_waits_out_a_concurrent_writer() {
        let path = std::env::temp_dir().join(format!("hv-seed-{}.db", uuid::Uuid::new_v4()));
        let url = format!("sqlite://{}?mode=rwc", path.display());
        let db = crate::db::connect_with(&url, DatabaseBackend::Sqlite, 2).await;
        insert_user(&db, "did:plc:boss", 0).await;

        let mut holder = db.acquire().await.expect("acquire the other writer");
        crate::db::query("BEGIN IMMEDIATE")
            .execute(&mut *holder)
            .await
            .expect("take the write lock");
        let seeding = tokio::spawn({
            let db = db.clone();
            async move {
                ensure_configured_superadmin(&db, DatabaseBackend::Sqlite, "did:plc:boss").await
            }
        });
        // Long enough for the seed to have begun and be waiting on the lock.
        tokio::time::sleep(std::time::Duration::from_millis(200)).await;
        crate::db::query(
            "INSERT INTO happyview_instance_settings (key, value, updated_at) VALUES ('t', 'v', 't')",
        )
        .execute(&mut *holder)
        .await
        .expect("the other writer writes");
        crate::db::query("COMMIT")
            .execute(&mut *holder)
            .await
            .expect("the other writer commits");
        drop(holder);

        let seed = seeding
            .await
            .expect("the seed task")
            .expect("the seed lands");
        assert_eq!(seed, SuperadminSeed::Promoted);
        assert_eq!(user(&db, "did:plc:boss").await.unwrap().1, 1);
        db.close().await;
        for suffix in ["", "-wal", "-shm"] {
            let _ = std::fs::remove_file(format!("{}{suffix}", path.display()));
        }
    }

    #[tokio::test]
    async fn seeding_twice_creates_one_row() {
        let db = migrated_memory_pool().await;
        let first = ensure_configured_superadmin(&db, DatabaseBackend::Sqlite, "did:plc:boss")
            .await
            .unwrap();
        let second = ensure_configured_superadmin(&db, DatabaseBackend::Sqlite, "did:plc:boss")
            .await
            .unwrap();
        assert_eq!(first, SuperadminSeed::Created);
        assert_eq!(second, SuperadminSeed::Unchanged);
        let (rows,): (i64,) =
            crate::db::query_as("SELECT COUNT(*) FROM happyview_users WHERE did = ?")
                .bind("did:plc:boss")
                .fetch_one(&db)
                .await
                .unwrap();
        assert_eq!(rows, 1);
    }

    /// Run `UserAuth::authenticate` for `did` over a signed session cookie,
    /// against an empty users table.
    async fn sign_in_to_empty_instance(
        configured: Option<&str>,
        did: &str,
    ) -> (Result<UserAuth, AppError>, sqlx::AnyPool) {
        use axum::response::IntoResponse;
        use axum_extra::extract::cookie::{Cookie, SignedCookieJar};

        let db = migrated_memory_pool().await;
        let mut state =
            crate::test_support::test_state_with_pool_on(db.clone(), DatabaseBackend::Sqlite);
        state.config.session_secret = "a-securely-generated-32plus-byte-secret!!".into();
        state.config.superadmin_did = configured.map(str::to_string);

        let jar = SignedCookieJar::new(state.cookie_key.clone())
            .add(Cookie::new(crate::auth::COOKIE_NAME, did.to_string()));
        let set_cookie = jar.into_response();
        let cookie = set_cookie.headers()["set-cookie"]
            .to_str()
            .unwrap()
            .split(';')
            .next()
            .unwrap()
            .to_string();
        let (mut parts, _) = axum::http::Request::builder()
            .header("cookie", cookie)
            .body(())
            .unwrap()
            .into_parts();

        (UserAuth::authenticate(&mut parts, &state).await, db)
    }

    #[tokio::test]
    async fn a_configured_superadmin_stops_the_first_sign_in_becoming_admin() {
        let (auth, db) = sign_in_to_empty_instance(Some("did:plc:boss"), "did:plc:stranger").await;
        assert!(auth.is_err());
        assert!(user(&db, "did:plc:stranger").await.is_none());
    }

    #[tokio::test]
    async fn without_a_configured_superadmin_the_first_sign_in_becomes_admin() {
        let (auth, db) = sign_in_to_empty_instance(None, "did:plc:first").await;
        assert!(auth.is_ok());
        assert_eq!(user(&db, "did:plc:first").await.unwrap().1, 1);
    }

    #[tokio::test]
    async fn a_superadmin_already_in_place_is_left_alone() {
        let db = migrated_memory_pool().await;
        insert_user(&db, "did:plc:boss", 1).await;
        let seed = ensure_configured_superadmin(&db, DatabaseBackend::Sqlite, "did:plc:boss")
            .await
            .unwrap();
        assert_eq!(seed, SuperadminSeed::Unchanged);
    }
}
