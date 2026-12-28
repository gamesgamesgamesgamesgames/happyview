use sha2::{Digest, Sha256};

use crate::db::{DatabaseBackend, adapt_sql};
use crate::error::AppError;

/// Resolved API client identity for DPoP operations.
pub struct ResolvedClient {
    pub id: String,
    pub client_key: String,
    pub client_type: String,
    pub scopes: String,
    pub allowed_origins: Option<Vec<String>>,
    /// Whether the client's users must consent before it reaches the spaces
    /// HappyView holds for them (`spaces::polyfill_consent`).
    pub require_space_consent: bool,
}

/// An API client row as the lookups read it.
type ClientRow = (String, String, String, String, Option<String>, i32);

/// Authenticate a confidential client using client_key + client_secret.
/// The secret may be any of the client's that has not been revoked; they are
/// read from the database on every call, so a revocation holds at once on
/// every instance.
pub async fn authenticate_confidential(
    pool: &sqlx::AnyPool,
    backend: DatabaseBackend,
    client_key: &str,
    client_secret: &str,
) -> Result<ResolvedClient, AppError> {
    let sql = adapt_sql(
        "SELECT id, client_key, client_type, scopes, allowed_origins, require_space_consent FROM happyview_api_clients WHERE client_key = ? AND is_active = 1",
        backend,
    );

    let row: Option<ClientRow> = crate::db::query_as(&sql)
        .bind(client_key)
        .fetch_optional(pool)
        .await
        .map_err(|e| AppError::Internal(format!("client lookup failed: {e}")))?;

    let (id, key, client_type, scopes, origins_json, require_space_consent) =
        row.ok_or_else(|| AppError::Auth("invalid client credentials".into()))?;

    let secrets = super::client_secrets::active_hashes(pool, backend, &id).await?;
    let Some(secret_id) = super::client_secrets::matching(&secrets, client_secret) else {
        return Err(AppError::Auth("invalid client credentials".into()));
    };
    super::client_secrets::record_use(pool, backend, &secret_id).await;

    if client_type != "confidential" {
        return Err(AppError::Auth(
            "this endpoint requires confidential client authentication".into(),
        ));
    }

    let allowed_origins =
        origins_json.map(|json| serde_json::from_str::<Vec<String>>(&json).unwrap_or_default());

    Ok(ResolvedClient {
        id,
        client_key: key,
        client_type,
        scopes,
        allowed_origins,
        require_space_consent: require_space_consent != 0,
    })
}

/// Authenticate a public client using client_key + origin validation.
/// Returns the client but does NOT verify PKCE — that's done at session registration.
pub async fn authenticate_public(
    pool: &sqlx::AnyPool,
    backend: DatabaseBackend,
    client_key: &str,
    origin: Option<&str>,
) -> Result<ResolvedClient, AppError> {
    let sql = adapt_sql(
        "SELECT id, client_key, client_type, scopes, allowed_origins, require_space_consent FROM happyview_api_clients WHERE client_key = ? AND is_active = 1",
        backend,
    );

    let row: Option<ClientRow> = crate::db::query_as(&sql)
        .bind(client_key)
        .fetch_optional(pool)
        .await
        .map_err(|e| AppError::Internal(format!("client lookup failed: {e}")))?;

    let (id, key, client_type, scopes, origins_json, require_space_consent) =
        row.ok_or_else(|| AppError::Auth("unknown client".into()))?;

    if client_type != "public" {
        return Err(AppError::Auth(
            "this client is not registered as a public client".into(),
        ));
    }

    // Validate origin if the client has allowed_origins configured
    if let Some(ref origins_str) = origins_json {
        let allowed: Vec<String> = serde_json::from_str(origins_str).unwrap_or_default();
        if !allowed.is_empty() {
            match origin {
                Some(o) if allowed.iter().any(|a| a == o) => {}
                Some(o) => {
                    tracing::warn!(client_key, origin = o, "Origin mismatch for public client");
                    return Err(AppError::Auth("origin not allowed for this client".into()));
                }
                None => {
                    tracing::warn!(client_key, "No Origin header for public client");
                    return Err(AppError::Auth(
                        "Origin header required for public clients".into(),
                    ));
                }
            }
        }
    }

    let allowed_origins =
        origins_json.map(|json| serde_json::from_str::<Vec<String>>(&json).unwrap_or_default());

    Ok(ResolvedClient {
        id,
        client_key: key,
        client_type,
        scopes,
        allowed_origins,
        require_space_consent: require_space_consent != 0,
    })
}

