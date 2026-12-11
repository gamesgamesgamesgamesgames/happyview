//! Keeping HappyView's index in step with a repo hosted on a user's PDS.
//!
//! Once a repo is `native` the PDS is the source of truth and HappyView indexes
//! it, the same way it indexes public data. Sync is pull-based: a `notifyWrite`
//! tells us a repo advanced, and we fetch the ops we have not seen.
//!
//! The cursor records the last rev we have *applied*, so it advances only after
//! the ops are in the index. Advancing it first would drop a window of writes if
//! the sync failed partway.

use crate::AppState;
use crate::error::AppError;
use crate::spaces::host_mode::HostMode;
use crate::spaces::lthash::{self, LtHashState};
use crate::spaces::native_client::OpAction;
use crate::spaces::repo_access::{self, RepoAccess, TokenRefresh};
use crate::spaces::types::{Space, SpaceRecord};
use crate::spaces::{db, native_client};

/// What a sync attempt did, for logging and tests.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SyncOutcome {
    /// The repo is not hosted elsewhere, so there is nothing upstream to pull.
    NotNative,
    /// Nothing new since the cursor.
    UpToDate,
    /// Ops were applied and the cursor advanced.
    Applied { ops: usize, rev: String },
    /// The upstream commit disagrees with our index after applying. The index is
    /// left as-is and a full recovery is needed.
    Diverged { expected: String, ours: String },
}

fn space_uri(space: &Space) -> String {
    format!(
        "at://{}/space/{}/{}",
        space.did, space.type_nsid, space.skey
    )
}

fn record_uri(space: &Space, author_did: &str, collection: &str, rkey: &str) -> String {
    format!("{}/{author_did}/{collection}/{rkey}", space_uri(space))
}

/// Pull and apply everything a native repo has done since our cursor.
///
/// Returns [`SyncOutcome::NotNative`] rather than erroring for a polyfill repo:
/// there is no upstream to pull, and treating a stray notification as a sync
/// would overwrite the source of truth with an empty remote.
/// The repo state sync reads and advances. For a space this instance hosts,
/// as always. For one handed (or being handed) to another PDS, a writer this
/// instance hasn't seen gets a `native` row: its repo is on its own PDS, and
/// nothing may make this instance look like its host.
async fn repo_state_for_sync(
    state: &AppState,
    conn: &mut sqlx::AnyConnection,
    space: &Space,
    author_did: &str,
) -> Result<crate::spaces::types::RepoState, AppError> {
    // Read on the caller's connection: the pool may hold only that one.
    if db::space_hosted_here(&mut *conn, state.db_backend, &space.id).await? {
        db::get_or_create_repo_state(conn, state.db_backend, &space.id, author_did).await
    } else {
        db::get_or_create_native_repo_state(conn, state.db_backend, &space.id, author_did).await
    }
}

