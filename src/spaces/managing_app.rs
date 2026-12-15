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

/// `checkAccess` calls one authority may make per minute about one space. A
/// host asks on each credential it mints and each write it is notified of, so
/// the limit is high; it is there to bound a misbehaving host, not to shape
/// normal traffic.
const CHECKS_PER_MINUTE: u32 = 1200;

/// `checkAccess` calls one authority may make per minute across all its
/// spaces. A creator's DID is the authority of every space it moved to its
/// own PDS: each space gets its own budget, and together they stop here.
const ISSUER_CHECKS_PER_MINUTE: u32 = 4 * CHECKS_PER_MINUTE;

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
///
/// The entry is what turns answering on: `checkAccess` is answered only
/// under a fragment whose entry opens it (see [`entry_opens_check_access`]),
/// so an operator who removes the entry, or limits it to other methods, stops
/// HappyView answering as a managing app there.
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

/// Whether the service entry under `fragment` exists and opens `checkAccess`.
async fn entry_opens_check_access(state: &AppState, fragment: &str) -> Result<bool, AppError> {
    let row: Option<(i64, String)> = crate::db::query_as(&adapt_sql(
        "SELECT id, access_mode FROM happyview_service_entries WHERE fragment_id = ?",
        state.db_backend,
    ))
    .bind(fragment)
    .fetch_optional(&state.db)
    .await
    .map_err(|e| AppError::Internal(format!("failed to look up a service entry: {e}")))?;
    let Some((id, access_mode)) = row else {
        return Ok(false);
    };
    if access_mode == "all" {
        return Ok(true);
    }
    Ok(
        crate::service_entries::list_entry_xrpcs(&state.db, state.db_backend, id)
            .await?
            .iter()
            .any(|m| m == CHECK_ACCESS),
    )
}

/// A space another host now serves, with this instance as its managing app.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Delegation {
    pub space_id: String,
    pub host: String,
    pub managing_app: String,
    pub delegated_at: String,
    /// The client id this instance attests as when it syncs the space, which
    /// its checkAccess grants read with no repo. `None` for a delegation
    /// recorded before it was pinned.
    pub client_id: Option<String>,
}

/// The delegation of `space_id`, if it has moved.
pub async fn delegation(
    pool: &sqlx::AnyPool,
    backend: DatabaseBackend,
    space_id: &str,
) -> Result<Option<Delegation>, AppError> {
    let row: Option<(String, String, String, String, Option<String>)> = crate::db::query_as(&adapt_sql(
        "SELECT space_id, host, managing_app, delegated_at, client_id FROM happyview_space_delegations WHERE space_id = ?",
        backend,
    ))
    .bind(space_id)
    .fetch_optional(pool)
    .await
    .map_err(|e| AppError::Internal(format!("failed to look up a space's delegation: {e}")))?;
    Ok(row.map(
        |(space_id, host, managing_app, delegated_at, client_id)| Delegation {
            space_id,
            host,
            managing_app,
            delegated_at,
            client_id,
        },
    ))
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
    record_delegation_for(executor, backend, space_id, host, managing_app, None).await
}