/// Resolve an API client by client_key only (no secret verification).
/// Used when the caller has already been authenticated by other means (e.g. DPoP proof).
pub async fn resolve_client_by_key(
    pool: &sqlx::AnyPool,
    backend: DatabaseBackend,
    client_key: &str,
) -> Result<ResolvedClient, AppError> {
    let sql = adapt_sql(
        "SELECT id, client_key, client_type, scopes, allowed_origins, require_space_consent FROM happyview_api_clients WHERE client_key = ? AND is_active = 1",
        backend,
    );

    let row: Option<ClientRow> = crate::db::query_as(&sql)
        .bind(client_key)
        .fetch_optional(pool)
        .await
        .map_err(|e| AppError::Internal(format!("client lookup failed: {e}")))?;

    let (id, key, client_type, scopes, origins_json, require_space_consent) =
        row.ok_or_else(|| AppError::Auth("unknown client".into()))?;

    let allowed_origins =
        origins_json.map(|json| serde_json::from_str::<Vec<String>>(&json).unwrap_or_default());

    Ok(ResolvedClient {
        id,
        client_key: key,
        client_type,
        scopes,
        allowed_origins,
        require_space_consent: require_space_consent != 0,
    })
}

/// Validate that token scopes are allowed by the client's registered scopes.
///
/// The grammar and the subset rules are `happyview-scopes`', which is pinned to
/// the reference implementation. What is HappyView's is resolving `include:`
/// scopes, because only HappyView has a lexicon registry to resolve them with.
///
/// Rules:
/// - `atproto` must be present in the token scopes and is always allowed
/// - every other token scope must be fully covered by the client's registered
///   scopes, *including* the actions it grants — a token asking for create,
///   update and delete is not satisfied by a client registered for create alone
/// - `include:X` client scopes expand to the permissions declared by permission
///   set lexicon `X`, subject to that set's authority containment
/// - a `space:` authority of `self`, in either list, is `user_did`
pub async fn validate_scopes(
    token_scopes: &str,
    client_scopes: &str,
    user_did: &str,
    lexicons: &crate::catalog::LexiconCatalog,
) -> Result<(), AppError> {
    let token_list = happyview_scopes::parse_scope_list(token_scopes);

    if !token_list.iter().any(|s| s == "atproto") {
        return Err(AppError::BadRequest(
            "token must include the 'atproto' scope".into(),
        ));
    }

    let mut effective: Vec<String> = Vec::new();
    for scope in happyview_scopes::parse_scope_list(client_scopes) {
        if scope.starts_with("include:") {
            expand_permission_set(&scope, lexicons, &mut effective).await;
        }
        effective.push(scope);
    }

    let client = happyview_scopes::ScopePermissions::from_scopes(effective);

    for scope in &token_list {
        if !client.covers_scope_for_user(user_did, scope) {
            return Err(AppError::BadRequest(format!(
                "scope '{scope}' is not allowed for this client"
            )));
        }
    }

    Ok(())
}

/// The scopes in `registered` that `granted` does not cover: the ones a session
/// asks for that its authorization server never granted. Empty when the grant
/// covers them all.
///
/// The server answers with any `include:` already expanded into the
/// permissions it stands for, so a registered `include:X` is covered when
/// every permission it expands to is. HappyView expands it with its own copy
/// of the set; one it cannot resolve proves nothing about the grant, so it is
/// not covered unless the server granted the `include:` itself.
///
/// A `space:` authority of `self` is `user_did` on both sides: a PDS writes
/// the user's DID in its place when it expands a set.
pub async fn scopes_beyond_grant(
    registered: &str,
    granted: &str,
    user_did: &str,
    lexicons: &crate::catalog::LexiconCatalog,
) -> Vec<String> {
    let mut held: Vec<String> = Vec::new();
    for scope in happyview_scopes::parse_scope_list(granted) {
        if scope.starts_with("include:") {
            expand_permission_set(&scope, lexicons, &mut held).await;
        }
        held.push(scope);
    }
    let held = happyview_scopes::ScopePermissions::from_scopes(held);

    let mut missing = Vec::new();
    for scope in happyview_scopes::parse_scope_list(registered) {
        if held.covers_scope_for_user(user_did, &scope) {
            continue;
        }
        if scope.starts_with("include:") {
            let mut expanded = Vec::new();
            expand_permission_set(&scope, lexicons, &mut expanded).await;
            if !expanded.is_empty()
                && expanded
                    .iter()
                    .all(|p| held.covers_scope_for_user(user_did, p))
            {
                continue;
            }
        }
        missing.push(scope);
    }
    missing
}