pub async fn sync_repo(
    state: &AppState,
    space: &Space,
    author_did: &str,
) -> Result<SyncOutcome, AppError> {
    let mut conn = state
        .db
        .acquire()
        .await
        .map_err(|e| AppError::Internal(format!("failed to acquire connection: {e}")))?;
    let repo_state = repo_state_for_sync(state, &mut conn, space, author_did).await?;
    drop(conn);

    if repo_state.host_mode != HostMode::Native {
        return Ok(SyncOutcome::NotNative);
    }

    let uri = space_uri(space);
    let (access, ops) = list_ops_with_any(
        state,
        space,
        &uri,
        author_did,
        repo_state.sync_cursor.as_deref(),
    )
    .await?;

    if ops.is_empty() {
        return Ok(SyncOutcome::UpToDate);
    }

    let applied = ops.len();
    let last_rev = ops
        .last()
        .map(|o| o.rev.clone())
        .ok_or_else(|| AppError::Internal("listRepoOps returned ops with no rev".into()))?;

    let mut conn = state
        .db
        .acquire()
        .await
        .map_err(|e| AppError::Internal(format!("failed to acquire connection: {e}")))?;

    for op in native_client::latest_op_per_record(&ops) {
        let uri = record_uri(space, author_did, &op.collection, &op.rkey);
        match op.action {
            OpAction::Delete => {
                db::delete_space_record(&mut *conn, state.db_backend, &uri).await?;
            }
            OpAction::Create | OpAction::Update => {
                let (Some(cid), Some(value)) = (op.cid.as_deref(), op.value.as_ref()) else {
                    // The latest op for a record is never superseded, and we asked
                    // for values, so this is something we cannot index.
                    return Err(AppError::Internal(format!(
                        "listRepoOps returned a {:?} op with no record value for {uri}",
                        op.action
                    )));
                };
                let record = SpaceRecord {
                    uri: uri.clone(),
                    space_id: space.id.clone(),
                    author_did: author_did.to_string(),
                    collection: op.collection.clone(),
                    rkey: op.rkey.clone(),
                    record: value.clone(),
                    cid: cid.to_string(),
                    indexed_at: crate::db::now_rfc3339(),
                };
                db::upsert_space_record(&mut conn, state.db_backend, &record).await?;
            }
        }
    }
    drop(conn);

    // Check the index against the host's commit. Incremental sync can miss ops
    // if a notification is lost, and the commit hash detects that.
    let commit = native_client::get_verified_commit_with(
        state,
        &access,
        space,
        &uri,
        author_did,
        TokenRefresh::Never,
    )
    .await?;

    let records =
        db::list_all_space_records(&state.db, state.db_backend, &space.id, author_did).await?;
    let mut fold = LtHashState::new();
    for r in &records {
        fold.add(&lthash::record_element(&r.collection, &r.rkey, &r.cid));
    }

    if *commit.hash() != fold.hash() {
        // Do not advance the cursor. Leaving it where it is means the next sync
        // re-fetches the same window rather than skipping past a gap we have
        // already failed to close.
        return Ok(SyncOutcome::Diverged {
            expected: hex(commit.hash()),
            ours: hex(&fold.hash()),
        });
    }

    let mut conn = state
        .db
        .acquire()
        .await
        .map_err(|e| AppError::Internal(format!("failed to acquire connection: {e}")))?;
    let mut repo_state = repo_state_for_sync(state, &mut conn, space, author_did).await?;
    repo_state.sync_cursor = Some(last_rev.clone());
    // The index now matches what the host signed, so adopt its commit too.
    repo_state.rev = Some(commit.rev().to_string());
    repo_state.hash = Some(commit.hash().to_vec());
    // A 0016 commit carries nothing that authenticates it at rest: its MAC was
    // for this request only. Keeping the previous commit's would pair them with
    // a hash they do not cover.
    let (ikm, sig, mac) = match &commit {
        native_client::VerifiedCommit::Signed(c) => (
            Some(c.ikm.to_vec()),
            Some(c.sig.clone()),
            Some(c.mac.to_vec()),
        ),
        native_client::VerifiedCommit::Mac(_) => (None, None, None),
    };
    repo_state.ikm = ikm;
    repo_state.sig = sig;
    repo_state.mac = mac;
    repo_state.lthash_state = fold.as_bytes().to_vec();
    db::update_repo_state(&mut *conn, state.db_backend, &repo_state).await?;

    Ok(SyncOutcome::Applied {
        ops: applied,
        rev: last_rev,
    })
}