/// [`record_delegation`], pinning the client id this instance syncs the
/// space as.
pub async fn record_delegation_for(
    executor: impl sqlx::Executor<'_, Database = sqlx::Any>,
    backend: DatabaseBackend,
    space_id: &str,
    host: &str,
    managing_app: &str,
    client_id: Option<&str>,
) -> Result<(), AppError> {
    crate::db::query(&adapt_sql(
        "INSERT INTO happyview_space_delegations (space_id, host, managing_app, delegated_at, client_id) VALUES (?, ?, ?, ?, ?) \
         ON CONFLICT (space_id) DO UPDATE SET host = excluded.host, managing_app = excluded.managing_app, \
         delegated_at = excluded.delegated_at, client_id = excluded.client_id",
        backend,
    ))
    .bind(space_id)
    .bind(host)
    .bind(managing_app)
    .bind(crate::db::now_rfc3339())
    .bind(client_id)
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
/// addressed to the managing app the space was delegated to.
pub(crate) async fn check_access(
    State(state): State<AppState>,
    claims: XrpcClaims,
    Query(params): Query<CheckAccessParams>,
) -> Result<Json<CheckAccessOutput>, AppError> {
    let sa = claims.service_auth.as_ref().ok_or_else(|| {
        AppError::Auth("service auth from the space's authority is required".into())
    })?;
    // Addressed to one of this instance's services: not to a space DID it
    // holds, or an account it hosts. Which service is checked against the
    // space's delegation.
    if sa.space_audience.is_some() || sa.repo_audience.is_some() || sa.aud_fragment.is_empty() {
        return Err(AppError::Forbidden(
            "service auth must be addressed to this instance's managing app".into(),
        ));
    }
    // The token's whole audience, as signed. It must be exactly the managing
    // app the space was handed to, which names the instance's DID as it was
    // configured then, not as a request's Host header derives it.
    let answer = answer(&state, &sa.did, &sa.aud, &params).await?;
    Ok(Json(answer))
}

/// The decision for a caller authenticated as `issuer`, by a token addressed
/// to `aud`.
async fn answer(
    state: &AppState,
    issuer: &str,
    aud: &str,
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
    // Only a space's authority asks about it, and a space's address is its
    // authority's DID. Settled before any lookup, and refused in the same
    // words as an unknown space, so a caller can learn nothing about another
    // authority's spaces, not even from how long the answer takes.
    if issuer != uri.did {
        return Err(space_not_found());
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
    let Some(delegation) = delegation(&state.db, state.db_backend, &space.id).await? else {
        return Err(space_not_found());
    };
    if issuer != space.authority_did {
        return Err(space_not_found());
    }
    // Charged only once the issuer is the authority of a space handed off
    // here, so the limiter tracks real authorities and no one else can fill
    // it.
    state.managing_app_issuers.charge(issuer, &space.id)?;
    // Addressed to the managing app the space was handed to, which a later
    // change to the fragment setting doesn't move.
    if aud != delegation.managing_app {
        return Err(AppError::Forbidden(format!(
            "this space's managing app is {}",
            delegation.managing_app
        )));
    }
    let fragment = aud
        .split_once('#')
        .map(|(_, f)| format!("#{f}"))
        .unwrap_or_default();
    if !entry_opens_check_access(state, &fragment).await? {
        return Err(AppError::Forbidden(format!(
            "this instance doesn't publish {fragment} as a managing app"
        )));
    }
    // This instance itself, syncing the space it handed away: read, before
    // the space's app access is consulted, so an allow-list can't lock it out.
    if params.repo.is_none()
        && let (Some(asked), Some(pinned)) =
            (params.client_id.as_deref(), delegation.client_id.as_deref())
        && asked == pinned
    {
        return Ok(CheckAccessOutput {
            read: true,
            write: false,
        });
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
    /// When ended windows were last dropped.
    last_sweep: std::sync::atomic::AtomicI64,
}

impl IssuerLimits {
    /// Charge one call by `issuer` about `space_id`: to the issuer's ceiling,
    /// then to that space's budget. A call either budget refuses is charged
    /// to neither.
    pub fn charge(&self, issuer: &str, space_id: &str) -> Result<(), AppError> {
        self.charge_space_at(issuer, space_id, chrono::Utc::now().timestamp())
    }

    fn charge_space_at(&self, issuer: &str, space_id: &str, now: i64) -> Result<(), AppError> {
        self.charge_at(issuer, now, ISSUER_CHECKS_PER_MINUTE)?;
        self.charge_at(&format!("{issuer}\n{space_id}"), now, CHECKS_PER_MINUTE)
            .inspect_err(|_| self.refund(issuer, now))
    }

    fn refund(&self, key: &str, now: i64) {
        if let Some(mut entry) = self.issuers.get_mut(key) {
            let (start, count) = &mut *entry;
            if now - *start < 60 {
                *count = count.saturating_sub(1);
            }
        }
    }

    /// A new issuer past [`MAX_TRACKED_ISSUERS`] first drops the issuers whose
    /// minute has ended, at most once a second. If the map is still full, it
    /// is refused rather than tracked, so the map never grows past the cap.
    fn charge_at(&self, issuer: &str, now: i64, limit: u32) -> Result<(), AppError> {
        if !self.issuers.contains_key(issuer) && self.issuers.len() >= MAX_TRACKED_ISSUERS {
            use std::sync::atomic::Ordering;
            let last = self.last_sweep.load(Ordering::Relaxed);
            if now > last
                && self
                    .last_sweep
                    .compare_exchange(last, now, Ordering::Relaxed, Ordering::Relaxed)
                    .is_ok()
            {
                self.issuers.retain(|_, (start, _)| now - *start < 60);
            }
            if self.issuers.len() >= MAX_TRACKED_ISSUERS {
                return Err(AppError::RateLimited {
                    retry_after: 1,
                    limit,
                    reset: (now + 1) as u64,
                });
            }
        }
        let mut entry = self.issuers.entry(issuer.to_string()).or_insert((now, 0));
        let (start, count) = &mut *entry;
        if now - *start >= 60 {
            *start = now;
            *count = 0;
        }
        if *count >= limit {
            let retry_after = (60 - (now - *start)).max(1) as u64;
            return Err(AppError::RateLimited {
                retry_after,
                limit,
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
    use crate::spaces::types::{AppAccess, MemberAccess, Policy, SpaceConfig, SpaceMember};

    const INSTANCE: &str = "did:plc:happyviewinstance";
    const AUTHORITY: &str = "did:plc:spaceauthority";
    const CREATOR: &str = "did:plc:creator";
    const MEMBER: &str = "did:plc:member";
    const READER: &str = "did:plc:reader";
    const OWN_RECORDS: &str = "did:plc:ownrecords";
    const STRANGER: &str = "did:plc:stranger";
    const CLIENT: &str = "https://app.example/client-metadata.json";

    fn aud() -> String {
        format!("{INSTANCE}{DEFAULT_FRAGMENT}")
    }

    /// An in-memory SQLite state, plus a Postgres one when TEST_DATABASE_URL
    /// names one, each with the managing-app entry published.
    async fn states() -> Vec<AppState> {
        let mut states = Vec::new();
        for (pool, backend) in crate::test_support::test_pools().await {
            let state = crate::test_support::test_state_with_pool_on(pool, backend);
            ensure_entry(&state).await.unwrap();
            states.push(state);
        }
        states
    }

    async fn sqlite() -> AppState {
        let state = crate::test_support::test_state_with_pool(
            crate::test_support::migrated_memory_pool().await,
        );
        ensure_entry(&state).await.unwrap();
        state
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

    async fn delegated(state: &AppState, read: Policy, write: Policy, apps: AppAccess) -> Space {
        let space = space(state, read, write, apps).await;
        record_delegation(
            &state.db,
            state.db_backend,
            &space.id,
            "https://pds.example",
            &aud(),
        )
        .await
        .unwrap();
        space
    }

    async fn add_member(state: &AppState, space: &Space, did: &str, access: MemberAccess) {
        let member = SpaceMember {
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

    async fn ask(state: &AppState, p: &CheckAccessParams) -> Result<CheckAccessOutput, AppError> {
        answer(state, AUTHORITY, &aud(), p).await
    }

    fn rw(read: bool, write: bool) -> CheckAccessOutput {
        CheckAccessOutput { read, write }
    }

    fn code(err: &AppError) -> Option<&'static str> {
        match err {
            AppError::XrpcError { code, .. } => Some(code),
            _ => None,
        }
    }

    #[tokio::test]
    async fn a_member_list_answers_each_permission_separately() {
        for state in states().await {
            let space = delegated(
                &state,
                Policy::MemberList,
                Policy::MemberList,
                AppAccess::Open,
            )
            .await;
            add_member(&state, &space, MEMBER, MemberAccess::WRITE).await;
            add_member(&state, &space, READER, MemberAccess::READ).await;
            add_member(&state, &space, OWN_RECORDS, MemberAccess::READ_SELF).await;

            for (repo, expected) in [
                (MEMBER, rw(true, true)),
                (READER, rw(true, false)),
                // A credential reads the whole space, so a member limited to
                // their own records doesn't qualify.
                (OWN_RECORDS, rw(false, false)),
                (STRANGER, rw(false, false)),
                // The authority's own account, as under every policy.
                (AUTHORITY, rw(true, true)),
                // The creator, who stood in for the authority here.
                (CREATOR, rw(true, true)),
            ] {
                let got = ask(&state, &params(&space, Some(repo), None))
                    .await
                    .unwrap();
                assert_eq!(got, expected, "{repo} on {:?}", state.db_backend);
            }
        }
    }

    #[tokio::test]
    async fn a_check_with_no_repo_is_a_read_with_no_user() {
        for state in states().await {
            let private = delegated(
                &state,
                Policy::MemberList,
                Policy::MemberList,
                AppAccess::Open,
            )
            .await;
            let public = delegated(&state, Policy::Public, Policy::Public, AppAccess::Open).await;
            assert_eq!(
                ask(&state, &params(&private, None, None)).await.unwrap(),
                rw(false, false)
            );
            // Write stays false even under a public write policy: with no
            // account there is no writer to track.
            assert_eq!(
                ask(&state, &params(&public, None, None)).await.unwrap(),
                rw(true, false)
            );
            assert_eq!(
                ask(&state, &params(&public, Some(STRANGER), None))
                    .await
                    .unwrap(),
                rw(true, true)
            );
        }
    }

    #[tokio::test]
    async fn an_allow_list_gates_reads_by_the_attested_client() {
        for state in states().await {
            let apps = AppAccess::AllowList {
                allowed: vec![CLIENT.into()],
            };
            let space = delegated(&state, Policy::MemberList, Policy::MemberList, apps).await;
            add_member(&state, &space, MEMBER, MemberAccess::WRITE).await;

            let listed = params(&space, Some(MEMBER), Some(CLIENT));
            assert_eq!(ask(&state, &listed).await.unwrap(), rw(true, true));
            let other = params(
                &space,
                Some(MEMBER),
                Some("https://other.example/client.json"),
            );
            assert_eq!(ask(&state, &other).await.unwrap(), rw(false, true));
            let none = params(&space, Some(MEMBER), None);
            assert_eq!(ask(&state, &none).await.unwrap(), rw(false, true));
            // The allow list holds for the authority's own reads too.
            let authority = params(&space, Some(AUTHORITY), None);
            assert_eq!(ask(&state, &authority).await.unwrap(), rw(false, true));
        }
    }

    #[tokio::test]
    async fn the_pinned_client_reads_with_no_repo_whatever_the_app_access() {
        for state in states().await {
            let apps = AppAccess::AllowList {
                allowed: vec!["https://someone-else.example/client.json".into()],
            };
            let space = space(&state, Policy::MemberList, Policy::MemberList, apps).await;
            record_delegation_for(
                &state.db,
                state.db_backend,
                &space.id,
                "https://pds.example",
                &aud(),
                Some(CLIENT),
            )
            .await
            .unwrap();
            let ours = params(&space, None, Some(CLIENT));
            assert_eq!(ask(&state, &ours).await.unwrap(), rw(true, false));
            // Anyone else asking with no repo gets the policy's answer.
            let other = params(
                &space,
                None,
                Some("https://someone-else.example/client.json"),
            );
            assert_eq!(ask(&state, &other).await.unwrap(), rw(false, false));
            // And the pinned client asking about a member gets no extra.
            let member = params(&space, Some(STRANGER), Some(CLIENT));
            assert_eq!(ask(&state, &member).await.unwrap(), rw(false, false));
        }
    }

    #[tokio::test]
    async fn only_a_delegated_space_is_answered_for() {
        for state in states().await {
            let hosted = space(&state, Policy::Public, Policy::Public, AppAccess::Open).await;
            let err = ask(&state, &params(&hosted, Some(MEMBER), None))
                .await
                .unwrap_err();
            assert_eq!(code(&err), Some("SpaceNotFound"), "{err:?}");

            let unknown = CheckAccessParams {
                space: format!("at:space/{AUTHORITY}/com.example.forum/nowhere"),
                repo: None,
                client_id: None,
            };
            let err = ask(&state, &unknown).await.unwrap_err();
            assert_eq!(code(&err), Some("SpaceNotFound"), "{err:?}");
        }
    }

    #[tokio::test]
    async fn another_issuer_is_refused_before_any_lookup() {
        // A state whose database is closed: a lookup would fail as Internal,
        // so SpaceNotFound shows the refusal came first.
        let state = sqlite().await;
        let space = delegated(&state, Policy::Public, Policy::Public, AppAccess::Open).await;
        state.db.close().await;
        let err = answer(
            &state,
            "did:plc:someoneelse",
            &aud(),
            &params(&space, Some(MEMBER), None),
        )
        .await
        .unwrap_err();
        assert_eq!(code(&err), Some("SpaceNotFound"), "{err:?}");
    }

    #[tokio::test]
    async fn the_earlier_space_uri_form_is_accepted() {
        for state in states().await {
            let space =
                delegated(&state, Policy::Public, Policy::MemberList, AppAccess::Open).await;
            let p = CheckAccessParams {
                space: format!(
                    "at://{}/space/{}/{}",
                    space.did, space.type_nsid, space.skey
                ),
                repo: None,
                client_id: None,
            };
            assert_eq!(ask(&state, &p).await.unwrap(), rw(true, false));
        }
    }

    #[tokio::test]
    async fn a_record_uri_or_a_non_did_repo_is_invalid() {
        let state = sqlite().await;
        let space = delegated(&state, Policy::Public, Policy::Public, AppAccess::Open).await;
        let record = CheckAccessParams {
            space: format!(
                "at:space/{}/{}/{}/{MEMBER}/com.example.post/1",
                space.did, space.type_nsid, space.skey
            ),
            repo: None,
            client_id: None,
        };
        let err = ask(&state, &record).await.unwrap_err();
        assert_eq!(code(&err), Some("InvalidRequest"), "{err:?}");
        let err = ask(&state, &params(&space, Some("alice.example"), None))
            .await
            .unwrap_err();
        assert_eq!(code(&err), Some("InvalidRequest"), "{err:?}");
    }

    #[tokio::test]
    async fn a_space_delegated_to_another_app_is_refused() {
        let state = sqlite().await;
        let other = Policy::ManagingApp {
            managing_app: "did:web:other.example#app".into(),
        };
        let space = delegated(&state, other.clone(), other, AppAccess::Open).await;
        let err = ask(&state, &params(&space, Some(MEMBER), None))
            .await
            .unwrap_err();
        assert_eq!(code(&err), Some("InvalidRequest"), "{err:?}");
    }

    #[tokio::test]
    async fn the_token_must_name_the_managing_app_the_space_was_handed_to() {
        let state = sqlite().await;
        let space = delegated(&state, Policy::Public, Policy::Public, AppAccess::Open).await;
        let p = params(&space, Some(MEMBER), None);

        let other = format!("{INSTANCE}#atproto_space_host");
        let err = answer(&state, AUTHORITY, &other, &p).await.unwrap_err();
        assert!(matches!(err, AppError::Forbidden(_)), "{err:?}");

        // Changing the fragment for new hand-offs leaves this one answered
        // where it was handed to.
        crate::admin::settings::put_setting(
            &state.db,
            FRAGMENT_SETTING,
            "forum_manager",
            state.db_backend,
        )
        .await
        .unwrap();
        assert_eq!(ask(&state, &p).await.unwrap(), rw(true, true));
    }

    #[tokio::test]
    async fn no_answer_unless_the_entry_opens_check_access() {
        let state = sqlite().await;
        let space = delegated(&state, Policy::Public, Policy::Public, AppAccess::Open).await;
        let p = params(&space, Some(MEMBER), None);
        let entry = crate::service_entries::list_entries(&state.db, state.db_backend)
            .await
            .unwrap()
            .into_iter()
            .find(|e| e.fragment_id == DEFAULT_FRAGMENT)
            .unwrap();

        crate::service_entries::remove_entry_xrpcs(
            &state.db,
            state.db_backend,
            entry.id,
            &[CHECK_ACCESS.to_string()],
        )
        .await
        .unwrap();
        let err = ask(&state, &p).await.unwrap_err();
        assert!(matches!(err, AppError::Forbidden(_)), "{err:?}");

        crate::service_entries::delete_entry(&state.db, state.db_backend, entry.id)
            .await
            .unwrap();
        let err = ask(&state, &p).await.unwrap_err();
        assert!(matches!(err, AppError::Forbidden(_)), "{err:?}");
    }

    #[tokio::test]
    async fn deleting_a_space_deletes_its_delegation() {
        for state in states().await {
            let space = delegated(&state, Policy::Public, Policy::Public, AppAccess::Open).await;
            let mut conn = state.db.acquire().await.unwrap();
            crate::spaces::db::delete_space(&mut conn, state.db_backend, &space.id)
                .await
                .unwrap();
            drop(conn);
            assert!(
                delegation(&state.db, state.db_backend, &space.id)
                    .await
                    .unwrap()
                    .is_none(),
                "{:?}",
                state.db_backend
            );
        }
    }

    #[tokio::test]
    async fn the_fragment_defaults_and_can_be_configured() {
        let state = sqlite().await;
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
        for state in states().await {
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
    }

    #[test]
    fn an_issuer_over_its_minute_is_rate_limited() {
        let limits = IssuerLimits::default();
        for _ in 0..CHECKS_PER_MINUTE {
            limits
                .charge_at("did:plc:a", 1_000, CHECKS_PER_MINUTE)
                .unwrap();
        }
        assert!(matches!(
            limits.charge_at("did:plc:a", 1_030, CHECKS_PER_MINUTE),
            Err(AppError::RateLimited { .. })
        ));
        // Another issuer has its own window, and the next minute starts over.
        limits
            .charge_at("did:plc:b", 1_030, CHECKS_PER_MINUTE)
            .unwrap();
        limits
            .charge_at("did:plc:a", 1_060, CHECKS_PER_MINUTE)
            .unwrap();
    }

    /// One authority's spaces each get a budget, and together stop at the
    /// authority's ceiling.
    #[test]
    fn each_space_has_a_budget_under_its_authoritys_ceiling() {
        let limits = IssuerLimits::default();
        for _ in 0..CHECKS_PER_MINUTE {
            limits.charge_space_at("did:plc:a", "s1", 1_000).unwrap();
        }
        assert!(limits.charge_space_at("did:plc:a", "s1", 1_000).is_err());
        // Another space of the same authority isn't starved.
        limits.charge_space_at("did:plc:a", "s2", 1_000).unwrap();
        // But the authority stops at its ceiling, however many spaces.
        let mut space = 3;
        let mut charged = CHECKS_PER_MINUTE + 1;
        while charged < ISSUER_CHECKS_PER_MINUTE {
            for _ in 0..CHECKS_PER_MINUTE.min(ISSUER_CHECKS_PER_MINUTE - charged) {
                limits
                    .charge_space_at("did:plc:a", &format!("s{space}"), 1_000)
                    .unwrap();
                charged += 1;
            }
            space += 1;
        }
        assert!(
            limits
                .charge_space_at("did:plc:a", "another", 1_000)
                .is_err()
        );
    }

    /// A call either budget refuses spends neither.
    #[test]
    fn only_admitted_calls_are_charged() {
        let limits = IssuerLimits::default();
        let count = |key: &str| limits.issuers.get(key).map(|e| e.1).unwrap_or(0);
        limits
            .issuers
            .insert("did:plc:a".into(), (1_000, ISSUER_CHECKS_PER_MINUTE));
        assert!(limits.charge_space_at("did:plc:a", "s1", 1_000).is_err());
        assert_eq!(count("did:plc:a\ns1"), 0, "the ceiling refused it first");

        let limits = IssuerLimits::default();
        let count = |key: &str| limits.issuers.get(key).map(|e| e.1).unwrap_or(0);
        limits
            .issuers
            .insert("did:plc:b\ns1".into(), (1_000, CHECKS_PER_MINUTE));
        assert!(limits.charge_space_at("did:plc:b", "s1", 1_000).is_err());
        assert_eq!(count("did:plc:b"), 0, "refunded when the space refused it");
    }

    #[test]
    fn the_limiter_never_tracks_more_than_its_cap() {
        let limits = IssuerLimits::default();
        for i in 0..MAX_TRACKED_ISSUERS {
            limits
                .charge_at(&format!("did:plc:{i}"), 1_000, CHECKS_PER_MINUTE)
                .unwrap();
        }
        // Every window is still open, so a new issuer is refused, not added.
        assert!(matches!(
            limits.charge_at("did:plc:new", 1_010, CHECKS_PER_MINUTE),
            Err(AppError::RateLimited { .. })
        ));
        assert_eq!(limits.issuers.len(), MAX_TRACKED_ISSUERS);
        // A known issuer is still counted.
        limits
            .charge_at("did:plc:0", 1_010, CHECKS_PER_MINUTE)
            .unwrap();
        // Once those windows end they are dropped, and new issuers fit.
        limits
            .charge_at("did:plc:new", 1_100, CHECKS_PER_MINUTE)
            .unwrap();
        assert_eq!(limits.issuers.len(), 1);
    }

    mod over_http {
        use super::*;
        use axum::body::Body;
        use axum::http::Request;
        use tower::ServiceExt;

        const OTHER: &str = "did:plc:otherauthority";

        async fn did_doc(plc: &wiremock::MockServer, did: &str, key: &p256::ecdsa::SigningKey) {
            use wiremock::matchers::{method, path};
            use wiremock::{Mock, ResponseTemplate};
            let did_key = happyview_plc::private_key_to_did_key(&key.to_bytes()).unwrap();
            let multibase = did_key.strip_prefix("did:key:").unwrap();
            Mock::given(method("GET"))
                .and(path(format!("/{did}")))
                .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                    "id": did,
                    "verificationMethod": [{
                        "id": format!("{did}#atproto"),
                        "type": "Multikey",
                        "controller": did,
                        "publicKeyMultibase": multibase,
                    }],
                    "service": [],
                })))
                .mount(plc)
                .await;
        }

        /// A state whose PLC directory resolves the authority to `key`, on an
        /// instance with a DID and spaces enabled.
        async fn served(key: &p256::ecdsa::SigningKey) -> (AppState, wiremock::MockServer) {
            let mut state = super::sqlite().await;
            let plc = wiremock::MockServer::start().await;
            state.config.plc_url = plc.uri();
            did_doc(&plc, AUTHORITY, key).await;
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
            token: Option<&str>,
        ) -> (StatusCode, serde_json::Value) {
            call_on(state, space, token, "hv.example").await
        }

        async fn call_on(
            state: &AppState,
            space: &Space,
            token: Option<&str>,
            host: &str,
        ) -> (StatusCode, serde_json::Value) {
            let query = format!(
                "space={}&repo={MEMBER}",
                urlencoding::encode(&format!(
                    "at:space/{}/{}/{}",
                    space.did, space.type_nsid, space.skey
                ))
            );
            let mut req = Request::builder()
                .uri(format!("/xrpc/{CHECK_ACCESS}?{query}"))
                .header("host", host);
            if let Some(token) = token {
                req = req.header("authorization", format!("Bearer {token}"));
            }
            let resp = crate::server::router(state.clone())
                .oneshot(req.body(Body::empty()).unwrap())
                .await
                .unwrap();
            let status = resp.status();
            let body = axum::body::to_bytes(resp.into_body(), 1 << 20)
                .await
                .unwrap();
            (status, serde_json::from_slice(&body).unwrap_or_default())
        }

        fn token(key: &p256::ecdsa::SigningKey, iss: &str, aud: &str, lxm: &str) -> String {
            crate::auth::service_auth::sign_service_auth(key, iss, aud, lxm).unwrap()
        }

        #[tokio::test]
        async fn the_authority_is_answered_from_the_member_list() {
            let key = crate::spaces::authority::random_key().unwrap();
            let (state, _plc) = served(&key).await;
            let space = delegated(
                &state,
                Policy::MemberList,
                Policy::MemberList,
                AppAccess::Open,
            )
            .await;
            add_member(&state, &space, MEMBER, MemberAccess::READ).await;

            let t = token(&key, AUTHORITY, &aud(), CHECK_ACCESS);
            let (status, body) = call(&state, &space, Some(&t)).await;
            assert_eq!(status, StatusCode::OK, "{body}");
            assert_eq!(body, serde_json::json!({ "read": true, "write": false }));
        }

        #[tokio::test]
        async fn a_call_without_service_auth_is_refused() {
            let key = crate::spaces::authority::random_key().unwrap();
            let (state, _plc) = served(&key).await;
            let space = delegated(&state, Policy::Public, Policy::Public, AppAccess::Open).await;
            let (status, _) = call(&state, &space, None).await;
            assert_eq!(status, StatusCode::UNAUTHORIZED);
        }

        #[tokio::test]
        async fn a_token_for_another_service_or_method_is_refused() {
            let key = crate::spaces::authority::random_key().unwrap();
            let (state, _plc) = served(&key).await;
            let space = delegated(&state, Policy::Public, Policy::Public, AppAccess::Open).await;

            let other_service = format!("{INSTANCE}#atproto_space_host");
            let t = token(&key, AUTHORITY, &other_service, CHECK_ACCESS);
            let (status, _) = call(&state, &space, Some(&t)).await;
            assert_eq!(status, StatusCode::FORBIDDEN);

            let t = token(&key, AUTHORITY, &aud(), "com.atproto.space.notifyWrite");
            let (status, _) = call(&state, &space, Some(&t)).await;
            assert_eq!(status, StatusCode::UNAUTHORIZED);
        }

        #[tokio::test]
        async fn a_token_addressed_to_the_space_did_is_refused() {
            let key = crate::spaces::authority::random_key().unwrap();
            let (state, _plc) = served(&key).await;
            let space = delegated(&state, Policy::Public, Policy::Public, AppAccess::Open).await;
            // Not this instance's DID, and not a space DID it holds.
            let t = token(&key, AUTHORITY, AUTHORITY, CHECK_ACCESS);
            let (status, _) = call(&state, &space, Some(&t)).await;
            assert_eq!(status, StatusCode::UNAUTHORIZED);
        }

        #[tokio::test]
        async fn a_token_signed_with_another_key_is_refused() {
            let key = crate::spaces::authority::random_key().unwrap();
            let (state, _plc) = served(&key).await;
            let space = delegated(&state, Policy::Public, Policy::Public, AppAccess::Open).await;

            let forged = crate::spaces::authority::random_key().unwrap();
            let t = token(&forged, AUTHORITY, &aud(), CHECK_ACCESS);
            let (status, _) = call(&state, &space, Some(&t)).await;
            assert_eq!(status, StatusCode::UNAUTHORIZED);
        }

        /// On a did:web instance the middleware reads the instance's DID
        /// from the Host header, so a token for another of its hosts gets that
        /// far. It must still name the managing app the space was handed to.
        #[tokio::test]
        async fn on_did_web_only_the_delegated_audience_is_answered() {
            let key = crate::spaces::authority::random_key().unwrap();
            let (mut state, _plc) = served(&key).await;
            state.config.public_url = "https://hv.example".into();
            crate::service_identity::upsert_identity(
                &state.db,
                state.db_backend,
                &crate::service_identity::IdentityMode::DidWeb,
                None,
                None,
                None,
                None,
            )
            .await
            .unwrap();
            state
                .domain_cache
                .insert(crate::domain::Domain {
                    id: "other".into(),
                    url: "https://other.example".into(),
                    is_primary: false,
                    created_at: crate::db::now_rfc3339(),
                    updated_at: crate::db::now_rfc3339(),
                })
                .await;
            let space = space(&state, Policy::Public, Policy::Public, AppAccess::Open).await;
            let managing_app = format!("did:web:hv.example{DEFAULT_FRAGMENT}");
            record_delegation(
                &state.db,
                state.db_backend,
                &space.id,
                "https://pds.example",
                &managing_app,
            )
            .await
            .unwrap();

            let t = token(&key, AUTHORITY, &managing_app, CHECK_ACCESS);
            let (status, body) = call_on(&state, &space, Some(&t), "hv.example").await;
            assert_eq!(status, StatusCode::OK, "{body}");

            let other = format!("did:web:other.example{DEFAULT_FRAGMENT}");
            let t = token(&key, AUTHORITY, &other, CHECK_ACCESS);
            let (status, body) = call_on(&state, &space, Some(&t), "other.example").await;
            assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
        }

        #[tokio::test]
        async fn another_authority_is_not_answered_about_this_space() {
            let key = crate::spaces::authority::random_key().unwrap();
            let (state, plc) = served(&key).await;
            let other = crate::spaces::authority::random_key().unwrap();
            did_doc(&plc, OTHER, &other).await;
            let space = delegated(&state, Policy::Public, Policy::Public, AppAccess::Open).await;

            let t = token(&other, OTHER, &aud(), CHECK_ACCESS);
            let (status, body) = call(&state, &space, Some(&t)).await;
            assert_eq!(status, StatusCode::BAD_REQUEST);
            assert_eq!(body["error"], "SpaceNotFound", "{body}");
        }
    }
}