/// Expand an `include:<nsid>` scope into the permissions its lexicon declares.
///
/// Resolution is the only part that is HappyView's: fetch the lexicon, hand the
/// document to the shared crate, and take back the permissions it yields. The
/// crate applies the rules that make this safe — a permission set may only
/// grant NSIDs under its own authority, may not pin a concrete `aud`, and its
/// `rpc` permissions need an audience to be expressible at all.
///
/// A missing or malformed set contributes nothing rather than failing the
/// whole validation, matching the reference, which skips what it cannot use.
async fn expand_permission_set(
    scope: &str,
    lexicons: &crate::catalog::LexiconCatalog,
    out: &mut Vec<String>,
) {
    let Some(include) = happyview_scopes::IncludeScope::parse(scope) else {
        tracing::warn!(%scope, "malformed include: scope");
        return;
    };

    // HappyView's own set is built in, so every instance can expand it
    // without holding the lexicon, and no stored copy can widen it.
    let builtin = crate::auth::admin_scope::builtin_permission_set(&include.nsid)
        .or_else(|| crate::spaces::polyfill_consent::builtin_permission_set(&include.nsid));
    let raw = match builtin {
        Some(raw) => raw,
        None => match lexicons.get(&include.nsid).await {
            Some(lexicon) => lexicon.raw.clone(),
            None => {
                tracing::warn!(nsid = %include.nsid, "permission set lexicon not found in registry");
                return;
            }
        },
    };

    let Some(permissions) = raw
        .get("defs")
        .and_then(|d| d.get("main"))
        .and_then(|m| m.get("permissions"))
        .and_then(|p| p.as_array())
    else {
        return;
    };

    let set = happyview_scopes::LexPermissionSet {
        permissions: permissions.iter().filter_map(lex_permission).collect(),
    };

    for permission in include.expand(&set) {
        match permission {
            happyview_scopes::IncludedPermission::Repo(p) => {
                for collection in &p.collection {
                    for action in &p.action {
                        out.push(format!("repo:{collection}?action={}", action.as_str()));
                    }
                }
            }
            happyview_scopes::IncludedPermission::Rpc(p) => {
                for lxm in &p.lxm {
                    // `aud` is not optional in the grammar. Emitting a bare
                    // `rpc:<lxm>` here, as this used to, produced a scope string
                    // the reference rejects outright — so an `include:` set's
                    // rpc permissions never actually matched anything.
                    out.push(format!("rpc:{lxm}?aud={}", urlencoding::encode(&p.aud)));
                }
            }
            happyview_scopes::IncludedPermission::Space(p) => {
                // Emitted as one scope carrying every parameter, rather than
                // one per action: a space grant's action set is not separable
                // the way a repo collection's is, since `read` covers the whole
                // space while writes are collection-scoped.
                let mut scope = format!("space:{}", p.space_type);
                let mut params: Vec<String> = vec![
                    format!("authority={}", urlencoding::encode(&p.authority)),
                    format!("skey={}", urlencoding::encode(&p.skey)),
                ];
                for collection in &p.collection {
                    params.push(format!("collection={}", urlencoding::encode(collection)));
                }
                for action in &p.action {
                    params.push(format!("action={}", action.as_str()));
                }
                for op in &p.manage {
                    params.push(format!("manage={}", op.as_str()));
                }
                scope.push('?');
                scope.push_str(&params.join("&"));
                out.push(scope);
            }
        }
    }
}