/// The repo's ops since `since`, read with the first of the ways HappyView
/// can reach its host that works ([`repo_access::readers`]), and that way,
/// for the rest of the sync. Only when none works is the sync refused, with
/// each one's error.
async fn list_ops_with_any(
    state: &AppState,
    space: &Space,
    uri: &str,
    author_did: &str,
    since: Option<&str>,
) -> Result<(RepoAccess, Vec<native_client::RepoOp>), AppError> {
    let mut errors = Vec::new();
    for access in repo_access::readers(state, space, author_did).await {
        match native_client::list_repo_ops(
            state,
            &access,
            space,
            uri,
            author_did,
            since,
            TokenRefresh::Never,
        )
        .await
        {
            Ok(ops) => return Ok((access, ops)),
            Err(e) => {
                tracing::debug!(
                    space_id = %space.id,
                    author_did,
                    access = access.kind(),
                    error = %e,
                    "listRepoOps failed; trying the next way to reach the host"
                );
                errors.push(format!("{}: {e}", access.kind()));
            }
        }
    }
    Err(AppError::BadGateway(format!(
        "HappyView can't read {author_did}'s repo on their PDS ({})",
        if errors.is_empty() {
            "no session or host credential".to_string()
        } else {
            errors.join("; ")
        }
    )))
}

/// Record a commit pulled from a repo's host as the space's view of that
/// repo, and tell syncers if it moved the repo forward.
pub async fn adopt_synced_commit(
    state: &AppState,
    space: &Space,
    author_did: &str,
    rev: &str,
    hash: &[u8],
) -> Result<(), AppError> {
    let mut conn = state
        .db
        .acquire()
        .await
        .map_err(|e| AppError::Internal(format!("failed to acquire connection: {e}")))?;
    let recorded = crate::spaces::writers::record(
        &mut conn,
        state.db_backend,
        &space.id,
        author_did,
        rev,
        hash,
    )
    .await?;
    if let crate::spaces::writers::Recorded::Advanced {
        space_rev,
        prev_space_rev,
    } = recorded
    {
        crate::spaces::notifications::forward_repo_update(
            state,
            &space.id,
            crate::spaces::notifications::RepoUpdate {
                space_uri: space_uri(space),
                repo: author_did.to_string(),
                rev: rev.to_string(),
                hash: hash.to_vec(),
                space_rev,
                prev_space_rev,
            },
        );
    }
    Ok(())
}

/// How a sweep went.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct SweepSummary {
    pub visited: usize,
    pub failed: usize,
}

/// How often every native repo is pulled regardless of notifications.
pub const SWEEP_INTERVAL: std::time::Duration = std::time::Duration::from_secs(5 * 60);

/// Pull every native repo, catching writes whose notification never arrived.
///
/// Repo hosts are meant to retry notifications until the space host has them,
/// but hosts that predate that rule deliver once and move on. This is what
/// keeps a dropped notification from leaving a repo stale indefinitely.
pub async fn sweep(state: &AppState) -> Result<SweepSummary, AppError> {
    let sql = crate::db::adapt_sql(
        "SELECT space_id, author_did FROM happyview_space_repo_state WHERE host_mode = 'native'",
        state.db_backend,
    );
    let repos: Vec<(String, String)> = crate::db::query_as(&sql)
        .fetch_all(&state.db)
        .await
        .map_err(|e| AppError::Internal(format!("failed to list native repos: {e}")))?;

    let mut summary = SweepSummary::default();
    for (space_id, author_did) in repos {
        summary.visited += 1;
        if let Err(e) = sweep_repo(state, &space_id, &author_did).await {
            summary.failed += 1;
            tracing::warn!(space_id, author_did, error = %e, "sweep could not sync a native repo");
        }
    }
    Ok(summary)
}

async fn sweep_repo(state: &AppState, space_id: &str, author_did: &str) -> Result<(), AppError> {
    let Some(space) = db::get_space(&state.db, state.db_backend, space_id).await? else {
        return Ok(());
    };
    match sync_repo(state, &space, author_did).await? {
        SyncOutcome::Applied { .. } => {
            let mut conn =
                state.db.acquire().await.map_err(|e| {
                    AppError::Internal(format!("failed to acquire connection: {e}"))
                })?;
            let repo_state = repo_state_for_sync(state, &mut conn, &space, author_did).await?;
            drop(conn);
            if let (Some(rev), Some(hash)) = (repo_state.rev, repo_state.hash) {
                adopt_synced_commit(state, &space, author_did, &rev, &hash).await?;
            }
            Ok(())
        }
        SyncOutcome::Diverged { expected, ours } => Err(AppError::Internal(format!(
            "native repo diverged: host has {expected}, index has {ours}"
        ))),
        SyncOutcome::NotNative | SyncOutcome::UpToDate => Ok(()),
    }
}

