use crate::AppState;
use crate::auth::middleware::Claims;
use crate::error::AppError;
use crate::spaces::types::{MemberAccess, Space};
use happyview_scopes::SpaceTarget;

/// Check whether the caller may read a specific target repo.
///
/// Space credentials always grant full read (they were already authorized by the
/// credential issuance flow). OAuth/session callers are limited by their membership
/// access level.
pub fn check_read_access(
    caller_did: &str,
    target_repo_did: &str,
    access: MemberAccess,
    has_space_credential: bool,
) -> Result<(), AppError> {
    if has_space_credential {
        return Ok(());
    }
    if !access.can_read() {
        return Err(AppError::Forbidden(
            "you do not have read access to this space".into(),
        ));
    }
    if access.restricted_to_own_records() && caller_did != target_repo_did {
        return Err(AppError::Forbidden(
            "read_self access only permits reading your own repo".into(),
        ));
    }
    Ok(())
}

/// Check whether the caller may call getDelegationToken.
///
/// Requires full `read` access — `read_self` members cannot obtain delegation tokens.
pub fn check_delegation_token_access(
    access: MemberAccess,
    has_space_credential: bool,
) -> Result<(), AppError> {
    if has_space_credential {
        return Ok(());
    }
    if !access.can_read() {
        return Err(AppError::Forbidden(
            "you do not have read access to this space".into(),
        ));
    }
    if access.restricted_to_own_records() {
        return Err(AppError::Forbidden(
            "read_self access does not permit obtaining delegation tokens".into(),
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn read_access_allows_any_repo() {
        assert!(
            check_read_access("did:plc:alice", "did:plc:bob", MemberAccess::READ, false).is_ok()
        );
    }

    #[test]
    fn read_self_member_may_only_read_their_own_repo() {
        assert!(
            check_read_access("did:plc:me", "did:plc:me", MemberAccess::READ_SELF, false).is_ok()
        );
        assert!(
            check_read_access(
                "did:plc:me",
                "did:plc:other",
                MemberAccess::READ_SELF,
                false
            )
            .is_err()
        );
    }

    #[test]
    fn write_without_read_is_representable_and_denies_reads() {
        // A writer need not also be a reader.
        let access = MemberAccess {
            read: false,
            write: true,
            read_self: false,
        };
        assert!(check_read_access("did:plc:me", "did:plc:other", access, false).is_err());
        assert!(access.can_write());
    }

    #[test]
    fn a_space_credential_grants_read_regardless_of_membership() {
        let none = MemberAccess {
            read: false,
            write: false,
            read_self: false,
        };
        assert!(check_read_access("did:plc:me", "did:plc:other", none, true).is_ok());
    }

    #[test]
    fn delegation_tokens_require_unrestricted_read() {
        assert!(check_delegation_token_access(MemberAccess::READ, false).is_ok());
        assert!(check_delegation_token_access(MemberAccess::WRITE, false).is_ok());
        assert!(check_delegation_token_access(MemberAccess::READ_SELF, false).is_err());
    }

    #[test]
    fn union_takes_the_most_permissive_on_each_axis() {
        let merged = MemberAccess::READ_SELF.union(MemberAccess::READ);
        assert!(merged.can_read());
        assert!(!merged.restricted_to_own_records());

        let merged = MemberAccess::READ_SELF.union(MemberAccess::READ_SELF);
        assert!(merged.restricted_to_own_records());

        let merged = MemberAccess::READ.union(MemberAccess::WRITE);
        assert!(merged.can_write());
    }

    #[test]
    fn union_with_a_path_that_reads_nothing_keeps_read_self() {
        let write_only = MemberAccess {
            read: false,
            write: true,
            read_self: false,
        };
        let merged = MemberAccess::READ_SELF.union(write_only);
        assert!(merged.can_read() && merged.can_write());
        assert!(merged.restricted_to_own_records());
        let merged = write_only.union(MemberAccess::READ_SELF);
        assert!(merged.restricted_to_own_records());
    }
}

// ---------------------------------------------------------------------------
// OAuth `space:` scope enforcement
// ---------------------------------------------------------------------------

/// The repo a `clearRecords` would empty, as its grant check needs to know it.
pub enum ClearedRepo<'a> {
    /// Held here: these are the collections it holds.
    Here(&'a [String]),
    /// Held on the author's PDS. HappyView's copy may not list every
    /// collection the PDS holds, so the grant must cover them all.
    OnPds,
}

/// The grants `clearRecords` needs: `delete` on every collection it removes.
pub async fn require_clear_scope(
    state: &AppState,
    claims: &Claims,
    space: &Space,
    repo: ClearedRepo<'_>,
) -> Result<(), AppError> {
    let delete = |collection| SpaceTarget::Write {
        action: happyview_scopes::SpaceAction::Delete,
        collection,
    };
    match repo {
        ClearedRepo::OnPds => require_space_scope(state, claims, space, delete("*")).await,
        ClearedRepo::Here(collections) => {
            for collection in collections {
                require_space_scope(state, claims, space, delete(collection)).await?;
            }
            Ok(())
        }
    }
}

/// Refuse the request unless the caller's session holds a covering `space:` grant.
///
/// Two independent gates guard a space, and both must pass: the member list says
/// what the *user* may do, and the `space:` scope says what the *app* may do on
/// their behalf. A member with read access still cannot read through an app that
/// was never granted it.
///
/// Returns `Ok` when the granted scopes are not knowable: a first-party cookie
/// session, where the user acts directly rather than through an app, so there is
/// no delegated grant to check. The proxy path in `src/xrpc/mod.rs` skips in the
/// same case, but there the user's PDS still enforces scopes; here HappyView is
/// the authority. The skip therefore covers only sessions that carry no scope at
/// all, never a session whose scope lacks the grant.
pub async fn require_space_scope(
    state: &AppState,
    claims: &Claims,
    space: &Space,
    target: SpaceTarget<'_>,
) -> Result<(), AppError> {
    check_space_scope(
        state,
        claims,
        Some(space),
        false,
        &space.type_nsid,
        &space.authority_did,
        &space.skey,
        target,
    )
    .await
}

/// [`require_space_scope`] for a space named by its address, which need not
/// exist yet: `createSpace` checks `manage=create` before there is a space.
/// A space created here gets a DID of its own, unknown until it exists, so a
/// grant covers creating one only with `authority=*`; callers pass `*`.
///
/// A grant that names no collections gets the ones the space type's
/// declaration lists, as Proposal 0016 defines the default, resolved now
/// rather than when the session was granted.
pub async fn require_space_scope_at(
    state: &AppState,
    claims: &Claims,
    space_type: &str,
    authority: &str,
    skey: &str,
    target: SpaceTarget<'_>,
) -> Result<(), AppError> {
    check_space_scope(
        state, claims, None, false, space_type, authority, skey, target,
    )
    .await
}

/// The grant `listSpaces` needs: `read_self` over the filter it was given,
/// where a filter left out is `*`. An unfiltered listing therefore needs
/// `space:*?authority=*`, as Proposal 0016 says.
pub async fn require_space_listing_scope(
    state: &AppState,
    claims: &Claims,
    space_type: Option<&str>,
    authority: Option<&str>,
) -> Result<(), AppError> {
    check_space_scope(
        state,
        claims,
        None,
        true,
        space_type.unwrap_or("*"),
        authority.unwrap_or("*"),
        "*",
        SpaceTarget::ReadSelf,
    )
    .await
}

/// The check behind all three: `space` is the space the request resolved, or
/// `None` for one not created yet or for a listing (`listing`), which names
/// no one space.
#[allow(clippy::too_many_arguments)]
async fn check_space_scope(
    state: &AppState,
    claims: &Claims,
    space: Option<&Space>,
    listing: bool,
    space_type: &str,
    authority: &str,
    skey: &str,
    target: SpaceTarget<'_>,
) -> Result<(), AppError> {
    let (Some(client_key), Some(dpop_key_id)) = (claims.client_key(), claims.dpop_key_id()) else {
        return Ok(());
    };

    let api_client_id = crate::repo::session::get_dpop_client_id(state, client_key).await?;
    let Some(scopes) = crate::oauth::sessions::get_dpop_session_scopes(
        &state.db,
        state.db_backend,
        &api_client_id,
        dpop_key_id,
    )
    .await?
    else {
        // DPoP claims with no session behind them hold no grant at all.
        return Err(AppError::Forbidden(
            "this session is not authorized for this space: no session is registered for it".into(),
        ));
    };

    let declared = state
        .lexicons
        .get_space_declaration(space_type)
        .await
        .and_then(|d| d.space_collections)
        .unwrap_or_default();
    let covered_by = |scopes: &str| {
        grants_cover(
            scopes,
            claims.did(),
            &declared,
            space_type,
            authority,
            skey,
            target,
        )
    };
    if !covered_by(&scopes) {
        return Err(not_authorized(space_type, authority, skey, target));
    }
    // The registered scopes are the app's word; the session also needs
    // what its authorization server granted to cover the target. A grant
    // that cannot be read refuses rather than falling back.
    let encryption_key = state
        .config
        .keyring()
        .ok_or_else(|| AppError::Internal("TOKEN_ENCRYPTION_KEY not configured".into()))?;
    let granted = crate::oauth::pds_write::verified_granted_scope(
        &state.http,
        &state.db,
        state.db_backend,
        &encryption_key,
        &state.oauth,
        &state.config.plc_url,
        &api_client_id,
        claims.did(),
        dpop_key_id,
    )
    .await
    .map_err(|e| {
        tracing::warn!(error = %e, "could not confirm a session's grant for a space request");
        AppError::Forbidden(
            "HappyView could not confirm this session's grant with its authorization \
             server, so it is not authorized for this space. Sign in again."
                .into(),
        )
    })?;
    if covered_by(&granted) {
        return Ok(());
    }

    // The polyfill path: a repo HappyView holds, for a user whose PDS can't
    // grant `space:`, within the scopes the session registered.
    // Only creating a space and listing spaces have none resolved: anything
    // else without one fails closed.
    let creating = space.is_none()
        && authority == "*"
        && matches!(
            target,
            SpaceTarget::Manage(happyview_scopes::ManageOp::Create)
        );
    // A listing on the polyfill path lists the spaces HappyView holds for the
    // user, so it is anchored the way creating one is.
    let unanchored = creating || (space.is_none() && listing);
    if polyfill_path_applies(
        state,
        claims,
        &api_client_id,
        dpop_key_id,
        space,
        unanchored,
    )
    .await?
    {
        use crate::spaces::polyfill_consent as consent;
        if !consent::client_requires_consent(state, &api_client_id).await? {
            return Ok(());
        }
        if let Some(did) = consent::instance_did(state).await
            && consent::grants_polyfill(&granted, &did)
        {
            return Ok(());
        }
        return Err(consent::consent_needed(state).await);
    }

    Err(not_authorized(space_type, authority, skey, target))
}

/// Whether the caller's repo in the space is held by HappyView and their PDS
/// is known not to serve spaces: the case the polyfill path is for. The
/// verdict is served from cache and refreshed in the background; one that
/// isn't conclusive keeps the path shut.
async fn polyfill_path_applies(
    state: &AppState,
    claims: &Claims,
    api_client_id: &str,
    dpop_key_id: &str,
    space: Option<&Space>,
    unanchored: bool,
) -> Result<bool, AppError> {
    use crate::spaces::polyfill_consent as consent;
    if !consent::repo_is_held_here(state, claims.did(), space, unanchored).await? {
        return Ok(false);
    }
    // The PDS registration verified for the session; without one, the path
    // isn't known to apply.
    let Some(pds) = consent::session_pds(state, api_client_id, dpop_key_id).await? else {
        return Ok(false);
    };
    let session = consent::ProbeSession {
        did: claims.did().to_string(),
        api_client_id: api_client_id.to_string(),
        dpop_key_id: dpop_key_id.to_string(),
    };
    Ok(consent::cached_verdict(state, &pds, Some(session)).await == consent::Verdict::Absent)
}

fn not_authorized(
    space_type: &str,
    authority: &str,
    skey: &str,
    target: SpaceTarget<'_>,
) -> AppError {
    let needed = match target {
        SpaceTarget::Manage(op) => format!("&manage={}", op.as_str()),
        _ => String::new(),
    };
    AppError::Forbidden(format!(
        "this session is not authorized for this space: it needs a space: grant covering \
         {space_type}?authority={authority}&skey={skey}{needed}. Scopes are fixed when a \
         session is created, so this needs a new authorization."
    ))
}

/// Whether the session's `scopes` cover `target` in the space at
/// (`space_type`, `authority`, `skey`), for the user `user_did`, with a grant
/// that names no collections taking `declared` for a grant of this space type.
pub(crate) fn grants_cover(
    scopes: &str,
    user_did: &str,
    declared: &[String],
    space_type: &str,
    authority: &str,
    skey: &str,
    target: SpaceTarget<'_>,
) -> bool {
    // A bare grant takes the declaration's collections as its own. Only NSIDs
    // count: the declaration is the lexicon author's, not the user's consent,
    // so a `*` there must not widen a grant to every collection.
    let declared: Vec<String> = declared
        .iter()
        .filter(|c| happyview_nsid::validate_nsid(c).is_ok())
        .cloned()
        .collect();
    scopes
        .split_whitespace()
        .filter_map(happyview_scopes::SpacePermission::parse)
        .map(|p| {
            // A `*` space type has no declaration to draw a default from.
            let defaults: &[String] = if p.space_type == space_type {
                &declared
            } else {
                &[]
            };
            p.with_resolved_authority(user_did)
                .with_default_collections(defaults)
        })
        .any(|p| p.matches(space_type, authority, skey, target))
}

/// Whether the session's `scopes` let `user_did` take `action` on some
/// collection in the space, with a bare grant taking `declared` as
/// [`grants_cover`] does: for a write that names no one collection.
pub(crate) fn grants_action_somewhere(
    scopes: &str,
    user_did: &str,
    declared: &[String],
    space_type: &str,
    authority: &str,
    skey: &str,
    action: happyview_scopes::SpaceAction,
) -> bool {
    let declared: Vec<String> = declared
        .iter()
        .filter(|c| happyview_nsid::validate_nsid(c).is_ok())
        .cloned()
        .collect();
    scopes
        .split_whitespace()
        .filter_map(happyview_scopes::SpacePermission::parse)
        .map(|p| {
            let defaults: &[String] = if p.space_type == space_type {
                &declared
            } else {
                &[]
            };
            p.with_resolved_authority(user_did)
                .with_default_collections(defaults)
        })
        .any(|p| p.allows_action_somewhere(space_type, authority, skey, action))
}

/// The collections a space type declares, which a bare `space:` grant for it
/// takes as its own.
pub(crate) async fn declared_collections(state: &crate::AppState, space_type: &str) -> Vec<String> {
    state
        .lexicons
        .get_space_declaration(space_type)
        .await
        .and_then(|d| d.space_collections)
        .unwrap_or_default()
}

#[cfg(test)]
mod grant_tests {
    use super::grants_cover;
    use happyview_scopes::{ManageOp, SpaceAction, SpaceTarget};

    const USER: &str = "did:plc:user";
    const SPACE: &str = "did:plc:space";

    fn covers(scopes: &str, declared: &[&str], target: SpaceTarget<'_>) -> bool {
        let declared: Vec<String> = declared.iter().map(|s| s.to_string()).collect();
        grants_cover(
            scopes,
            USER,
            &declared,
            "com.example.forum",
            SPACE,
            "main",
            target,
        )
    }

    fn write(collection: &str) -> SpaceTarget<'_> {
        SpaceTarget::Write {
            action: SpaceAction::Create,
            collection,
        }
    }

    #[test]
    fn a_bare_grant_writes_the_declared_collections() {
        let grant = "space:com.example.forum?authority=*";
        assert!(covers(
            grant,
            &["com.example.post"],
            write("com.example.post")
        ));
        assert!(!covers(
            grant,
            &["com.example.post"],
            write("com.example.other")
        ));
        assert!(!covers(grant, &[], write("com.example.post")));
    }

    #[test]
    fn a_declared_wildcard_or_non_nsid_is_no_default() {
        let grant = "space:com.example.forum?authority=*";
        for declared in ["*", "com.example.*", "not an nsid"] {
            assert!(
                !covers(grant, &[declared], write("com.example.post")),
                "{declared}"
            );
        }
        assert!(covers(
            grant,
            &["*", "com.example.post"],
            write("com.example.post")
        ));
    }

    #[test]
    fn named_collections_replace_the_default() {
        let grant = "space:com.example.forum?authority=*&collection=com.example.other";
        assert!(covers(
            grant,
            &["com.example.post"],
            write("com.example.other")
        ));
        assert!(!covers(
            grant,
            &["com.example.post"],
            write("com.example.post")
        ));
    }

    #[test]
    fn manage_needs_its_own_parameter() {
        let target = SpaceTarget::Manage(ManageOp::Update);
        assert!(!covers("space:com.example.forum?authority=*", &[], target));
        assert!(covers(
            "space:com.example.forum?authority=*&manage=update",
            &[],
            target
        ));
        assert!(!covers(
            "space:com.example.forum?authority=*&manage=delete",
            &[],
            target
        ));
    }

    #[test]
    fn a_bare_grant_covers_only_the_users_own_did() {
        assert!(!covers(
            "space:com.example.forum?manage=update",
            &[],
            SpaceTarget::Manage(ManageOp::Update)
        ));
    }
}

#[cfg(test)]
pub(crate) mod space_scope_gate_tests {
    use super::*;
    use crate::db::adapt_sql;
    use crate::spaces::types::{AppAccess, Policy, SpaceConfig};

    pub(crate) const USER: &str = "did:plc:aaaaaaaaaaaaaaaaaaaaaaaa";

    fn a_space() -> Space {
        Space {
            id: "sp1".into(),
            did: USER.into(),
            authority_did: USER.into(),
            creator_did: USER.into(),
            type_nsid: "com.example.forum".into(),
            skey: "main".into(),
            display_name: None,
            description: None,
            read_policy: Policy::MemberList,
            write_policy: Policy::MemberList,
            app_access: AppAccess::Open,
            config: SpaceConfig::default(),
            revision: None,
            created_at: String::new(),
            updated_at: String::new(),
        }
    }

    /// Seed an API client plus a DPoP session carrying `scopes`, which its
    /// authorization server granted in full, and return claims naming them.
    pub(crate) async fn session_with_scopes(state: &AppState, scopes: &str) -> Claims {
        session_with_grant(state, scopes, Some(scopes)).await
    }

    /// [`session_with_scopes`] for a session registered with `scopes` whose
    /// authorization server granted `granted`, cached with a live access token.
    /// `None` leaves no grant on record and the token expired, so reading the
    /// grant needs a refresh this seeded session cannot make.
    pub(crate) async fn session_with_grant(
        state: &AppState,
        scopes: &str,
        granted: Option<&str>,
    ) -> Claims {
        let now = crate::db::now_rfc3339();
        let client_id = uuid::Uuid::new_v4().to_string();
        let client_key = format!("hvc_{}", uuid::Uuid::new_v4().simple());
        let dpop_key_id = uuid::Uuid::new_v4().to_string();

        let sql = adapt_sql(
            "INSERT INTO happyview_api_clients (id, client_key, client_secret_hash, name, client_id_url, client_uri, redirect_uris, scopes, client_type, is_active, created_by, created_at, updated_at) VALUES (?, ?, '', 'test', ?, '', '[]', '', 'confidential', 1, ?, ?, ?)",
            state.db_backend,
        );
        crate::db::query(&sql)
            .bind(&client_id)
            .bind(&client_key)
            .bind(format!("https://client.test/{client_id}"))
            .bind(USER)
            .bind(&now)
            .bind(&now)
            .execute(&state.db)
            .await
            .expect("seed api client");

        let sql = adapt_sql(
            "INSERT INTO happyview_dpop_keys (id, provision_id, api_client_id, private_key_enc, jwk_thumbprint, created_at) VALUES (?, ?, ?, X'00', '', ?)",
            state.db_backend,
        );
        crate::db::query(&sql)
            .bind(&dpop_key_id)
            .bind(uuid::Uuid::new_v4().to_string())
            .bind(&client_id)
            .bind(&now)
            .execute(&state.db)
            .await
            .expect("seed dpop key");

        let sql = adapt_sql(
            "INSERT INTO happyview_dpop_sessions (id, api_client_id, dpop_key_id, user_did, access_token_enc, scopes, granted_scope, token_expires_at, created_at, updated_at) VALUES (?, ?, ?, ?, X'00', ?, ?, ?, ?, ?)",
            state.db_backend,
        );
        let expires_at = match granted {
            Some(_) => (chrono::Utc::now() + chrono::Duration::hours(1)).to_rfc3339(),
            None => (chrono::Utc::now() - chrono::Duration::hours(1)).to_rfc3339(),
        };
        crate::db::query(&sql)
            .bind(uuid::Uuid::new_v4().to_string())
            .bind(&client_id)
            .bind(&dpop_key_id)
            .bind(USER)
            .bind(scopes)
            .bind(granted)
            .bind(&expires_at)
            .bind(&now)
            .bind(&now)
            .execute(&state.db)
            .await
            .expect("seed dpop session");

        Claims::for_test(USER, Some(&client_key), Some(&dpop_key_id))
    }

    async fn test_state() -> AppState {
        let pool = crate::test_support::migrated_memory_pool().await;
        crate::test_support::test_state_with_pool(pool)
    }

    #[tokio::test]
    async fn a_covering_grant_is_allowed() {
        let state = test_state().await;
        let claims = session_with_scopes(
            &state,
            &format!("atproto space:com.example.forum?authority={USER}"),
        )
        .await;

        require_space_scope(&state, &claims, &a_space(), SpaceTarget::Read)
            .await
            .expect("a covering grant must pass");
    }

    #[tokio::test]
    async fn a_registered_scope_the_server_did_not_grant_is_refused() {
        // The app registered a space grant; its authorization server granted
        // only `atproto`. The registered scope alone authorizes nothing.
        let state = test_state().await;
        let claims = session_with_grant(
            &state,
            &format!("atproto space:com.example.forum?authority={USER}"),
            Some("atproto"),
        )
        .await;

        let err = require_space_scope(&state, &claims, &a_space(), SpaceTarget::Read)
            .await
            .expect_err("a grant the server never made must be refused");
        assert!(matches!(err, AppError::Forbidden(_)), "{err:?}");
    }

    #[tokio::test]
    async fn a_grant_that_cannot_be_read_is_refused() {
        let state = test_state().await;
        let claims = session_with_grant(
            &state,
            &format!("atproto space:com.example.forum?authority={USER}"),
            None,
        )
        .await;

        let err = require_space_scope(&state, &claims, &a_space(), SpaceTarget::Read)
            .await
            .expect_err("an unconfirmed grant must not fall back to the registered scope");
        assert!(matches!(err, AppError::Forbidden(_)), "{err:?}");
    }

    #[tokio::test]
    async fn the_server_grant_alone_does_not_widen_the_registered_scope() {
        // Both must cover the target: a broad grant does not extend a session
        // the app registered more narrowly.
        let state = test_state().await;
        let claims = session_with_grant(
            &state,
            "atproto",
            Some(&format!("atproto space:com.example.forum?authority={USER}")),
        )
        .await;

        assert!(
            require_space_scope(&state, &claims, &a_space(), SpaceTarget::Read)
                .await
                .is_err()
        );
    }

    #[tokio::test]
    async fn dpop_claims_with_no_session_behind_them_are_refused() {
        let state = test_state().await;
        let claims = session_with_scopes(
            &state,
            &format!("atproto space:com.example.forum?authority={USER}"),
        )
        .await;
        crate::db::query("DELETE FROM happyview_dpop_sessions")
            .execute(&state.db)
            .await
            .unwrap();

        let err = require_space_scope(&state, &claims, &a_space(), SpaceTarget::Read)
            .await
            .expect_err("no session means no grant");
        assert!(matches!(err, AppError::Forbidden(_)), "{err:?}");
    }

    #[tokio::test]
    async fn a_self_grant_covers_the_callers_own_space() {
        // `authority` defaults to `self`, which is how an app asks for its user's
        // own spaces and how the PDS stores the grant.
        let state = test_state().await;
        let claims = session_with_scopes(&state, "atproto space:com.example.forum").await;

        require_space_scope(&state, &claims, &a_space(), SpaceTarget::Read)
            .await
            .expect("a self grant must cover a space whose authority is the caller");
    }

    #[tokio::test]
    async fn membership_is_not_enough_without_a_grant() {
        // The two gates are independent: this session belongs to the space
        // authority itself, and still cannot read through an app that was never
        // granted space access.
        let state = test_state().await;
        let claims = session_with_scopes(&state, "atproto repo:com.example.post").await;

        let err = require_space_scope(&state, &claims, &a_space(), SpaceTarget::Read)
            .await
            .expect_err("a session with no space: grant must be refused");
        assert!(matches!(err, AppError::Forbidden(_)));
    }

    #[tokio::test]
    async fn a_grant_for_another_space_type_does_not_carry_over() {
        let state = test_state().await;
        let claims =
            session_with_scopes(&state, &format!("space:com.example.other?authority={USER}")).await;

        assert!(
            require_space_scope(&state, &claims, &a_space(), SpaceTarget::Read)
                .await
                .is_err()
        );
    }

    #[tokio::test]
    async fn read_self_does_not_confer_whole_space_read() {
        // The narrower grant must not reach the rest of the space, which is what
        // gates getDelegationToken.
        let state = test_state().await;
        let claims = session_with_scopes(
            &state,
            &format!("space:com.example.forum?authority={USER}&action=read_self"),
        )
        .await;

        let space = a_space();
        assert!(
            require_space_scope(&state, &claims, &space, SpaceTarget::Read)
                .await
                .is_err()
        );
        require_space_scope(&state, &claims, &space, SpaceTarget::ReadSelf)
            .await
            .expect("read_self covers an own-repo read");
    }

    #[tokio::test]
    async fn a_session_with_no_knowable_scopes_is_not_gated() {
        let state = test_state().await;
        let claims = Claims::for_test(USER, None, None);

        require_space_scope(&state, &claims, &a_space(), SpaceTarget::Read)
            .await
            .expect("a cookie session has no scope to check");
    }

    #[tokio::test]
    async fn clearing_a_repo_here_needs_a_delete_on_each_collection_it_holds() {
        let state = test_state().await;
        let space = a_space();
        let held = [
            "com.example.post".to_string(),
            "com.example.like".to_string(),
        ];
        let both = session_with_scopes(
            &state,
            &format!(
                "space:com.example.forum?authority={USER}&collection=com.example.post&collection=com.example.like&action=delete"
            ),
        )
        .await;
        require_clear_scope(&state, &both, &space, ClearedRepo::Here(&held))
            .await
            .expect("a delete on every collection held clears the repo");

        let one = session_with_scopes(
            &state,
            &format!(
                "space:com.example.forum?authority={USER}&collection=com.example.post&action=delete"
            ),
        )
        .await;
        assert!(
            require_clear_scope(&state, &one, &space, ClearedRepo::Here(&held))
                .await
                .is_err(),
            "a collection without a delete grant blocks the clear"
        );

        let create_only = session_with_scopes(
            &state,
            &format!("space:com.example.forum?authority={USER}&collection=*&action=create"),
        )
        .await;
        assert!(
            require_clear_scope(&state, &create_only, &space, ClearedRepo::Here(&held))
                .await
                .is_err(),
            "a grant without delete clears nothing"
        );
    }

    #[tokio::test]
    async fn clearing_a_repo_on_its_pds_needs_a_delete_on_every_collection() {
        let state = test_state().await;
        let space = a_space();
        let named = session_with_scopes(
            &state,
            &format!(
                "space:com.example.forum?authority={USER}&collection=com.example.post&action=delete"
            ),
        )
        .await;
        assert!(
            require_clear_scope(&state, &named, &space, ClearedRepo::OnPds)
                .await
                .is_err(),
            "HappyView can't see every collection on the PDS, so named ones aren't enough"
        );

        let every = session_with_scopes(
            &state,
            &format!("space:com.example.forum?authority={USER}&collection=*&action=delete"),
        )
        .await;
        require_clear_scope(&state, &every, &space, ClearedRepo::OnPds)
            .await
            .expect("a delete on every collection clears a repo on its PDS");
    }
}