/// Convert one lexicon `permission` entry into the crate's representation,
/// preserving scalar/list arity — the reference treats a scalar supplied where
/// a list belongs as invalidating the permission rather than coercing it.
pub(crate) fn lex_permission(value: &serde_json::Value) -> Option<happyview_scopes::LexPermission> {
    use happyview_scopes::LexValue;

    let obj = value.as_object()?;
    let resource = obj.get("resource")?.as_str()?.to_string();

    let params = obj
        .iter()
        .filter(|(k, _)| k.as_str() != "resource" && k.as_str() != "type")
        .filter_map(|(k, v)| {
            let value = match v {
                serde_json::Value::Array(items) => LexValue::List(
                    items
                        .iter()
                        .map(|i| i.as_str().map(str::to_string))
                        .collect::<Option<Vec<_>>>()?,
                ),
                serde_json::Value::Bool(b) => LexValue::Bool(*b),
                serde_json::Value::String(s) => LexValue::Scalar(s.clone()),
                // Anything else cannot appear in a valid permission; keep the
                // key so the crate's unknown-key check still rejects it.
                _ => LexValue::Scalar(String::new()),
            };
            Some((k.clone(), value))
        })
        .collect();

    Some(happyview_scopes::LexPermission { resource, params })
}

/// Verify a PKCE challenge against a verifier.
pub fn verify_pkce(challenge: &str, verifier: &str) -> bool {
    use base64::Engine;
    use base64::engine::general_purpose::URL_SAFE_NO_PAD;
    let hash = Sha256::digest(verifier.as_bytes());
    let computed = URL_SAFE_NO_PAD.encode(hash);
    crate::constant_time::ct_eq_str(&computed, challenge)
}

#[cfg(test)]
mod tests {
    use super::*;

    const USER: &str = "did:plc:user";

    fn empty_registry() -> crate::catalog::LexiconCatalog {
        crate::catalog::LexiconCatalog::detached()
    }

    #[tokio::test]
    async fn validate_scopes_requires_atproto() {
        let reg = empty_registry();
        let result = validate_scopes(
            "transition:generic",
            "atproto transition:generic",
            USER,
            &reg,
        )
        .await;
        assert!(result.is_err());
    }

    #[tokio::test]
    async fn validate_scopes_atproto_only_always_passes() {
        let reg = empty_registry();
        let result = validate_scopes("atproto", "com.example.whatever", USER, &reg).await;
        assert!(result.is_ok());
    }

    #[tokio::test]
    async fn validate_scopes_subset_passes() {
        let reg = empty_registry();
        let result = validate_scopes(
            "atproto com.example.basic",
            "atproto com.example.basic com.example.advanced",
            USER,
            &reg,
        )
        .await;
        assert!(result.is_ok());
    }

    #[tokio::test]
    async fn validate_scopes_excess_scope_fails() {
        let reg = empty_registry();
        let result = validate_scopes(
            "atproto com.example.basic com.example.advanced",
            "atproto com.example.basic",
            USER,
            &reg,
        )
        .await;
        assert!(result.is_err());
    }

    #[tokio::test]
    async fn validate_scopes_transition_generic_requires_registration() {
        let reg = empty_registry();
        let result = validate_scopes("atproto transition:generic", "atproto", USER, &reg).await;
        assert!(result.is_err());

        let result = validate_scopes(
            "atproto transition:generic",
            "atproto transition:generic",
            USER,
            &reg,
        )
        .await;
        assert!(result.is_ok());
    }

    #[tokio::test]
    async fn a_registration_within_the_grant_has_nothing_beyond_it() {
        let reg = empty_registry();
        let space = "space:com.example.forum?authority=*&manage=create";
        assert!(
            scopes_beyond_grant(
                &format!("atproto {space}"),
                &format!("atproto {space}"),
                USER,
                &reg
            )
            .await
            .is_empty()
        );
        // A narrower request than the grant is within it.
        assert!(
            scopes_beyond_grant(
                "atproto repo:com.example.post?action=create",
                "atproto repo:com.example.post",
                USER,
                &reg,
            )
            .await
            .is_empty()
        );
    }

    #[tokio::test]
    async fn a_registration_beyond_the_grant_names_what_was_not_granted() {
        let reg = empty_registry();
        let space = "space:com.example.forum?authority=*&manage=create&manage=delete&collection=*";
        let missing = scopes_beyond_grant(
            &format!("atproto repo:com.example.post {space}"),
            "atproto repo:com.example.post",
            USER,
            &reg,
        )
        .await;
        assert_eq!(missing, vec![space.to_string()]);

        // Every action counts: a grant of create alone does not cover delete.
        let missing = scopes_beyond_grant(
            "atproto repo:com.example.post?action=create&action=delete",
            "atproto repo:com.example.post?action=create",
            USER,
            &reg,
        )
        .await;
        assert_eq!(missing.len(), 1, "{missing:?}");
    }