/// Run [`sweep`] every [`SWEEP_INTERVAL`] while spaces are enabled.
pub async fn run_sweeper(state: AppState) {
    loop {
        tokio::time::sleep(SWEEP_INTERVAL).await;
        if !crate::feature_flags::is_enabled(
            &state.db,
            crate::feature_flags::FeatureFlag::SPACES_ENABLED,
            state.db_backend,
        )
        .await
        {
            continue;
        }
        match sweep(&state).await {
            Ok(summary) if summary.failed > 0 => {
                tracing::warn!(?summary, "native repo sweep finished with failures");
            }
            Ok(summary) => tracing::debug!(?summary, "native repo sweep finished"),
            Err(e) => tracing::warn!(error = %e, "native repo sweep failed"),
        }
    }
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_record_uri_is_the_space_uri_plus_the_record_path() {
        let space = Space {
            id: "s".into(),
            did: "did:plc:auth".into(),
            authority_did: "did:plc:auth".into(),
            creator_did: "did:plc:auth".into(),
            type_nsid: "com.example.forum".into(),
            skey: "main".into(),
            display_name: None,
            description: None,
            read_policy: crate::spaces::types::Policy::MemberList,
            write_policy: crate::spaces::types::Policy::MemberList,
            app_access: crate::spaces::types::AppAccess::Open,
            config: crate::spaces::types::SpaceConfig::default(),
            revision: None,
            created_at: String::new(),
            updated_at: String::new(),
        };

        assert_eq!(
            record_uri(&space, "did:plc:me", "com.example.note", "abc"),
            "at://did:plc:auth/space/com.example.forum/main/did:plc:me/com.example.note/abc"
        );
    }

    fn test_space(id: &str) -> Space {
        Space {
            id: id.into(),
            did: "did:plc:auth".into(),
            authority_did: "did:plc:auth".into(),
            creator_did: "did:plc:auth".into(),
            type_nsid: "com.example.forum".into(),
            skey: id.into(),
            display_name: None,
            description: None,
            read_policy: crate::spaces::types::Policy::MemberList,
            write_policy: crate::spaces::types::Policy::MemberList,
            app_access: crate::spaces::types::AppAccess::Open,
            config: crate::spaces::types::SpaceConfig::default(),
            revision: None,
            created_at: crate::db::now_rfc3339(),
            updated_at: crate::db::now_rfc3339(),
        }
    }

    #[tokio::test]
    async fn an_adopted_commit_joins_the_writer_set() {
        let state = crate::test_support::test_state_with_pool(
            crate::test_support::migrated_memory_pool().await,
        );
        let space = test_space("sp-adopt");
        db::create_space(&state.db, state.db_backend, &space)
            .await
            .unwrap();

        let rev = crate::tid::generate_tid();
        adopt_synced_commit(&state, &space, "did:plc:me", &rev, &[4; 32])
            .await
            .unwrap();

        let writers =
            crate::spaces::writers::list(&state.db, state.db_backend, &space.id, None, 10)
                .await
                .unwrap();
        assert_eq!(writers.len(), 1);
        assert_eq!(writers[0].repo_did, "did:plc:me");
        assert_eq!(writers[0].rev, rev);
    }

    #[tokio::test]
    async fn a_sweep_visits_every_native_repo_and_survives_failures() {
        let state = crate::test_support::test_state_with_pool(
            crate::test_support::migrated_memory_pool().await,
        );
        for (space_id, author) in [("sp-a", "did:plc:a"), ("sp-b", "did:plc:b")] {
            db::create_space(&state.db, state.db_backend, &test_space(space_id))
                .await
                .unwrap();
            let mut conn = state.db.acquire().await.unwrap();
            let mut repo_state =
                db::get_or_create_repo_state(&mut conn, state.db_backend, space_id, author)
                    .await
                    .unwrap();
            repo_state.host_mode = HostMode::Native;
            db::update_repo_state(&mut *conn, state.db_backend, &repo_state)
                .await
                .unwrap();
        }
        db::create_space(&state.db, state.db_backend, &test_space("sp-poly"))
            .await
            .unwrap();
        let mut conn = state.db.acquire().await.unwrap();
        db::get_or_create_repo_state(&mut conn, state.db_backend, "sp-poly", "did:plc:p")
            .await
            .unwrap();
        drop(conn);

        // Neither native repo has an OAuth session, so each sync fails, and the
        // failure of the first must not stop the second being tried.
        let summary = sweep(&state).await.unwrap();
        assert_eq!(summary.visited, 2);
        assert_eq!(summary.failed, 2);
    }

    #[tokio::test]
    async fn a_polyfill_repo_is_never_synced_from_upstream() {
        let pool = crate::test_support::migrated_memory_pool().await;
        let state = crate::test_support::test_state_with_pool(pool);

        let space = Space {
            id: "sp-poly".into(),
            did: "did:plc:auth".into(),
            authority_did: "did:plc:auth".into(),
            creator_did: "did:plc:auth".into(),
            type_nsid: "com.example.forum".into(),
            skey: "main".into(),
            display_name: None,
            description: None,
            read_policy: crate::spaces::types::Policy::MemberList,
            write_policy: crate::spaces::types::Policy::MemberList,
            app_access: crate::spaces::types::AppAccess::Open,
            config: crate::spaces::types::SpaceConfig::default(),
            revision: None,
            created_at: crate::db::now_rfc3339(),
            updated_at: crate::db::now_rfc3339(),
        };
        db::create_space(&state.db, state.db_backend, &space)
            .await
            .expect("seed space");

        // No OAuth session exists, so this would error if it reached the
        // network.
        let outcome = sync_repo(&state, &space, "did:plc:me")
            .await
            .expect("no error");
        assert_eq!(outcome, SyncOutcome::NotNative);
    }

    /// Answers a space query the way a PDS does for a host credential: one
    /// issued by the space's authority, bound to the key that signed the
    /// request, addressed to the author. Anything else is refused.
    struct HostCredentialOnly {
        authority_key: crate::spaces::commit::SpaceVerifyingKey,
        author: String,
        body: serde_json::Value,
    }

    impl wiremock::Respond for HostCredentialOnly {
        fn respond(&self, req: &wiremock::Request) -> wiremock::ResponseTemplate {
            let refuse = |why: &str| {
                wiremock::ResponseTemplate::new(401)
                    .set_body_json(serde_json::json!({ "error": "AuthRequired", "message": why }))
            };
            let mut headers = axum::http::HeaderMap::new();
            for (name, value) in req.headers.iter() {
                if let (Ok(name), Ok(value)) = (
                    axum::http::HeaderName::from_bytes(name.as_str().as_bytes()),
                    axum::http::HeaderValue::from_bytes(value.as_bytes()),
                ) {
                    headers.append(name, value);
                }
            }
            let Some(token) = headers
                .get("authorization")
                .and_then(|v| v.to_str().ok())
                .and_then(|v| v.strip_prefix("Atproto-Space-Credential "))
            else {
                return refuse("no space credential");
            };
            let Ok(claims) =
                crate::spaces::credential::verify_credential_with_key(token, &self.authority_key)
            else {
                return refuse("credential not signed by the authority");
            };
            let Some(cnf) = claims.cnf else {
                return refuse("credential is not bound");
            };
            if crate::spaces::http_signature::verify(&headers, &cnf.kid).is_err() {
                return refuse("request not signed by the bound key");
            }
            if headers
                .get("atproto-space-audience")
                .and_then(|v| v.to_str().ok())
                != Some(self.author.as_str())
            {
                return refuse("not addressed to the author");
            }
            wiremock::ResponseTemplate::new(200).set_body_json(self.body.clone())
        }
    }

    /// How the author's session stands when the sync runs.
    #[derive(Clone, Copy, Debug)]
    enum SessionState {
        /// Signed out: no session row at all.
        LoggedOut,
        /// Signed in again later with a grant that has no `space` scope.
        Narrower,
        /// A session with the space grant whose tokens have expired, and
        /// whose authorization server can't be reached to refresh them.
        Expired,
    }

    /// A native repo whose host holds one record, synced while the author's
    /// HappyView session is in `session_state`. The repo still syncs, with a
    /// host credential.
    async fn sync_with(
        pool: sqlx::AnyPool,
        backend: crate::db::DatabaseBackend,
        session_state: SessionState,
    ) {
        use wiremock::matchers::{method, path};
        let mut state = crate::test_support::test_state_with_pool_on(pool, backend);
        state.test = Some(std::sync::Arc::new(crate::testing::TestHarness::new(
            "src/a.test.lua",
        )));
        let n = uuid::Uuid::new_v4().simple().to_string();
        let author = format!("did:plc:{}", &n[..24]);
        let creator = format!("did:plc:c{}", &n[..23]);
        let authority =
            crate::spaces::authority::create(&state, &creator, "com.example.forum", "main", None)
                .await
                .expect("a space DID");
        let keyring = state.config.keyring().unwrap();
        let authority_key = crate::spaces::authority::signing_key(
            &state.db,
            state.db_backend,
            &keyring,
            &authority,
        )
        .await
        .unwrap()
        .expect("the authority's key");
        let space = Space {
            id: format!("sp-{n}"),
            did: authority.clone(),
            authority_did: authority.clone(),
            creator_did: creator.clone(),
            ..test_space("unused")
        };
        let space = Space {
            skey: "main".into(),
            ..space
        };
        db::create_space(&state.db, state.db_backend, &space)
            .await
            .unwrap();
        {
            let mut conn = state.db.acquire().await.unwrap();
            let mut repo =
                db::get_or_create_repo_state(&mut conn, state.db_backend, &space.id, &author)
                    .await
                    .unwrap();
            repo.host_mode = HostMode::Native;
            db::update_repo_state(&mut *conn, state.db_backend, &repo)
                .await
                .unwrap();
        }

        let grant = "atproto space:com.example.forum?collection=com.example.forum.post";
        let (scope, expires_at) = match session_state {
            SessionState::LoggedOut => (None, None),
            SessionState::Narrower => (Some("atproto"), None),
            SessionState::Expired => (Some(grant), Some("2020-01-01T00:00:00.000Z")),
        };
        if let Some(scope) = scope {
            let mut session = crate::auth::oauth_store::tests::sample_session("tok");
            let mut token_set = serde_json::to_value(&session.token_set).unwrap();
            token_set["scope"] = scope.into();
            token_set["sub"] = author.clone().into();
            token_set["expires_at"] = expires_at.into();
            session.token_set = serde_json::from_value(token_set).unwrap();
            let store = crate::auth::oauth_store::DbSessionStore::new(
                state.db.clone(),
                state.db_backend,
                state.config.keyring(),
            );
            atrium_common::store::Store::set(
                &store,
                atrium_api::types::string::Did::new(author.clone()).unwrap(),
                session,
            )
            .await
            .unwrap();
        }

        // The host: the author's DID document, and their repo's one record.
        let author_key = p256::ecdsa::SigningKey::from_slice(&[0x62u8; 32]).unwrap();
        let (collection, rkey, cid, rev) = (
            "com.example.forum.post",
            "r1",
            "bafyreib2rxk3rh6kzwq",
            "3kaaaaaaaaaa2",
        );
        let mut fold = LtHashState::new();
        fold.add(&lthash::record_element(collection, rkey, cid));
        let commit = crate::spaces::commit::sign_commit(
            &fold.hash(),
            &crate::spaces::canonical_uri(&space_uri(&space)),
            &author,
            rev,
            &author_key,
        )
        .unwrap();
        let enc = crate::spaces::commit::encode_lex_bytes;
        let server = wiremock::MockServer::start().await;
        let multikey = {
            let mut bytes = vec![0x80, 0x24];
            bytes.extend_from_slice(author_key.verifying_key().to_sec1_point(true).as_bytes());
            multibase::encode(multibase::Base::Base58Btc, bytes)
        };
        wiremock::Mock::given(method("GET"))
            .and(path(format!("/{author}")))
            .respond_with(
                wiremock::ResponseTemplate::new(200).set_body_json(serde_json::json!({
                    "id": author,
                    "verificationMethod": [{
                        "id": format!("{author}#atproto"),
                        "type": "Multikey",
                        "controller": author,
                        "publicKeyMultibase": multikey,
                    }],
                    "service": [{
                        "id": "#atproto_pds",
                        "type": "AtprotoPersonalDataServer",
                        "serviceEndpoint": server.uri(),
                    }],
                })),
            )
            .mount(&server)
            .await;
        let host = |body: serde_json::Value| HostCredentialOnly {
            authority_key: crate::spaces::commit::SpaceVerifyingKey::P256(
                *authority_key.verifying_key(),
            ),
            author: author.clone(),
            body,
        };
        wiremock::Mock::given(method("GET"))
            .and(path("/xrpc/com.atproto.space.listRepoOps"))
            .respond_with(host(serde_json::json!({
                "ops": [{
                    "rev": rev,
                    "collection": collection,
                    "rkey": rkey,
                    "cid": cid,
                    "prev": null,
                    "value": { "$type": collection, "text": "hello" },
                }],
            })))
            .mount(&server)
            .await;
        wiremock::Mock::given(method("GET"))
            .and(path("/xrpc/com.atproto.space.getLatestCommit"))
            .respond_with(host(serde_json::json!({
                "commit": {
                    "ver": commit.ver,
                    "hash": enc(&commit.hash),
                    "ikm": enc(&commit.ikm),
                    "sig": enc(&commit.sig),
                    "mac": enc(&commit.mac),
                    "rev": commit.rev,
                },
            })))
            .mount(&server)
            .await;
        state.config.plc_url = server.uri();

        let outcome = sync_repo(&state, &space, &author)
            .await
            .unwrap_or_else(|e| panic!("{session_state:?} on {backend:?}: {e}"));
        assert_eq!(
            outcome,
            SyncOutcome::Applied {
                ops: 1,
                rev: rev.into()
            },
            "{session_state:?} on {backend:?}"
        );
        let records = db::list_all_space_records(&state.db, state.db_backend, &space.id, &author)
            .await
            .unwrap();
        assert_eq!(records.len(), 1, "{session_state:?} on {backend:?}");
        assert_eq!(records[0].rkey, rkey);
    }

    #[tokio::test]
    async fn a_native_repo_syncs_after_its_author_signs_out() {
        for (pool, backend) in crate::test_support::test_pools().await {
            sync_with(pool, backend, SessionState::LoggedOut).await;
        }
    }

    #[tokio::test]
    async fn a_native_repo_syncs_after_a_narrower_sign_in() {
        for (pool, backend) in crate::test_support::test_pools().await {
            sync_with(pool, backend, SessionState::Narrower).await;
        }
    }

    #[tokio::test]
    async fn a_native_repo_syncs_after_its_session_expires() {
        for (pool, backend) in crate::test_support::test_pools().await {
            sync_with(pool, backend, SessionState::Expired).await;
        }
    }
}
