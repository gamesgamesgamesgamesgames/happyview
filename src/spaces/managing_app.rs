//! HappyView as a space's managing app.
//!
//! A space HappyView created can move to another host: its DID becomes an
//! account on a spaces-capable PDS, whose policy for it is
//! `com.atproto.managedspace.policy` naming this instance as `managingApp`.
//! HappyView keeps the space's member list and policy, and answers the new
//! host's `com.atproto.managedspace.checkAccess` calls from them.
//!
//! The managing app is this instance's DID with the fragment
//! [`DEFAULT_FRAGMENT`], or the one an operator sets in
//! [`FRAGMENT_SETTING`]. [`ensure_entry`] publishes that service on the
//! instance's identity.
//!
//! A space is answered for only while it has a row in
//! `happyview_space_delegations`. Any other space, including one HappyView
//! still hosts, is `SpaceNotFound`.

use axum::Json;
use axum::extract::{Query, State};
use axum::http::StatusCode;
use serde::{Deserialize, Serialize};

use crate::AppState;
use crate::auth::middleware::XrpcClaims;
use crate::db::{DatabaseBackend, adapt_sql};
use crate::error::AppError;
use crate::spaces::SpaceUri;
use crate::spaces::types::Space;

pub const CHECK_ACCESS: &str = "com.atproto.managedspace.checkAccess";

/// The fragment of this instance's DID that names it as a managing app.
pub const DEFAULT_FRAGMENT: &str = "#happyview_spaces";

/// The service type published under the managing app's fragment.
pub const SERVICE_TYPE: &str = "HappyViewSpaces";

/// The setting an operator names another fragment in.
pub const FRAGMENT_SETTING: &str = "spaces.managing_app_fragment";

/// `checkAccess` calls one authority may make per minute. A host asks on each
/// credential it mints and each write it is notified of, so the limit is high;
/// it is there to bound a misbehaving host, not to shape normal traffic.
const CHECKS_PER_MINUTE: u32 = 1200;

/// Issuers tracked at once before idle ones are dropped.
const MAX_TRACKED_ISSUERS: usize = 10_000;

/// The fragment this instance answers `checkAccess` under, with its `#`.
pub async fn fragment(state: &AppState) -> String {
    let configured =
        crate::admin::settings::get_setting(&state.db, FRAGMENT_SETTING, state.db_backend)
            .await
            .map(|v| v.trim().to_string())
            .filter(|v| !v.is_empty() && v != "#");
    normalize_fragment(configured.as_deref().unwrap_or(DEFAULT_FRAGMENT))
}

fn normalize_fragment(value: &str) -> String {
    if value.starts_with('#') {
        value.to_string()
    } else {
        format!("#{value}")
    }
}

/// This instance's managing-app service identifier, `did#fragment`.
pub async fn managing_app(state: &AppState) -> Result<String, AppError> {
    let did = crate::auth::service_auth::instance_did(
        &state.db,
        state.db_backend,
        &state.config.public_url,
    )
    .await?;
    Ok(format!("{did}{}", fragment(state).await))
}

/// Publish the managing-app service on the instance's identity, opened to
/// `checkAccess` only. An existing entry under the fragment is left alone,
/// including one an operator has edited.
pub async fn ensure_entry(state: &AppState) -> Result<(), AppError> {
    let fragment = fragment(state).await;
    let now = crate::db::now_rfc3339();
    let created: Option<(i64,)> = crate::db::query_as(&adapt_sql(
        "INSERT INTO happyview_service_entries (fragment_id, service_type, access_mode, created_at, updated_at) \
         VALUES (?, ?, 'specific', ?, ?) ON CONFLICT (fragment_id) DO NOTHING RETURNING id",
        state.db_backend,
    ))
    .bind(&fragment)
    .bind(SERVICE_TYPE)
    .bind(&now)
    .bind(&now)
    .fetch_optional(&state.db)
    .await
    .map_err(|e| AppError::Internal(format!("failed to create the managing app entry: {e}")))?;
    if let Some((id,)) = created {
        crate::service_entries::add_entry_xrpcs(
            &state.db,
            state.db_backend,
            id,
            &[CHECK_ACCESS.to_string()],
        )
        .await?;
    }
    Ok(())
}

/// A space another host now serves, with this instance as its managing app.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Delegation {
    pub space_id: String,
    pub host: String,
    pub managing_app: String,
    pub delegated_at: String,
}