    #[tokio::test]
    async fn a_registered_include_is_covered_by_its_expanded_grant() {
        // The server answers with the set already expanded, so the registered
        // `include:` is checked permission by permission.
        let reg = empty_registry();
        let raw = serde_json::json!({
            "lexicon": 1,
            "id": "com.example.authBasic",
            "defs": { "main": { "type": "permission-set", "permissions": [
                { "type": "permission", "resource": "repo", "collection": ["com.example.profile"] }
            ] } }
        });
        reg.upsert(crate::lexicon::ParsedLexicon::parse(raw, 1, None).unwrap())
            .await;

        let expanded = "atproto repo:com.example.profile?action=create \
                        repo:com.example.profile?action=update repo:com.example.profile?action=delete";
        assert!(
            scopes_beyond_grant(
                "atproto include:com.example.authBasic",
                expanded,
                USER,
                &reg
            )
            .await
            .is_empty()
        );
        assert_eq!(
            scopes_beyond_grant(
                "atproto include:com.example.authBasic",
                "atproto repo:com.example.profile?action=create",
                USER,
                &reg,
            )
            .await,
            vec!["include:com.example.authBasic".to_string()]
        );
    }

    async fn groups_registry() -> crate::catalog::LexiconCatalog {
        let reg = empty_registry();
        let raw = serde_json::json!({
            "lexicon": 1,
            "id": "com.example.authGroups",
            "defs": { "main": { "type": "permission-set", "permissions": [
                { "type": "permission", "resource": "space", "spaceType": "com.example.meta",
                  "authority": "*", "skey": "self", "action": ["read"] },
                { "type": "permission", "resource": "space", "spaceType": "com.example.members",
                  "authority": "*", "skey": "self", "action": ["read", "create", "update", "delete"],
                  "collection": ["com.example.confirmation"] },
                { "type": "permission", "resource": "space", "spaceType": "com.example.inbox",
                  "authority": "self", "skey": "self", "action": ["read"], "manage": ["create"] },
                { "type": "permission", "resource": "rpc", "aud": "*", "lxm": ["com.example.requestJoin"] }
            ] } }
        });
        reg.upsert(crate::lexicon::ParsedLexicon::parse(raw, 1, None).unwrap())
            .await;
        reg
    }

    const GROUPS_SHARED: &str = "space:com.example.meta?authority=*&skey=self&action=read \
        space:com.example.members?authority=*&skey=self&collection=com.example.confirmation&action=read&action=create&action=update&action=delete \
        rpc:com.example.requestJoin?aud=*";

    /// The set as a PDS that writes the user's DID for `self` grants it.
    fn groups_grant_with_did(user: &str) -> String {
        format!(
            "atproto {GROUPS_SHARED} space:com.example.inbox?authority={user}&skey=self&action=read&manage=create"
        )
    }

    /// The same, percent-encoded and with the space type's collections on the
    /// bare grant, as a PDS that fills those in answers.
    fn groups_grant_encoded(user: &str) -> String {
        format!(
            "atproto {GROUPS_SHARED} space:com.example.inbox?authority={}&skey=self&collection=com.example.invite&action=read&manage=create",
            urlencoding::encode(user)
        )
    }

    #[tokio::test]
    async fn a_client_include_covers_its_set_granted_with_the_users_did() {
        let reg = groups_registry().await;
        let client = "atproto include:com.example.authGroups";
        for grant in [groups_grant_with_did(USER), groups_grant_encoded(USER)] {
            assert!(
                validate_scopes(&grant, client, USER, &reg).await.is_ok(),
                "{grant}"
            );
            assert!(
                validate_scopes(&grant, client, "did:plc:other", &reg)
                    .await
                    .is_err(),
                "a grant naming another user's inbox: {grant}"
            );
        }
    }

    #[tokio::test]
    async fn a_registered_include_is_covered_by_its_set_granted_with_the_users_did() {
        let reg = groups_registry().await;
        for grant in [groups_grant_with_did(USER), groups_grant_encoded(USER)] {
            assert!(
                scopes_beyond_grant("atproto include:com.example.authGroups", &grant, USER, &reg)
                    .await
                    .is_empty(),
                "{grant}"
            );
            assert!(
                scopes_beyond_grant(&grant, &grant, USER, &reg)
                    .await
                    .is_empty(),
                "{grant}"
            );
            assert_eq!(
                scopes_beyond_grant(
                    "atproto include:com.example.authGroups",
                    &grant,
                    "did:plc:other",
                    &reg
                )
                .await,
                vec!["include:com.example.authGroups".to_string()],
                "{grant}"
            );
        }
    }

    #[tokio::test]
    async fn a_self_authority_and_the_users_did_cover_each_other() {
        let reg = empty_registry();
        let named = format!("atproto space:com.example.inbox?authority={USER}&action=read");
        let implied = "atproto space:com.example.inbox?action=read";
        assert!(
            scopes_beyond_grant(&named, implied, USER, &reg)
                .await
                .is_empty()
        );
        assert!(
            scopes_beyond_grant(implied, &named, USER, &reg)
                .await
                .is_empty()
        );
        assert!(validate_scopes(&named, implied, USER, &reg).await.is_ok());
        assert_eq!(
            scopes_beyond_grant(&named, implied, "did:plc:other", &reg).await,
            vec![format!(
                "space:com.example.inbox?authority={USER}&action=read"
            )]
        );
    }

    #[tokio::test]
    async fn an_include_this_instance_cannot_resolve_is_not_covered() {
        let reg = empty_registry();
        assert_eq!(
            scopes_beyond_grant(
                "atproto include:com.attacker.unknownSet",
                "atproto",
                USER,
                &reg
            )
            .await,
            vec!["include:com.attacker.unknownSet".to_string()]
        );
        // Granted as the `include:` itself, it is covered without expanding.
        assert!(
            scopes_beyond_grant(
                "atproto include:com.attacker.unknownSet",
                "atproto include:com.attacker.unknownSet",
                USER,
                &reg,
            )
            .await
            .is_empty()
        );
    }

    #[tokio::test]
    async fn a_granted_include_covers_the_permissions_it_expands_to() {
        let reg = empty_registry();
        let raw = serde_json::json!({
            "lexicon": 1,
            "id": "com.example.authBasic",
            "defs": { "main": { "type": "permission-set", "permissions": [
                { "type": "permission", "resource": "repo", "collection": ["com.example.profile"] }
            ] } }
        });
        reg.upsert(crate::lexicon::ParsedLexicon::parse(raw, 1, None).unwrap())
            .await;

        assert!(
            scopes_beyond_grant(
                "atproto repo:com.example.profile?action=create",
                "atproto include:com.example.authBasic",
                USER,
                &reg,
            )
            .await
            .is_empty()
        );
        assert_eq!(
            scopes_beyond_grant(
                "atproto repo:com.example.other?action=create",
                "atproto include:com.example.authBasic",
                USER,
                &reg,
            )
            .await,
            vec!["repo:com.example.other?action=create".to_string()]
        );
    }

    #[tokio::test]
    async fn validate_scopes_expands_include_permission_set() {
        let reg = empty_registry();
        let raw = serde_json::json!({
            "lexicon": 1,
            "id": "com.example.authBasic",
            "defs": {
                "main": {
                    "type": "permission-set",
                    "permissions": [
                        {
                            "type": "permission",
                            "resource": "rpc",
                            "aud": "*",
                            "lxm": ["com.example.getProfile", "com.example.putProfile"]
                        },
                        {
                            "type": "permission",
                            "resource": "repo",
                            "collection": ["com.example.profile"]
                        }
                    ]
                }
            }
        });
        let parsed = crate::lexicon::ParsedLexicon::parse(raw, 1, None).unwrap();
        reg.upsert(parsed).await;

        let result = validate_scopes(
            "atproto rpc:com.example.getProfile?aud=* repo:com.example.profile?action=create",
            "atproto include:com.example.authBasic",
            USER,
            &reg,
        )
        .await;
        assert!(result.is_ok(), "{result:?}");

        let result = validate_scopes(
            "atproto rpc:com.example.notAllowed?aud=*",
            "atproto include:com.example.authBasic",
            USER,
            &reg,
        )
        .await;
        assert!(result.is_err());
    }