/// The delegation of `space_id`, if it has moved.
pub async fn delegation(
    pool: &sqlx::AnyPool,
    backend: DatabaseBackend,
    space_id: &str,
) -> Result<Option<Delegation>, AppError> {
    let row: Option<(String, String, String, String)> = crate::db::query_as(&adapt_sql(
        "SELECT space_id, host, managing_app, delegated_at FROM happyview_space_delegations WHERE space_id = ?",
        backend,
    ))
    .bind(space_id)
    .fetch_optional(pool)
    .await
    .map_err(|e| AppError::Internal(format!("failed to look up a space's delegation: {e}")))?;
    Ok(
        row.map(|(space_id, host, managing_app, delegated_at)| Delegation {
            space_id,
            host,
            managing_app,
            delegated_at,
        }),
    )
}

/// Record that `space_id` is now served by `host`, with `managing_app` as its
/// managing app. Replaces an earlier delegation of the space.
pub async fn record_delegation(
    executor: impl sqlx::Executor<'_, Database = sqlx::Any>,
    backend: DatabaseBackend,
    space_id: &str,
    host: &str,
    managing_app: &str,
) -> Result<(), AppError> {
    crate::db::query(&adapt_sql(
        "INSERT INTO happyview_space_delegations (space_id, host, managing_app, delegated_at) VALUES (?, ?, ?, ?) \
         ON CONFLICT (space_id) DO UPDATE SET host = excluded.host, managing_app = excluded.managing_app, \
         delegated_at = excluded.delegated_at",
        backend,
    ))
    .bind(space_id)
    .bind(host)
    .bind(managing_app)
    .bind(crate::db::now_rfc3339())
    .execute(executor)
    .await
    .map_err(|e| AppError::Internal(format!("failed to record a space's delegation: {e}")))?;
    Ok(())
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct CheckAccessParams {
    space: String,
    repo: Option<String>,
    client_id: Option<String>,
}

#[derive(Debug, Serialize, PartialEq, Eq)]
pub(crate) struct CheckAccessOutput {
    read: bool,
    write: bool,
}

fn space_not_found() -> AppError {
    AppError::XrpcError {
        status: StatusCode::BAD_REQUEST,
        code: "SpaceNotFound",
        message: "this instance is not the managing app of that space".into(),
    }
}

fn invalid(message: &str) -> AppError {
    AppError::XrpcError {
        status: StatusCode::BAD_REQUEST,
        code: "InvalidRequest",
        message: message.into(),
    }
}

/// `com.atproto.managedspace.checkAccess`, asked by the host of a space whose
/// managing app this instance is. Service auth from the space's authority,
/// addressed to the managing app.
pub(crate) async fn check_access(
    State(state): State<AppState>,
    claims: XrpcClaims,
    Query(params): Query<CheckAccessParams>,
) -> Result<Json<CheckAccessOutput>, AppError> {
    let sa = claims.service_auth.as_ref().ok_or_else(|| {
        AppError::Auth("service auth from the space's authority is required".into())
    })?;
    // Addressed to this instance as the managing app: not to a space DID it
    // holds, an account it hosts, or another of its services.
    if sa.space_audience.is_some()
        || sa.repo_audience.is_some()
        || sa.aud_fragment != fragment(&state).await
    {
        return Err(AppError::Forbidden(
            "service auth must be addressed to this instance's managing app".into(),
        ));
    }
    state.managing_app_issuers.charge(&sa.did)?;
    let answer = answer(&state, &sa.did, &params).await?;
    Ok(Json(answer))
}

/// The decision for a caller already authenticated as `issuer`.
async fn answer(
    state: &AppState,
    issuer: &str,
    params: &CheckAccessParams,
) -> Result<CheckAccessOutput, AppError> {
    let uri =
        SpaceUri::parse(&params.space).map_err(|_| invalid("space must be a space reference"))?;
    if uri.user_did.is_some() {
        return Err(invalid("space must name a space, not a record"));
    }
    if let Some(repo) = &params.repo
        && !repo.starts_with("did:")
    {
        return Err(invalid("repo must be a DID"));
    }
    let space: Space = crate::spaces::db::get_space_by_address(
        &state.db,
        state.db_backend,
        &uri.did,
        &uri.type_nsid,
        &uri.skey,
    )
    .await?
    .ok_or_else(space_not_found)?;
    if delegation(&state.db, state.db_backend, &space.id)
        .await?
        .is_none()
    {
        return Err(space_not_found());
    }
    // Only the space's authority asks about its space. Refused in the same
    // words as an unknown space, so a caller can't learn which spaces are
    // managed here by asking about other authorities' spaces.
    if issuer != space.authority_did {
        return Err(space_not_found());
    }
    let (read, write) = crate::spaces::auth::managed_access(
        state,
        &space,
        params.repo.as_deref(),
        params.client_id.as_deref(),
    )
    .await?;
    Ok(CheckAccessOutput { read, write })
}

/// Per-issuer one-minute windows of `checkAccess` calls.
#[derive(Default)]
pub struct IssuerLimits {
    issuers: dashmap::DashMap<String, (i64, u32)>,
}

impl IssuerLimits {
    pub fn charge(&self, issuer: &str) -> Result<(), AppError> {
        self.charge_at(issuer, chrono::Utc::now().timestamp())
    }

    fn charge_at(&self, issuer: &str, now: i64) -> Result<(), AppError> {
        if !self.issuers.contains_key(issuer) && self.issuers.len() >= MAX_TRACKED_ISSUERS {
            self.issuers.retain(|_, (start, _)| now - *start < 60);
        }
        let mut entry = self.issuers.entry(issuer.to_string()).or_insert((now, 0));
        let (start, count) = &mut *entry;
        if now - *start >= 60 {
            *start = now;
            *count = 0;
        }
        if *count >= CHECKS_PER_MINUTE {
            let retry_after = (60 - (now - *start)).max(1) as u64;
            return Err(AppError::RateLimited {
                retry_after,
                limit: CHECKS_PER_MINUTE,
                reset: (*start + 60) as u64,
            });
        }
        *count += 1;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::spaces::types::{AppAccess, MemberAccess, Policy, SpaceConfig};

    const AUTHORITY: &str = "did:plc:spaceauthority";
    const CREATOR: &str = "did:plc:creator";
    const MEMBER: &str = "did:plc:member";
    const READER: &str = "did:plc:reader";
    const STRANGER: &str = "did:plc:stranger";

    async fn state() -> AppState {
        crate::test_support::test_state_with_pool(crate::test_support::migrated_memory_pool().await)
    }

    async fn space(state: &AppState, read: Policy, write: Policy, apps: AppAccess) -> Space {
        let now = crate::db::now_rfc3339();
        let space = Space {
            id: uuid::Uuid::new_v4().to_string(),
            did: AUTHORITY.into(),
            authority_did: AUTHORITY.into(),
            creator_did: CREATOR.into(),
            type_nsid: "com.example.forum".into(),
            skey: uuid::Uuid::new_v4().to_string(),
            display_name: None,
            description: None,
            read_policy: read,
            write_policy: write,
            app_access: apps,
            config: SpaceConfig::default(),
            revision: None,
            created_at: now.clone(),
            updated_at: now,
        };
        crate::spaces::db::create_space(&state.db, state.db_backend, &space)
            .await
            .unwrap();
        space
    }

    async fn delegate(state: &AppState, space: &Space) {
        record_delegation(
            &state.db,
            state.db_backend,
            &space.id,
            "https://pds.example",
            "did:web:hv.example#happyview_spaces",
        )
        .await
        .unwrap();
    }

    async fn add_member(state: &AppState, space: &Space, did: &str, access: MemberAccess) {
        let member = crate::spaces::types::SpaceMember {
            id: uuid::Uuid::new_v4().to_string(),
            space_id: space.id.clone(),
            did: did.into(),
            access,
            is_delegation: false,
            granted_by: None,
            created_at: crate::db::now_rfc3339(),
        };
        crate::spaces::db::add_member(&state.db, state.db_backend, &member)
            .await
            .unwrap();
    }

    fn params(space: &Space, repo: Option<&str>, client: Option<&str>) -> CheckAccessParams {
        CheckAccessParams {
            space: format!("at:space/{}/{}/{}", space.did, space.type_nsid, space.skey),
            repo: repo.map(str::to_owned),
            client_id: client.map(str::to_owned),
        }
    }

    fn rw(read: bool, write: bool) -> CheckAccessOutput {
        CheckAccessOutput { read, write }
    }

    fn is_space_not_found(err: &AppError) -> bool {
        matches!(err, AppError::XrpcError { code, .. } if *code == "SpaceNotFound")
    }

    #[tokio::test]
    async fn a_member_list_answers_each_permission_separately() {
        let state = state().await;
        let space = space(
            &state,
            Policy::MemberList,
            Policy::MemberList,
            AppAccess::Open,
        )
        .await;
        delegate(&state, &space).await;
        add_member(&state, &space, MEMBER, MemberAccess::WRITE).await;
        add_member(&state, &space, READER, MemberAccess::READ).await;

        for (repo, expected) in [
            (MEMBER, rw(true, true)),
            (READER, rw(true, false)),
            (STRANGER, rw(false, false)),
            // The creator stands in for the authority's own account.
            (CREATOR, rw(true, true)),
        ] {
            let got = answer(&state, AUTHORITY, &params(&space, Some(repo), None))
                .await
                .unwrap();
            assert_eq!(got, expected, "{repo}");
        }
    }

    #[tokio::test]
    async fn a_read_with_no_repo_is_allowed_only_by_a_public_read_policy() {
        let state = state().await;
        let private = space(
            &state,
            Policy::MemberList,
            Policy::MemberList,
            AppAccess::Open,
        )
        .await;
        let public = space(&state, Policy::Public, Policy::MemberList, AppAccess::Open).await;
        delegate(&state, &private).await;
        delegate(&state, &public).await;

        let got = answer(&state, AUTHORITY, &params(&private, None, None))
            .await
            .unwrap();
        assert_eq!(got, rw(false, false));
        let got = answer(&state, AUTHORITY, &params(&public, None, None))
            .await
            .unwrap();
        assert_eq!(got, rw(true, false));
    }

    #[tokio::test]
    async fn an_allow_list_gates_reads_by_the_attested_client() {
        let state = state().await;
        let apps = AppAccess::AllowList {
            allowed: vec!["https://app.example/client-metadata.json".into()],
        };
        let space = space(&state, Policy::MemberList, Policy::MemberList, apps).await;
        delegate(&state, &space).await;
        add_member(&state, &space, MEMBER, MemberAccess::WRITE).await;

        let listed = params(
            &space,
            Some(MEMBER),
            Some("https://app.example/client-metadata.json"),
        );
        assert_eq!(
            answer(&state, AUTHORITY, &listed).await.unwrap(),
            rw(true, true)
        );
        let other = params(
            &space,
            Some(MEMBER),
            Some("https://other.example/client.json"),
        );
        assert_eq!(
            answer(&state, AUTHORITY, &other).await.unwrap(),
            rw(false, true)
        );
        let none = params(&space, Some(MEMBER), None);
        assert_eq!(
            answer(&state, AUTHORITY, &none).await.unwrap(),
            rw(false, true)
        );
    }

    #[tokio::test]
    async fn a_space_hosted_here_is_not_answered_for() {
        let state = state().await;
        let space = space(&state, Policy::Public, Policy::Public, AppAccess::Open).await;
        let err = answer(&state, AUTHORITY, &params(&space, Some(MEMBER), None))
            .await
            .unwrap_err();
        assert!(is_space_not_found(&err), "{err:?}");
    }

    #[tokio::test]
    async fn an_unknown_space_is_not_found() {
        let state = state().await;
        let p = CheckAccessParams {
            space: "at:space/did:plc:nobody/com.example.forum/main".into(),
            repo: None,
            client_id: None,
        };
        let err = answer(&state, AUTHORITY, &p).await.unwrap_err();
        assert!(is_space_not_found(&err), "{err:?}");
    }

    #[tokio::test]
    async fn only_the_spaces_authority_is_answered() {
        let state = state().await;
        let space = space(&state, Policy::Public, Policy::Public, AppAccess::Open).await;
        delegate(&state, &space).await;
        let err = answer(
            &state,
            "did:plc:someoneelse",
            &params(&space, Some(MEMBER), None),
        )
        .await
        .unwrap_err();
        assert!(is_space_not_found(&err), "{err:?}");
    }

    #[tokio::test]
    async fn the_legacy_space_uri_form_is_accepted() {
        let state = state().await;
        let space = space(&state, Policy::Public, Policy::MemberList, AppAccess::Open).await;
        delegate(&state, &space).await;
        let p = CheckAccessParams {
            space: format!(
                "at://{}/space/{}/{}",
                space.did, space.type_nsid, space.skey
            ),
            repo: None,
            client_id: None,
        };
        assert_eq!(
            answer(&state, AUTHORITY, &p).await.unwrap(),
            rw(true, false)
        );
    }

    #[tokio::test]
    async fn a_record_uri_or_a_non_did_repo_is_refused() {
        let state = state().await;
        let space = space(&state, Policy::Public, Policy::Public, AppAccess::Open).await;
        delegate(&state, &space).await;
        let record = CheckAccessParams {
            space: format!(
                "at:space/{}/{}/{}/{MEMBER}/com.example.post/1",
                space.did, space.type_nsid, space.skey
            ),
            repo: None,
            client_id: None,
        };
        assert!(answer(&state, AUTHORITY, &record).await.is_err());
        let handle = params(&space, Some("alice.example"), None);
        assert!(answer(&state, AUTHORITY, &handle).await.is_err());
    }

    #[tokio::test]
    async fn a_space_delegated_to_another_app_is_refused() {
        let state = state().await;
        let other = Policy::ManagingApp {
            managing_app: "did:web:other.example#app".into(),
        };
        let space = space(&state, other.clone(), other, AppAccess::Open).await;
        delegate(&state, &space).await;
        let err = answer(&state, AUTHORITY, &params(&space, Some(MEMBER), None))
            .await
            .unwrap_err();
        assert!(
            matches!(err, AppError::XrpcError { code, .. } if code == "InvalidRequest"),
            "{err:?}"
        );
    }

    #[tokio::test]
    async fn the_fragment_defaults_and_can_be_configured() {
        let state = state().await;
        assert_eq!(fragment(&state).await, DEFAULT_FRAGMENT);
        crate::admin::settings::put_setting(
            &state.db,
            FRAGMENT_SETTING,
            "forum_manager",
            state.db_backend,
        )
        .await
        .unwrap();
        assert_eq!(fragment(&state).await, "#forum_manager");
    }

    #[tokio::test]
    async fn the_entry_opens_check_access_only_and_is_created_once() {
        let state = state().await;
        ensure_entry(&state).await.unwrap();
        ensure_entry(&state).await.unwrap();
        let entries = crate::service_entries::list_entries(&state.db, state.db_backend)
            .await
            .unwrap();
        let entry: Vec<_> = entries
            .iter()
            .filter(|e| e.fragment_id == DEFAULT_FRAGMENT)
            .collect();
        assert_eq!(entry.len(), 1);
        assert_eq!(entry[0].access_mode, "specific");
        assert_eq!(entry[0].service_type, SERVICE_TYPE);
        let xrpcs =
            crate::service_entries::list_entry_xrpcs(&state.db, state.db_backend, entry[0].id)
                .await
                .unwrap();
        assert_eq!(xrpcs, vec![CHECK_ACCESS.to_string()]);
    }

    mod over_http {
        use super::*;
        use axum::body::Body;
        use axum::http::Request;
        use tower::ServiceExt;

        const INSTANCE: &str = "did:plc:happyviewinstance";

        /// A state whose PLC directory resolves the authority to `key`, on an
        /// instance with a DID and spaces enabled.
        async fn served(key: &p256::ecdsa::SigningKey) -> (AppState, wiremock::MockServer) {
            use wiremock::matchers::{method, path};
            use wiremock::{Mock, ResponseTemplate};

            let mut state = super::state().await;
            let plc = wiremock::MockServer::start().await;
            state.config.plc_url = plc.uri();
            let did_key = happyview_plc::private_key_to_did_key(&key.to_bytes()).unwrap();
            let multibase = did_key.strip_prefix("did:key:").unwrap();
            Mock::given(method("GET"))
                .and(path(format!("/{AUTHORITY}")))
                .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                    "id": AUTHORITY,
                    "verificationMethod": [{
                        "id": format!("{AUTHORITY}#atproto"),
                        "type": "Multikey",
                        "controller": AUTHORITY,
                        "publicKeyMultibase": multibase,
                    }],
                    "service": [],
                })))
                .mount(&plc)
                .await;
            crate::service_identity::upsert_identity(
                &state.db,
                state.db_backend,
                &crate::service_identity::IdentityMode::DidPlc,
                Some(INSTANCE),
                None,
                None,
                None,
            )
            .await
            .unwrap();
            state
                .domain_cache
                .insert(crate::domain::Domain {
                    id: "primary".into(),
                    url: "https://hv.example".into(),
                    is_primary: true,
                    created_at: crate::db::now_rfc3339(),
                    updated_at: crate::db::now_rfc3339(),
                })
                .await;
            crate::admin::settings::put_setting(
                &state.db,
                "feature.spaces_enabled",
                "true",
                state.db_backend,
            )
            .await
            .unwrap();
            (state, plc)
        }

        async fn call(
            state: &AppState,
            space: &Space,
            token: &str,
        ) -> (StatusCode, serde_json::Value) {
            let query = format!(
                "space={}&repo={MEMBER}",
                urlencoding::encode(&format!(
                    "at:space/{}/{}/{}",
                    space.did, space.type_nsid, space.skey
                ))
            );
            let req = Request::builder()
                .uri(format!("/xrpc/{CHECK_ACCESS}?{query}"))
                .header("host", "hv.example")
                .header("authorization", format!("Bearer {token}"))
                .body(Body::empty())
                .unwrap();
            let resp = crate::server::router(state.clone())
                .oneshot(req)
                .await
                .unwrap();
            let status = resp.status();
            let body = axum::body::to_bytes(resp.into_body(), 1 << 20)
                .await
                .unwrap();
            (status, serde_json::from_slice(&body).unwrap_or_default())
        }

        fn token(key: &p256::ecdsa::SigningKey, aud: &str, lxm: &str) -> String {
            crate::auth::service_auth::sign_service_auth(key, AUTHORITY, aud, lxm).unwrap()
        }

        #[tokio::test]
        async fn the_authority_is_answered_from_the_member_list() {
            let key = crate::spaces::authority::random_key().unwrap();
            let (state, _plc) = served(&key).await;
            let space = space(
                &state,
                Policy::MemberList,
                Policy::MemberList,
                AppAccess::Open,
            )
            .await;
            delegate(&state, &space).await;
            add_member(&state, &space, MEMBER, MemberAccess::READ).await;

            let aud = format!("{INSTANCE}{DEFAULT_FRAGMENT}");
            let (status, body) = call(&state, &space, &token(&key, &aud, CHECK_ACCESS)).await;
            assert_eq!(status, StatusCode::OK, "{body}");
            assert_eq!(body, serde_json::json!({ "read": true, "write": false }));
        }

        #[tokio::test]
        async fn a_token_for_another_service_or_method_is_refused() {
            let key = crate::spaces::authority::random_key().unwrap();
            let (state, _plc) = served(&key).await;
            let space = space(&state, Policy::Public, Policy::Public, AppAccess::Open).await;
            delegate(&state, &space).await;

            let other_service = format!("{INSTANCE}#atproto_space_host");
            let (status, _) =
                call(&state, &space, &token(&key, &other_service, CHECK_ACCESS)).await;
            assert_eq!(status, StatusCode::FORBIDDEN);

            let aud = format!("{INSTANCE}{DEFAULT_FRAGMENT}");
            let (status, _) = call(
                &state,
                &space,
                &token(&key, &aud, "com.atproto.space.notifyWrite"),
            )
            .await;
            assert_eq!(status, StatusCode::UNAUTHORIZED);
        }

        #[tokio::test]
        async fn a_token_signed_with_another_key_is_refused() {
            let key = crate::spaces::authority::random_key().unwrap();
            let (state, _plc) = served(&key).await;
            let space = space(&state, Policy::Public, Policy::Public, AppAccess::Open).await;
            delegate(&state, &space).await;

            let forged = crate::spaces::authority::random_key().unwrap();
            let aud = format!("{INSTANCE}{DEFAULT_FRAGMENT}");
            let (status, _) = call(&state, &space, &token(&forged, &aud, CHECK_ACCESS)).await;
            assert_eq!(status, StatusCode::UNAUTHORIZED);
        }
    }

    #[test]
    fn an_issuer_over_its_minute_is_rate_limited() {
        let limits = IssuerLimits::default();
        for _ in 0..CHECKS_PER_MINUTE {
            limits.charge_at("did:plc:a", 1_000).unwrap();
        }
        assert!(matches!(
            limits.charge_at("did:plc:a", 1_030),
            Err(AppError::RateLimited { .. })
        ));
        // Another issuer has its own window, and the next minute starts over.
        limits.charge_at("did:plc:b", 1_030).unwrap();
        limits.charge_at("did:plc:a", 1_060).unwrap();
    }
}