    /// A permission set may only grant NSIDs under its own authority group.
    ///
    /// Without this, publishing a permission-set lexicon would be enough to
    /// vouch for someone else's collections. This check did not exist before
    /// the shared crate; it is the reason adopting it is a behaviour change.
    #[tokio::test]
    async fn include_cannot_grant_another_authoritys_collection() {
        let reg = empty_registry();
        let raw = serde_json::json!({
            "lexicon": 1,
            "id": "com.example.authBasic",
            "defs": {
                "main": {
                    "type": "permission-set",
                    "permissions": [
                        {
                            "type": "permission",
                            "resource": "repo",
                            "collection": ["com.example.profile"]
                        },
                        {
                            "type": "permission",
                            "resource": "repo",
                            "collection": ["app.bsky.feed.post"]
                        }
                    ]
                }
            }
        });
        let parsed = crate::lexicon::ParsedLexicon::parse(raw, 1, None).unwrap();
        reg.upsert(parsed).await;

        // Its own authority: granted.
        assert!(
            validate_scopes(
                "atproto repo:com.example.profile?action=create",
                "atproto include:com.example.authBasic",
                USER,
                &reg,
            )
            .await
            .is_ok()
        );

        // Someone else's: dropped during expansion, so never granted.
        assert!(
            validate_scopes(
                "atproto repo:app.bsky.feed.post?action=create",
                "atproto include:com.example.authBasic",
                USER,
                &reg,
            )
            .await
            .is_err()
        );
    }

    /// Containment is all-or-nothing *per permission entry*, not per NSID: one
    /// entry listing a foreign collection alongside its own grants neither.
    /// Splitting them into separate entries is what keeps the local one.
    #[tokio::test]
    async fn include_drops_a_whole_entry_that_reaches_outside_its_authority() {
        let reg = empty_registry();
        let raw = serde_json::json!({
            "lexicon": 1,
            "id": "com.example.authBasic",
            "defs": {
                "main": {
                    "type": "permission-set",
                    "permissions": [
                        {
                            "type": "permission",
                            "resource": "repo",
                            "collection": ["com.example.profile", "app.bsky.feed.post"]
                        }
                    ]
                }
            }
        });
        let parsed = crate::lexicon::ParsedLexicon::parse(raw, 1, None).unwrap();
        reg.upsert(parsed).await;

        for scope in [
            "atproto repo:com.example.profile?action=create",
            "atproto repo:app.bsky.feed.post?action=create",
        ] {
            assert!(
                validate_scopes(scope, "atproto include:com.example.authBasic", USER, &reg)
                    .await
                    .is_err(),
                "{scope} should not be granted by a mixed-authority entry"
            );
        }
    }

    /// An `rpc` permission with no audience is not expressible, so a permission
    /// set declaring one expands to nothing. This used to emit a bare
    /// `rpc:<lxm>`, which the grammar rejects — meaning it matched nothing
    /// anyway, just less visibly.
    #[tokio::test]
    async fn include_rpc_without_an_audience_grants_nothing() {
        let reg = empty_registry();
        let raw = serde_json::json!({
            "lexicon": 1,
            "id": "com.example.authBasic",
            "defs": {
                "main": {
                    "type": "permission-set",
                    "permissions": [
                        {
                            "type": "permission",
                            "resource": "rpc",
                            "lxm": ["com.example.getProfile"]
                        }
                    ]
                }
            }
        });
        let parsed = crate::lexicon::ParsedLexicon::parse(raw, 1, None).unwrap();
        reg.upsert(parsed).await;

        assert!(
            validate_scopes(
                "atproto rpc:com.example.getProfile?aud=*",
                "atproto include:com.example.authBasic",
                USER,
                &reg,
            )
            .await
            .is_err()
        );
    }

    /// Subsetting is per-action: a client registered for `create` alone does
    /// not satisfy a token asking for every action on the same collection.
    #[tokio::test]
    async fn validate_scopes_subsetting_is_per_action() {
        let reg = empty_registry();

        assert!(
            validate_scopes(
                "atproto repo:com.example.post?action=create",
                "atproto repo:com.example.post?action=create&action=update",
                USER,
                &reg,
            )
            .await
            .is_ok()
        );

        // The bare form grants all three, which `?action=create` does not cover.
        assert!(
            validate_scopes(
                "atproto repo:com.example.post",
                "atproto repo:com.example.post?action=create",
                USER,
                &reg,
            )
            .await
            .is_err()
        );
    }

    #[tokio::test]
    async fn validate_scopes_repo_collection_allowed_with_transition_generic() {
        let reg = empty_registry();
        let result = validate_scopes(
            "atproto transition:generic repo?collection=com.example.profile&collection=com.example.post",
            "atproto transition:generic",
            USER,
            &reg,
        )
        .await;
        assert!(result.is_ok());
    }

    #[tokio::test]
    async fn validate_scopes_repo_collection_allowed_with_expanded_permissions() {
        let reg = empty_registry();
        let raw = serde_json::json!({
            "lexicon": 1,
            "id": "com.example.authBasic",
            "defs": {
                "main": {
                    "type": "permission-set",
                    "permissions": [
                        {
                            "type": "permission",
                            "resource": "repo",
                            "collection": ["com.example.profile", "com.example.post"]
                        }
                    ]
                }
            }
        });
        let parsed = crate::lexicon::ParsedLexicon::parse(raw, 1, None).unwrap();
        reg.upsert(parsed).await;

        let result = validate_scopes(
            "atproto repo?collection=com.example.profile&collection=com.example.post",
            "atproto include:com.example.authBasic",
            USER,
            &reg,
        )
        .await;
        assert!(result.is_ok());
    }

    #[tokio::test]
    async fn validate_scopes_repo_collection_rejected_without_permission() {
        let reg = empty_registry();
        let result = validate_scopes(
            "atproto repo?collection=com.example.profile",
            "atproto",
            USER,
            &reg,
        )
        .await;
        assert!(result.is_err());
    }

    #[tokio::test]
    async fn validate_scopes_repo_collection_rejected_partial_match() {
        let reg = empty_registry();
        let raw = serde_json::json!({
            "lexicon": 1,
            "id": "com.example.authBasic",
            "defs": {
                "main": {
                    "type": "permission-set",
                    "permissions": [
                        {
                            "type": "permission",
                            "resource": "repo",
                            "collection": ["com.example.profile"]
                        }
                    ]
                }
            }
        });
        let parsed = crate::lexicon::ParsedLexicon::parse(raw, 1, None).unwrap();
        reg.upsert(parsed).await;

        let result = validate_scopes(
            "atproto repo?collection=com.example.profile&collection=com.example.secret",
            "atproto include:com.example.authBasic",
            USER,
            &reg,
        )
        .await;
        assert!(result.is_err());
    }

    #[tokio::test]
    async fn validate_scopes_bare_repo_collection_allowed_with_expanded_permissions() {
        let reg = empty_registry();
        let raw = serde_json::json!({
            "lexicon": 1,
            "id": "com.example.authBasic",
            "defs": {
                "main": {
                    "type": "permission-set",
                    "permissions": [
                        {
                            "type": "permission",
                            "resource": "repo",
                            "collection": ["com.example.profile", "com.example.post"]
                        }
                    ]
                }
            }
        });
        let parsed = crate::lexicon::ParsedLexicon::parse(raw, 1, None).unwrap();
        reg.upsert(parsed).await;

        let result = validate_scopes(
            "atproto repo:com.example.profile",
            "atproto include:com.example.authBasic",
            USER,
            &reg,
        )
        .await;
        assert!(result.is_ok());
    }

    #[tokio::test]
    async fn validate_scopes_bare_repo_collection_rejected_without_permission() {
        let reg = empty_registry();
        let result =
            validate_scopes("atproto repo:com.example.secret", "atproto", USER, &reg).await;
        assert!(result.is_err());
    }

    #[test]
    fn verify_pkce_valid() {
        use base64::Engine;
        use base64::engine::general_purpose::URL_SAFE_NO_PAD;

        let verifier = "test-verifier-string-12345678901234567890";
        let hash = sha2::Sha256::digest(verifier.as_bytes());
        let challenge = URL_SAFE_NO_PAD.encode(hash);

        assert!(verify_pkce(&challenge, verifier));
    }

    #[test]
    fn verify_pkce_invalid() {
        assert!(!verify_pkce("wrong-challenge", "some-verifier"));
    }
}
