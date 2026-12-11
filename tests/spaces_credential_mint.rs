mod common;

use axum::body::Body;
use axum::http::{HeaderName, HeaderValue, Request, StatusCode};
use happyview::db::now_rfc3339;
use happyview::spaces::db as spaces_db;
use happyview::spaces::types::*;
use http_body_util::BodyExt;
use serde_json::{Value, json};
use serial_test::serial;
use tower::ServiceExt;
use uuid::Uuid;

use common::app::TestApp;

const AUTHORITY: &str = "did:plc:mint-authority";
const MEMBER: &str = "did:plc:mint-member";

fn space_uri() -> String {
    format!("at://{AUTHORITY}/space/com.example.mint/main")
}

async fn enable_spaces(app: &TestApp) {
    let (name, value) = app.admin_cookie();
    let req = Request::builder()
        .method("PUT")
        .uri("/admin/settings/feature.spaces_enabled")
        .header(name, value)
        .header("content-type", "application/json")
        .body(Body::from(json!({ "value": "true" }).to_string()))
        .unwrap();
    assert!(
        app.router
            .clone()
            .oneshot(req)
            .await
            .unwrap()
            .status()
            .is_success(),
        "failed to enable spaces"
    );
}

fn cookie_for(app: &TestApp, did: &str) -> (HeaderName, HeaderValue) {
    common::auth::admin_cookie_header(did, &app.state.cookie_key)
}

async fn json_of(resp: axum::http::Response<Body>) -> Value {
    let body = resp.into_body().collect().await.unwrap().to_bytes();
    serde_json::from_slice(&body).unwrap_or(json!(null))
}

/// Set up a space with `MEMBER` as a read member, and return a fresh delegation
/// token issued to `MEMBER`.
async fn setup_and_get_delegation_token(app: &TestApp) -> String {
    enable_spaces(app).await;

    let space_id = Uuid::new_v4().to_string();
    let now = now_rfc3339();
    let space = Space {
        id: space_id.clone(),
        did: AUTHORITY.to_string(),
        authority_did: AUTHORITY.to_string(),
        creator_did: AUTHORITY.to_string(),
        type_nsid: "com.example.mint".to_string(),
        skey: "main".to_string(),
        display_name: None,
        description: None,
        read_policy: Policy::MemberList,
        write_policy: Policy::MemberList,
        app_access: AppAccess::Open,
        config: SpaceConfig::default(),
        revision: None,
        created_at: now.clone(),
        updated_at: now.clone(),
    };
    spaces_db::create_space(&app.state.db, app.state.db_backend, &space)
        .await
        .unwrap();
    spaces_db::add_member(
        &app.state.db,
        app.state.db_backend,
        &SpaceMember {
            id: Uuid::new_v4().to_string(),
            space_id,
            did: MEMBER.to_string(),
            access: MemberAccess::READ,
            is_delegation: false,
            granted_by: Some(AUTHORITY.to_string()),
            created_at: now,
        },
    )
    .await
    .unwrap();

    // MEMBER obtains a delegation token (proof of membership).
    let (name, value) = cookie_for(app, MEMBER);
    let req = Request::builder()
        .method("GET")
        .uri(format!(
            "/xrpc/com.atproto.space.getDelegationToken?space={}",
            urlencoding::encode(&space_uri())
        ))
        .header(name, value)
        .body(Body::empty())
        .unwrap();
    let resp = app.router.clone().oneshot(req).await.unwrap();
    assert_eq!(resp.status(), StatusCode::OK, "getDelegationToken failed");
    let body = json_of(resp).await;
    // `delegationToken` is the earlier name, returned until v3.
    assert_eq!(body["delegationToken"], body["token"]);
    body["token"].as_str().expect("token").to_string()
}

/// A fresh key for a syncer to bind a credential to.
fn syncer_key() -> p256::ecdsa::SigningKey {
    use rand::Rng;
    let mut bytes = [0u8; 32];
    rand::rng().fill_bytes(&mut bytes);
    p256::ecdsa::SigningKey::from_slice(&bytes).unwrap()
}

/// `getSpaceCredential` as Proposal 0016 shapes it: the space, the key to
/// bind the credential to, and the delegation token, all in the body.
fn credential_req(delegation_token: &str, key: Option<&p256::ecdsa::SigningKey>) -> Request<Body> {
    let mut body = json!({ "space": space_uri(), "delegationToken": delegation_token });
    if let Some(key) = key {
        body["credentialKid"] = json!(happyview::spaces::http_signature::did_key(
            key.verifying_key()
        ));
    }
    Request::builder()
        .method("POST")
        .uri("/xrpc/com.atproto.space.getSpaceCredential")
        .header("content-type", "application/json")
        .body(Body::from(body.to_string()))
        .unwrap()
}

/// The claims of a JWT, unverified.
fn claims_of(jwt: &str) -> Value {
    use base64::Engine;
    let payload = jwt.split('.').nth(1).unwrap();
    serde_json::from_slice(
        &base64::engine::general_purpose::URL_SAFE_NO_PAD
            .decode(payload)
            .unwrap(),
    )
    .unwrap()
}

#[tokio::test]
#[serial]
async fn mints_a_credential_bound_to_the_key_that_signed_for_it() {
    common::require_db!();
    let app = TestApp::new_with_encryption().await;
    let token = setup_and_get_delegation_token(&app).await;
    let key = syncer_key();

    let resp = app
        .router
        .clone()
        .oneshot(credential_req(&token, Some(&key)))
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let credential = json_of(resp).await["credential"]
        .as_str()
        .expect("a credential")
        .to_string();
    assert_eq!(
        claims_of(&credential)["cnf"]["kid"],
        json!(happyview::spaces::http_signature::did_key(
            key.verifying_key()
        ))
    );
}

/// A delegation token alone is not enough: without a key to bind, the
/// credential would be a bearer token. A key that is not P-256 cannot sign
/// the requests that use it.
#[tokio::test]
#[serial]
async fn refuses_a_request_that_names_no_p256_key() {
    common::require_db!();
    let app = TestApp::new_with_encryption().await;
    let token = setup_and_get_delegation_token(&app).await;

    let resp = app
        .router
        .clone()
        .oneshot(credential_req(&token, None))
        .await
        .unwrap();
    assert!(resp.status().is_client_error(), "{}", resp.status());

    let mut req = credential_req(&token, Some(&syncer_key()));
    let body = json!({
        "space": space_uri(),
        "delegationToken": token,
        "credentialKid": "did:key:zQ3shokFTS3brHcDQrn82RUDfCZESWL1ZdCEJwekUDPQiYBme",
    });
    *req.body_mut() = Body::from(body.to_string());
    let resp = app.router.clone().oneshot(req).await.unwrap();
    assert_eq!(resp.status(), StatusCode::BAD_REQUEST);
    assert_eq!(json_of(resp).await["error"], json!("InvalidRequest"));
}

/// A PDS that serves spaces mints delegation tokens with the account's own
/// signing key, which is found through the account's DID document.
#[tokio::test]
#[serial]
async fn accepts_a_delegation_token_signed_by_the_account() {
    use happyview::spaces::credential::{DelegationTokenClaims, sign_delegation_token};

    common::require_db!();
    let app = TestApp::new_with_encryption().await;
    setup_and_get_delegation_token(&app).await;

    let mut bytes = [0u8; 32];
    {
        use rand::Rng;
        rand::rng().fill_bytes(&mut bytes);
    }
    let account_key = k256::ecdsa::SigningKey::from_slice(&bytes).unwrap();
    let mut multikey = vec![0xe7, 0x01];
    multikey.extend_from_slice(account_key.verifying_key().to_sec1_point(true).as_bytes());
    let plc_store = common::plc::setup_mock_plc(&app.mock_server).await;
    plc_store.write().await.insert(
        MEMBER.to_string(),
        json!({
            "id": MEMBER,
            "verificationMethod": [{
                "id": format!("{MEMBER}#atproto"),
                "type": "Multikey",
                "controller": MEMBER,
                "publicKeyMultibase": multibase::encode(multibase::Base::Base58Btc, multikey),
            }],
            "service": [],
        }),
    );

    let now = chrono::Utc::now().timestamp() as u64;
    let token = sign_delegation_token(
        &DelegationTokenClaims {
            iss: MEMBER.to_string(),
            sub: space_uri(),
            aud: format!("{AUTHORITY}#atproto_pds"),
            iat: now,
            exp: now + 60,
            jti: Uuid::new_v4().to_string(),
        },
        &account_key,
    )
    .unwrap();

    let resp = app
        .router
        .clone()
        .oneshot(credential_req(&token, Some(&syncer_key())))
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
}

/// A delegation token is single-use, so one captured in transit cannot be
/// exchanged again for a credential bound to someone else's key.
#[tokio::test]
#[serial]
async fn refuses_a_delegation_token_that_was_already_exchanged() {
    common::require_db!();
    let app = TestApp::new_with_encryption().await;
    let token = setup_and_get_delegation_token(&app).await;

    let first = app
        .router
        .clone()
        .oneshot(credential_req(&token, Some(&syncer_key())))
        .await
        .unwrap();
    assert_eq!(first.status(), StatusCode::OK);

    let replay = app
        .router
        .clone()
        .oneshot(credential_req(&token, Some(&syncer_key())))
        .await
        .unwrap();
    assert_eq!(replay.status(), StatusCode::BAD_REQUEST);
    assert_eq!(
        json_of(replay).await["error"],
        json!("InvalidDelegationToken")
    );
}

/// HappyView signs its delegation tokens with a key of its own, stored sealed,
/// not with the encryption key used as a signing key. A token signed that way,
/// as every token was before, is refused, and asking again gets a good one.
#[tokio::test]
#[serial]
async fn refuses_a_delegation_token_signed_with_the_encryption_key() {
    use happyview::spaces::credential::{DelegationTokenClaims, sign_delegation_token};

    common::require_db!();
    let app = TestApp::new_with_encryption().await;
    let fresh = setup_and_get_delegation_token(&app).await;

    let legacy_key = k256::ecdsa::SigningKey::from_slice(&common::db::TEST_ENCRYPTION_KEY).unwrap();
    let now = chrono::Utc::now().timestamp() as u64;
    let token = sign_delegation_token(
        &DelegationTokenClaims {
            iss: MEMBER.to_string(),
            sub: space_uri(),
            aud: format!("{AUTHORITY}#atproto_pds"),
            iat: now,
            exp: now + 60,
            jti: Uuid::new_v4().to_string(),
        },
        &legacy_key,
    )
    .unwrap();

    let resp = app
        .router
        .clone()
        .oneshot(credential_req(&token, Some(&syncer_key())))
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::BAD_REQUEST);
    assert_eq!(
        json_of(resp).await["error"],
        json!("InvalidDelegationToken")
    );

    let retry = app
        .router
        .clone()
        .oneshot(credential_req(&fresh, Some(&syncer_key())))
        .await
        .unwrap();
    assert_eq!(retry.status(), StatusCode::OK);
}

/// A space created here has a DID of its own. A credential for it is signed
/// with that DID's `#atproto` key, names `#atproto` as its `kid` and the space
/// DID as its issuer, as Proposal 0016 requires, and verifies against the key
/// the DID's genesis operation published. A delegation token for it is
/// addressed to the space DID's `#atproto_pds`.
#[tokio::test]
#[serial]
async fn a_credential_for_a_space_on_its_own_did_is_signed_as_that_did() {
    use base64::Engine;
    use p256::ecdsa::signature::Verifier;

    common::require_db!();
    let app = TestApp::new_with_encryption().await;
    enable_spaces(&app).await;
    let creator = format!("did:plc:creator{}", Uuid::new_v4().simple());

    let (name, value) = cookie_for(&app, &creator);
    let req = Request::builder()
        .method("POST")
        .uri("/xrpc/com.atproto.space.createSpace")
        .header(name.clone(), value.clone())
        .header("content-type", "application/json")
        .body(Body::from(
            json!({ "spaceType": "com.example.mint", "skey": "own", "policy": { "$type": "com.atproto.memberspace.policy" } }).to_string(),
        ))
        .unwrap();
    let resp = app.router.clone().oneshot(req).await.unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let space = json_of(resp).await["uri"].as_str().unwrap().to_string();
    let space_did = space
        .trim_start_matches("at://")
        .split('/')
        .next()
        .unwrap()
        .to_string();
    assert!(space_did.starts_with("did:plc:"));

    let genesis: Value = app
        .mock_server
        .received_requests()
        .await
        .unwrap()
        .into_iter()
        .find(|r| r.method.as_str() == "POST" && r.url.path() == format!("/{space_did}"))
        .map(|r| serde_json::from_slice(&r.body).unwrap())
        .expect("the space's DID was published");
    assert_eq!(happyview_plc::derive_did(&genesis).unwrap(), space_did);
    // Simplespace syncers find the same key as `#atproto_space`, and this
    // instance as `#atproto_space_host`.
    assert_eq!(
        genesis["verificationMethods"]["atproto_space"],
        genesis["verificationMethods"]["atproto"]
    );
    assert_eq!(
        genesis["services"]["atproto_space_host"]["type"],
        json!("AtprotoSpaceHost")
    );
    assert_eq!(
        genesis["services"]["atproto_space_host"]["endpoint"],
        genesis["services"]["atproto_pds"]["endpoint"]
    );

    let req = Request::builder()
        .method("GET")
        .uri(format!(
            "/xrpc/com.atproto.space.getDelegationToken?space={}",
            urlencoding::encode(&space)
        ))
        .header(name, value)
        .body(Body::empty())
        .unwrap();
    let resp = app.router.clone().oneshot(req).await.unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let token = json_of(resp).await["token"].as_str().unwrap().to_string();
    assert_eq!(claims_of(&token)["aud"], format!("{space_did}#atproto_pds"));

    let key = syncer_key();
    let req = Request::builder()
        .method("POST")
        .uri("/xrpc/com.atproto.space.getSpaceCredential")
        .header("content-type", "application/json")
        .body(Body::from(
            json!({
                "space": space,
                "credentialKid": happyview::spaces::http_signature::did_key(key.verifying_key()),
                "delegationToken": token,
            })
            .to_string(),
        ))
        .unwrap();
    let resp = app.router.clone().oneshot(req).await.unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let credential = json_of(resp).await["credential"]
        .as_str()
        .unwrap()
        .to_string();

    let parts: Vec<&str> = credential.split('.').collect();
    let b64 = base64::engine::general_purpose::URL_SAFE_NO_PAD;
    let header: Value = serde_json::from_slice(&b64.decode(parts[0]).unwrap()).unwrap();
    assert_eq!(header["kid"], "#atproto");
    assert_eq!(claims_of(&credential)["iss"], space_did);

    let published = genesis["verificationMethods"]["atproto"].as_str().unwrap();
    let (_, multikey) = multibase::decode(published.trim_start_matches("did:key:")).unwrap();
    assert_eq!(&multikey[..2], &[0x80, 0x24], "a P-256 key");
    let verifying = p256::ecdsa::VerifyingKey::from_sec1_bytes(&multikey[2..]).unwrap();
    let signature = p256::ecdsa::Signature::from_slice(&b64.decode(parts[2]).unwrap()).unwrap();
    verifying
        .verify(format!("{}.{}", parts[0], parts[1]).as_bytes(), &signature)
        .expect("the credential verifies against the space DID's published #atproto key");
}

/// Seed a space under `AUTHORITY` whose read policy is `read_policy`.
async fn seed_space(app: &TestApp, skey: &str, read_policy: Policy) -> String {
    seed_space_with_apps(app, skey, read_policy, AppAccess::Open).await
}

/// As [`seed_space`], with `app_access`.
async fn seed_space_with_apps(
    app: &TestApp,
    skey: &str,
    read_policy: Policy,
    app_access: AppAccess,
) -> String {
    let now = now_rfc3339();
    spaces_db::create_space(
        &app.state.db,
        app.state.db_backend,
        &Space {
            id: Uuid::new_v4().to_string(),
            did: AUTHORITY.to_string(),
            authority_did: AUTHORITY.to_string(),
            creator_did: AUTHORITY.to_string(),
            type_nsid: "com.example.mint".to_string(),
            skey: skey.to_string(),
            display_name: None,
            description: None,
            read_policy,
            write_policy: Policy::MemberList,
            app_access,
            config: SpaceConfig::default(),
            revision: None,
            created_at: now.clone(),
            updated_at: now,
        },
    )
    .await
    .unwrap();
    format!("at://{AUTHORITY}/space/com.example.mint/{skey}")
}

fn bare_credential_req(space: &str) -> Request<Body> {
    Request::builder()
        .method("POST")
        .uri("/xrpc/com.atproto.space.getSpaceCredential")
        .header("content-type", "application/json")
        .body(Body::from(
            json!({
                "space": space,
                "credentialKid": happyview::spaces::http_signature::did_key(
                    syncer_key().verifying_key()
                ),
            })
            .to_string(),
        ))
        .unwrap()
}

/// A space anyone may read issues a credential with no delegation token, so a
/// syncer can read it without acting for a user.
#[tokio::test]
#[serial]
async fn a_public_space_issues_a_credential_without_a_delegation_token() {
    common::require_db!();
    let app = TestApp::new_with_encryption().await;
    enable_spaces(&app).await;
    let space = seed_space(&app, "public", Policy::Public).await;

    let resp = app
        .router
        .clone()
        .oneshot(bare_credential_req(&space))
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    assert!(json_of(resp).await["credential"].is_string());
}

/// Any other space needs to know who it is issuing to, and answers as if it
/// did not exist.
#[tokio::test]
#[serial]
async fn a_member_space_refuses_a_request_without_a_delegation_token() {
    common::require_db!();
    let app = TestApp::new_with_encryption().await;
    enable_spaces(&app).await;
    let space = seed_space(&app, "members", Policy::MemberList).await;

    let resp = app
        .router
        .clone()
        .oneshot(bare_credential_req(&space))
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::BAD_REQUEST);
    assert_eq!(json_of(resp).await["error"], json!("SpaceNotFound"));
}

/// The key to bind is named `credentialKey` since the Nov 12 revision and
/// `credentialKid` before it; both are accepted. A request naming neither is
/// the simplespace exchange.
#[tokio::test]
#[serial]
async fn the_key_to_bind_is_named_either_way() {
    common::require_db!();
    let app = TestApp::new_with_encryption().await;
    enable_spaces(&app).await;
    let space = seed_space(&app, "named", Policy::Public).await;
    let key = happyview::spaces::http_signature::did_key(syncer_key().verifying_key());
    let ask = |body: Value| {
        Request::builder()
            .method("POST")
            .uri("/xrpc/com.atproto.space.getSpaceCredential")
            .header("content-type", "application/json")
            .body(Body::from(body.to_string()))
            .unwrap()
    };
    for field in ["credentialKey", "credentialKid"] {
        let resp = app
            .router
            .clone()
            .oneshot(ask(json!({ "space": space, field: key })))
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK, "{field}");
        assert!(json_of(resp).await["credential"].is_string(), "{field}");
    }
    let resp = app
        .router
        .clone()
        .oneshot(ask(
            json!({ "space": space, "credentialKey": "did:key:nope" }),
        ))
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::BAD_REQUEST);
    assert!(
        json_of(resp).await["message"]
            .as_str()
            .unwrap()
            .contains("credentialKey"),
        "the error names the field the request used"
    );

    // Naming two different keys is refused rather than resolved.
    let resp = app
        .router
        .clone()
        .oneshot(ask(json!({
            "space": space,
            "credentialKey": key,
            "credentialKid": happyview::spaces::http_signature::did_key(syncer_key().verifying_key()),
        })))
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::BAD_REQUEST);
    assert!(
        json_of(resp).await["message"]
            .as_str()
            .unwrap()
            .contains("different keys")
    );

    // Naming neither is the simplespace exchange, which needs its signature.
    let resp = app
        .router
        .clone()
        .oneshot(ask(json!({ "space": space })))
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);
    assert_eq!(json_of(resp).await["error"], json!("BadSpaceSignature"));
}

/// An account the space does not admit gets the same answer whichever app it
/// comes through: the app is only weighed for an account the space admits.
#[tokio::test]
#[serial]
async fn the_account_is_settled_before_the_app() {
    common::require_db!();
    let app = TestApp::new_with_encryption().await;
    enable_spaces(&app).await;
    let space = seed_space_with_apps(
        &app,
        "apps",
        Policy::MemberList,
        AppAccess::AllowList {
            allowed: vec!["https://allowed.example/client-metadata.json".into()],
        },
    )
    .await;

    let resp = app
        .router
        .clone()
        .oneshot(bare_credential_req(&space))
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::BAD_REQUEST);
    assert_eq!(json_of(resp).await["error"], json!("SpaceNotFound"));
}

/// A delegation token is addressed to the space host as the authority's
/// `#atproto_pds`; one addressed to the earlier `#atproto_space_host` is
/// refused.
#[tokio::test]
#[serial]
async fn refuses_a_delegation_token_addressed_to_the_earlier_service() {
    use happyview::spaces::credential::{DelegationTokenClaims, sign_delegation_token};

    common::require_db!();
    let app = TestApp::new_with_encryption().await;
    setup_and_get_delegation_token(&app).await;
    let key = happyview::spaces::delegation_key::load(
        &app.state.db,
        app.state.db_backend,
        &app.state.config.keyring().unwrap(),
    )
    .await
    .unwrap()
    .expect("a delegation key, minted by getDelegationToken");
    let now = chrono::Utc::now().timestamp() as u64;
    let token = sign_delegation_token(
        &DelegationTokenClaims {
            iss: MEMBER.to_string(),
            sub: space_uri(),
            aud: format!("{AUTHORITY}#atproto_space_host"),
            iat: now,
            exp: now + 60,
            jti: Uuid::new_v4().to_string(),
        },
        &key,
    )
    .unwrap();

    let resp = app
        .router
        .clone()
        .oneshot(credential_req(&token, Some(&syncer_key())))
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::BAD_REQUEST);
    assert_eq!(
        json_of(resp).await["error"],
        json!("InvalidDelegationToken")
    );
}

/// An authority revokes credentials by `jti` with `notifyCredentialRevoked`.
/// Only the space's authority may, a repeat changes nothing, and a revoked
/// credential is refused from then on.
#[tokio::test]
#[serial]
async fn the_authority_revokes_a_credential_by_jti() {
    revokes_by_jti("com.atproto.space.notifyCredentialRevoked").await;
}

/// The same, under the Nov 12 name, `notifyCredentialsRevoked`.
#[tokio::test]
#[serial]
async fn the_authority_revokes_a_credential_by_jti_under_the_plural_name() {
    revokes_by_jti("com.atproto.space.notifyCredentialsRevoked").await;
}

async fn revokes_by_jti(method: &str) {
    common::require_db!();
    let mut app = TestApp::new_with_encryption().await;
    let plc_store = common::plc::setup_mock_plc(&app.mock_server).await;
    let instance_did = app.setup_did_web().await;
    let token = setup_and_get_delegation_token(&app).await;
    let resp = app
        .router
        .clone()
        .oneshot(credential_req(&token, Some(&syncer_key())))
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let credential = json_of(resp).await["credential"]
        .as_str()
        .unwrap()
        .to_string();
    let jti = claims_of(&credential)["jti"].as_str().unwrap().to_string();
    let space = spaces_db::get_space_by_address(
        &app.state.db,
        app.state.db_backend,
        AUTHORITY,
        "com.example.mint",
        "main",
    )
    .await
    .unwrap()
    .unwrap();

    let revoke = |auth: String| {
        Request::builder()
            .method("POST")
            .uri(format!("/xrpc/{method}"))
            .header("content-type", "application/json")
            .header("authorization", auth)
            .header("host", "127.0.0.1:0")
            .body(Body::from(
                json!({ "space": space_uri(), "credentials": [jti] }).to_string(),
            ))
            .unwrap()
    };
    let lxm = Some(method);

    let stranger = app
        .service_auth_jwt_for(&plc_store, "did:plc:stranger", &instance_did, "", lxm)
        .await;
    let resp = app.router.clone().oneshot(revoke(stranger)).await.unwrap();
    assert_eq!(resp.status(), StatusCode::FORBIDDEN);
    assert!(
        !spaces_db::is_space_credential_jti_revoked(
            &app.state.db,
            app.state.db_backend,
            &space.id,
            &jti
        )
        .await
        .unwrap()
    );

    for _ in 0..2 {
        let auth = app
            .service_auth_jwt_for(&plc_store, AUTHORITY, &instance_did, "", lxm)
            .await;
        let resp = app.router.clone().oneshot(revoke(auth)).await.unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
    }
    assert!(
        spaces_db::is_space_credential_jti_revoked(
            &app.state.db,
            app.state.db_backend,
            &space.id,
            &jti
        )
        .await
        .unwrap()
    );
}

/// Proposal 0016 addresses a revocation to the DID of an account whose repo
/// the receiving host serves. One addressed to an account whose repo in the
/// space this instance holds is taken, from the space's authority only; one
/// addressed to an account whose repo is held only in another space, or not
/// at all, is not.
#[tokio::test]
#[serial]
async fn a_revocation_addressed_to_an_account_whose_repo_is_held_here_is_taken() {
    common::require_db!();
    let mut app = TestApp::new_with_encryption().await;
    let plc_store = common::plc::setup_mock_plc(&app.mock_server).await;
    app.setup_did_web().await;
    let token = setup_and_get_delegation_token(&app).await;
    let resp = app
        .router
        .clone()
        .oneshot(credential_req(&token, Some(&syncer_key())))
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let credential = json_of(resp).await["credential"]
        .as_str()
        .unwrap()
        .to_string();
    let jti = claims_of(&credential)["jti"].as_str().unwrap().to_string();
    let space = spaces_db::get_space_by_address(
        &app.state.db,
        app.state.db_backend,
        AUTHORITY,
        "com.example.mint",
        "main",
    )
    .await
    .unwrap()
    .unwrap();

    // MEMBER's repo in this space is held here; ELSEWHERE's is held only in
    // another space.
    const ELSEWHERE: &str = "did:plc:mint-elsewhere";
    {
        let mut conn = app.state.db.acquire().await.unwrap();
        spaces_db::get_or_create_repo_state(&mut conn, app.state.db_backend, &space.id, MEMBER)
            .await
            .unwrap();
    }
    let other = seed_space(&app, "other", Policy::MemberList).await;
    let other = spaces_db::get_space_by_address(
        &app.state.db,
        app.state.db_backend,
        AUTHORITY,
        "com.example.mint",
        "other",
    )
    .await
    .unwrap()
    .unwrap_or_else(|| panic!("{other} was seeded"));
    {
        let mut conn = app.state.db.acquire().await.unwrap();
        spaces_db::get_or_create_repo_state(&mut conn, app.state.db_backend, &other.id, ELSEWHERE)
            .await
            .unwrap();
    }

    let revoked = || async {
        spaces_db::is_space_credential_jti_revoked(
            &app.state.db,
            app.state.db_backend,
            &space.id,
            &jti,
        )
        .await
        .unwrap()
    };
    for method in [
        "com.atproto.space.notifyCredentialsRevoked",
        "com.atproto.space.notifyCredentialRevoked",
    ] {
        let revoke = |auth: String| {
            Request::builder()
                .method("POST")
                .uri(format!("/xrpc/{method}"))
                .header("content-type", "application/json")
                .header("authorization", auth)
                .header("host", "127.0.0.1:0")
                .body(Body::from(
                    json!({ "space": space_uri(), "credentials": [jti] }).to_string(),
                ))
                .unwrap()
        };
        let lxm = Some(method);

        for aud in [ELSEWHERE, "did:plc:mint-nobody"] {
            let auth = app
                .service_auth_jwt_for(&plc_store, AUTHORITY, aud, "", lxm)
                .await;
            let resp = app.router.clone().oneshot(revoke(auth)).await.unwrap();
            assert_eq!(resp.status(), StatusCode::UNAUTHORIZED, "{method} {aud}");
            assert!(!revoked().await, "{method} {aud}");
        }

        // Anyone else gets one answer, whoever the token is addressed to.
        let mut answers = Vec::new();
        for aud in [MEMBER, ELSEWHERE, "did:plc:mint-nobody"] {
            let stranger = app
                .service_auth_jwt_for(&plc_store, "did:plc:stranger", aud, "", lxm)
                .await;
            let resp = app.router.clone().oneshot(revoke(stranger)).await.unwrap();
            assert_eq!(resp.status(), StatusCode::FORBIDDEN, "{method} {aud}");
            answers.push(json_of(resp).await);
        }
        assert!(answers.windows(2).all(|w| w[0] == w[1]), "{answers:?}");
        assert!(!revoked().await, "{method}");
    }

    // Only the revocation methods take a token addressed to an account.
    let lxm = "com.atproto.space.notifyRepoUpdate";
    let auth = app
        .service_auth_jwt_for(&plc_store, AUTHORITY, MEMBER, "", Some(lxm))
        .await;
    let resp = app
        .router
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri(format!("/xrpc/{lxm}"))
                .header("content-type", "application/json")
                .header("authorization", auth)
                .header("host", "127.0.0.1:0")
                .body(Body::from(json!({ "space": space_uri() }).to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);

    let method = "com.atproto.space.notifyCredentialsRevoked";
    for _ in 0..2 {
        let auth = app
            .service_auth_jwt_for(&plc_store, AUTHORITY, MEMBER, "", Some(method))
            .await;
        let resp = app
            .router
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri(format!("/xrpc/{method}"))
                    .header("content-type", "application/json")
                    .header("authorization", auth)
                    .header("host", "127.0.0.1:0")
                    .body(Body::from(
                        json!({ "space": space_uri(), "credentials": [jti] }).to_string(),
                    ))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
    }
    assert!(revoked().await);

    // A repo migrating to its author's PDS is still held here.
    let mut conn = app.state.db.acquire().await.unwrap();
    let mut st =
        spaces_db::get_or_create_repo_state(&mut conn, app.state.db_backend, &space.id, ELSEWHERE)
            .await
            .unwrap();
    st.host_mode = happyview::spaces::host_mode::HostMode::Migrating;
    spaces_db::update_repo_state(&mut *conn, app.state.db_backend, &st)
        .await
        .unwrap();
    drop(conn);
    let auth = app
        .service_auth_jwt_for(&plc_store, AUTHORITY, ELSEWHERE, "", Some(method))
        .await;
    let resp = app
        .router
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri(format!("/xrpc/{method}"))
                .header("content-type", "application/json")
                .header("authorization", auth)
                .header("host", "127.0.0.1:0")
                .body(Body::from(
                    json!({ "space": space_uri(), "credentials": ["another-jti"] }).to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
}

/// A revocation addressed to an account needs no instance identity, and is
/// bound to the method its `lxm` names.
#[tokio::test]
#[serial]
async fn a_revocation_addressed_to_an_account_needs_no_instance_identity() {
    common::require_db!();
    let mut app = TestApp::new_with_encryption().await;
    let plc_store = common::plc::setup_mock_plc(&app.mock_server).await;
    app.setup_not_exposed().await;
    let token = setup_and_get_delegation_token(&app).await;
    let resp = app
        .router
        .clone()
        .oneshot(credential_req(&token, Some(&syncer_key())))
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let credential = json_of(resp).await["credential"]
        .as_str()
        .unwrap()
        .to_string();
    let jti = claims_of(&credential)["jti"].as_str().unwrap().to_string();
    let space = spaces_db::get_space_by_address(
        &app.state.db,
        app.state.db_backend,
        AUTHORITY,
        "com.example.mint",
        "main",
    )
    .await
    .unwrap()
    .unwrap();
    {
        let mut conn = app.state.db.acquire().await.unwrap();
        spaces_db::get_or_create_repo_state(&mut conn, app.state.db_backend, &space.id, MEMBER)
            .await
            .unwrap();
    }
    let revoke = |method: &str, auth: String| {
        Request::builder()
            .method("POST")
            .uri(format!("/xrpc/{method}"))
            .header("content-type", "application/json")
            .header("authorization", auth)
            .body(Body::from(
                json!({ "space": space_uri(), "credentials": [jti] }).to_string(),
            ))
            .unwrap()
    };
    let plural = "com.atproto.space.notifyCredentialsRevoked";
    let singular = "com.atproto.space.notifyCredentialRevoked";

    // Bound to the other revocation method: refused.
    let auth = app
        .service_auth_jwt_for(&plc_store, AUTHORITY, MEMBER, "", Some(singular))
        .await;
    let resp = app
        .router
        .clone()
        .oneshot(revoke(plural, auth))
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);
    assert!(
        !spaces_db::is_space_credential_jti_revoked(
            &app.state.db,
            app.state.db_backend,
            &space.id,
            &jti
        )
        .await
        .unwrap()
    );

    let auth = app
        .service_auth_jwt_for(&plc_store, AUTHORITY, MEMBER, "", Some(plural))
        .await;
    let resp = app
        .router
        .clone()
        .oneshot(revoke(plural, auth))
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    assert!(
        spaces_db::is_space_credential_jti_revoked(
            &app.state.db,
            app.state.db_backend,
            &space.id,
            &jti
        )
        .await
        .unwrap()
    );
}

/// A client attestation is addressed to the space host as the authority's
/// `#atproto_pds`, and is single use.
#[tokio::test]
#[serial]
async fn a_client_attestation_is_addressed_to_the_space_host_and_used_once() {
    use base64::Engine;
    use p256::ecdsa::signature::Signer;
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, ResponseTemplate};

    common::require_db!();
    let app = TestApp::new_with_encryption().await;
    enable_spaces(&app).await;
    let space = seed_space(&app, "attested", Policy::Public).await;

    let app_key = syncer_key();
    let point = app_key.verifying_key().to_sec1_point(false);
    let b64 = base64::engine::general_purpose::URL_SAFE_NO_PAD;
    Mock::given(method("GET"))
        .and(path("/client-metadata.json"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "jwks": { "keys": [{
                "kty": "EC", "crv": "P-256", "kid": "k1",
                "x": b64.encode(point.x().unwrap()),
                "y": b64.encode(point.y().unwrap()),
            }]},
        })))
        .mount(&app.mock_server)
        .await;
    let client_id = format!("{}/client-metadata.json", app.mock_server.uri());

    let attestation = |aud: String| {
        let now = chrono::Utc::now().timestamp() as u64;
        let header = b64.encode(
            json!({ "typ": "atproto-client-attestation+jwt", "alg": "ES256", "kid": "k1" })
                .to_string(),
        );
        let payload = b64.encode(
            json!({
                "iss": client_id, "sub": client_id, "aud": aud,
                "iat": now, "exp": now + 60, "jti": Uuid::new_v4().to_string(),
            })
            .to_string(),
        );
        let signature: p256::ecdsa::Signature =
            app_key.sign(format!("{header}.{payload}").as_bytes());
        format!("{header}.{payload}.{}", b64.encode(signature.to_bytes()))
    };
    let request = |attestation: &str| {
        Request::builder()
            .method("POST")
            .uri("/xrpc/com.atproto.space.getSpaceCredential")
            .header("content-type", "application/json")
            .body(Body::from(
                json!({
                    "space": space,
                    "credentialKid": happyview::spaces::http_signature::did_key(
                        syncer_key().verifying_key()
                    ),
                    "clientAttestation": attestation,
                })
                .to_string(),
            ))
            .unwrap()
    };

    let bare = attestation(AUTHORITY.to_string());
    let resp = app.router.clone().oneshot(request(&bare)).await.unwrap();
    assert_eq!(resp.status(), StatusCode::BAD_REQUEST);
    assert_eq!(
        json_of(resp).await["error"],
        json!("InvalidClientAttestation")
    );

    let addressed = attestation(format!("{AUTHORITY}#atproto_pds"));
    let resp = app
        .router
        .clone()
        .oneshot(request(&addressed))
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let resp = app
        .router
        .clone()
        .oneshot(request(&addressed))
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::BAD_REQUEST);
    assert_eq!(
        json_of(resp).await["error"],
        json!("InvalidClientAttestation")
    );
}

/// Create a space on its own DID through `createSpace` as `creator`,
/// returning its uri and DID.
async fn create_on_its_own_did(app: &TestApp, creator: &str, skey: &str) -> (String, String) {
    let (name, value) = cookie_for(app, creator);
    let req = Request::builder()
        .method("POST")
        .uri("/xrpc/com.atproto.space.createSpace")
        .header(name, value)
        .header("content-type", "application/json")
        .body(Body::from(
            json!({ "spaceType": "com.example.mint", "skey": skey, "policy": { "$type": "com.atproto.memberspace.policy" } }).to_string(),
        ))
        .unwrap();
    let resp = app.router.clone().oneshot(req).await.unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let uri = json_of(resp).await["uri"].as_str().unwrap().to_string();
    let did = uri
        .trim_start_matches("at://")
        .split('/')
        .next()
        .unwrap()
        .to_string();
    (uri, did)
}

/// A revocation's service auth is bound to its space: one addressed to
/// another space's DID is refused, though this instance holds both and the
/// caller is the authority it names.
#[tokio::test]
#[serial]
async fn a_revocation_addressed_to_another_space_is_refused() {
    common::require_db!();
    let app = TestApp::new_with_encryption().await;
    let plc_store = common::plc::setup_mock_plc(&app.mock_server).await;
    enable_spaces(&app).await;
    let creator = format!("did:plc:creator{}", Uuid::new_v4().simple());
    let (space, space_did) = create_on_its_own_did(&app, &creator, "revoked").await;
    let (_, other_did) = create_on_its_own_did(&app, &creator, "elsewhere").await;

    let revoke = |auth: String| {
        Request::builder()
            .method("POST")
            .uri("/xrpc/com.atproto.space.notifyCredentialRevoked")
            .header("content-type", "application/json")
            .header("authorization", auth)
            .body(Body::from(
                json!({ "space": space, "credentials": ["some-jti"] }).to_string(),
            ))
            .unwrap()
    };
    let lxm = Some("com.atproto.space.notifyCredentialRevoked");

    let misaddressed = app
        .service_auth_jwt_for(&plc_store, &space_did, &other_did, "#atproto_pds", lxm)
        .await;
    let resp = app
        .router
        .clone()
        .oneshot(revoke(misaddressed))
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);
    assert_eq!(json_of(resp).await["error"], json!("BadServiceAudience"));

    let addressed = app
        .service_auth_jwt_for(&plc_store, &space_did, &space_did, "#atproto_pds", lxm)
        .await;
    let resp = app.router.clone().oneshot(revoke(addressed)).await.unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
}

/// Anonymous credential requests, which public spaces allow, spend the
/// anonymous rate-limit bucket.
#[tokio::test]
#[serial]
async fn anonymous_credential_requests_are_rate_limited() {
    common::require_db!();
    let app = TestApp::new_with_encryption().await;
    enable_spaces(&app).await;
    let space = seed_space(&app, "limited", Policy::Public).await;
    app.state.rate_limiter.register_client_limit(
        "anonymous".into(),
        Some(1),
        Some(0.000_1),
        happyview::rate_limit::BudgetScope::Client,
        100,
        2.0,
    );

    let first = app
        .router
        .clone()
        .oneshot(bare_credential_req(&space))
        .await
        .unwrap();
    assert_eq!(first.status(), StatusCode::OK);
    let second = app
        .router
        .clone()
        .oneshot(bare_credential_req(&space))
        .await
        .unwrap();
    assert_eq!(second.status(), StatusCode::TOO_MANY_REQUESTS);
}

/// The anonymous bucket is charged before a delegation token is looked at, so
/// a forged token cannot skip it, nor buy an issuer lookup per request.
#[tokio::test]
#[serial]
async fn a_delegation_token_does_not_skip_the_rate_limit() {
    use happyview::spaces::credential::{DelegationTokenClaims, sign_delegation_token};

    common::require_db!();
    let app = TestApp::new_with_encryption().await;
    enable_spaces(&app).await;
    let space = seed_space(&app, "forged", Policy::MemberList).await;
    app.state.rate_limiter.register_client_limit(
        "anonymous".into(),
        Some(1),
        Some(0.000_1),
        happyview::rate_limit::BudgetScope::Client,
        100,
        2.0,
    );

    let mut bytes = [0u8; 32];
    {
        use rand::Rng;
        rand::rng().fill_bytes(&mut bytes);
    }
    let now = chrono::Utc::now().timestamp() as u64;
    let forged = sign_delegation_token(
        &DelegationTokenClaims {
            iss: "did:web:forged.example.com".to_string(),
            sub: space.clone(),
            aud: format!("{AUTHORITY}#atproto_pds"),
            iat: now,
            exp: now + 60,
            jti: Uuid::new_v4().to_string(),
        },
        &k256::ecdsa::SigningKey::from_slice(&bytes).unwrap(),
    )
    .unwrap();
    let request = |token: &str| {
        Request::builder()
            .method("POST")
            .uri("/xrpc/com.atproto.space.getSpaceCredential")
            .header("content-type", "application/json")
            .body(Body::from(
                json!({
                    "space": space,
                    "credentialKid": happyview::spaces::http_signature::did_key(
                        syncer_key().verifying_key()
                    ),
                    "delegationToken": token,
                })
                .to_string(),
            ))
            .unwrap()
    };

    let first = app.router.clone().oneshot(request("")).await.unwrap();
    assert_ne!(first.status(), StatusCode::TOO_MANY_REQUESTS);
    for token in ["", forged.as_str()] {
        let resp = app.router.clone().oneshot(request(token)).await.unwrap();
        assert_eq!(resp.status(), StatusCode::TOO_MANY_REQUESTS, "{token:?}");
    }
}

/// A space on its own DID, created by a fresh creator, with a delegation
/// token for it from this instance. Returns the space URI, its DID, the
/// token, and the DID's genesis operation.
async fn own_did_space_and_token(app: &TestApp, skey: &str) -> (String, String, String, Value) {
    let creator = format!("did:plc:creator{}", Uuid::new_v4().simple());
    let (name, value) = cookie_for(app, &creator);
    let req = Request::builder()
        .method("POST")
        .uri("/xrpc/com.atproto.space.createSpace")
        .header(name.clone(), value.clone())
        .header("content-type", "application/json")
        .body(Body::from(
            json!({ "spaceType": "com.example.mint", "skey": skey, "policy": { "$type": "com.atproto.memberspace.policy" } }).to_string(),
        ))
        .unwrap();
    let resp = app.router.clone().oneshot(req).await.unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    // `uri`, the `at://` form, which this test takes apart.
    let space = json_of(resp).await["uri"].as_str().unwrap().to_string();
    let space_did = space
        .trim_start_matches("at://")
        .split('/')
        .next()
        .unwrap()
        .to_string();
    let genesis: Value = app
        .mock_server
        .received_requests()
        .await
        .unwrap()
        .into_iter()
        .find(|r| r.method.as_str() == "POST" && r.url.path() == format!("/{space_did}"))
        .map(|r| serde_json::from_slice(&r.body).unwrap())
        .expect("the space's DID was published");

    let req = Request::builder()
        .uri(format!(
            "/xrpc/com.atproto.space.getDelegationToken?space={}",
            urlencoding::encode(&space)
        ))
        .header(name, value)
        .body(Body::empty())
        .unwrap();
    let resp = app.router.clone().oneshot(req).await.unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let token = json_of(resp).await["token"].as_str().unwrap().to_string();
    (space, space_did, token, genesis)
}

/// The simplespace exchange: the delegation token as the bearer token, and the
/// key to bind named by an `atproto-space` signature over `Authorization`.
fn simplespace_credential_req(
    space: &str,
    token: &str,
    key: &p256::ecdsa::SigningKey,
) -> Request<Body> {
    let headers =
        happyview::spaces::http_signature::sign_legacy(key, &format!("Bearer {token}"), None);
    let mut req = Request::builder()
        .method("POST")
        .uri("/xrpc/com.atproto.space.getSpaceCredential")
        .header("content-type", "application/json");
    for (name, value) in &headers {
        req = req.header(name, value);
    }
    req.body(Body::from(json!({ "space": space }).to_string()))
        .unwrap()
}

/// A simplespace client exchanges its delegation token as it always did. Its
/// credential names the key `#atproto_space`, which the space DID publishes
/// beside `#atproto`, and it presents the credential under the
/// `Atproto-Space` scheme.
#[tokio::test]
#[serial]
async fn a_simplespace_client_gets_and_uses_a_credential_its_way() {
    use base64::Engine;
    use p256::ecdsa::signature::Verifier;

    common::require_db!();
    let app = TestApp::new_with_encryption().await;
    enable_spaces(&app).await;
    let (space, space_did, token, genesis) = own_did_space_and_token(&app, "simple").await;
    let key = syncer_key();

    let resp = app
        .router
        .clone()
        .oneshot(simplespace_credential_req(&space, &token, &key))
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let credential = json_of(resp).await["credential"]
        .as_str()
        .unwrap()
        .to_string();

    let parts: Vec<&str> = credential.split('.').collect();
    let b64 = base64::engine::general_purpose::URL_SAFE_NO_PAD;
    let header: Value = serde_json::from_slice(&b64.decode(parts[0]).unwrap()).unwrap();
    assert_eq!(header["kid"], "#atproto_space");
    let claims = claims_of(&credential);
    assert_eq!(claims["iss"], space_did);
    assert_eq!(
        claims["cnf"]["kid"],
        json!(happyview::spaces::http_signature::did_key(
            key.verifying_key()
        ))
    );
    let published = genesis["verificationMethods"]["atproto_space"]
        .as_str()
        .unwrap();
    let (_, multikey) = multibase::decode(published.trim_start_matches("did:key:")).unwrap();
    let verifying = p256::ecdsa::VerifyingKey::from_sec1_bytes(&multikey[2..]).unwrap();
    let signature = p256::ecdsa::Signature::from_slice(&b64.decode(parts[2]).unwrap()).unwrap();
    verifying
        .verify(format!("{}.{}", parts[0], parts[1]).as_bytes(), &signature)
        .expect("the credential verifies against the published #atproto_space key");

    // Presented the simplespace way, the credential reads the space.
    let headers = happyview::spaces::http_signature::sign_legacy(
        &key,
        &format!("Atproto-Space {credential}"),
        Some(&space_did),
    );
    let mut req = Request::builder().uri(format!(
        "/xrpc/com.atproto.simplespace.getSpace?space={}",
        urlencoding::encode(&space)
    ));
    for (name, value) in &headers {
        req = req.header(name, value);
    }
    let resp = app
        .router
        .clone()
        .oneshot(req.body(Body::empty()).unwrap())
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);

    // Signed by another key, it does not.
    let headers = happyview::spaces::http_signature::sign_legacy(
        &syncer_key(),
        &format!("Atproto-Space {credential}"),
        Some(&space_did),
    );
    let mut req = Request::builder().uri(format!(
        "/xrpc/com.atproto.simplespace.getSpace?space={}",
        urlencoding::encode(&space)
    ));
    for (name, value) in &headers {
        req = req.header(name, value);
    }
    let resp = app
        .router
        .clone()
        .oneshot(req.body(Body::empty()).unwrap())
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);
}

/// The simplespace exchange binds the key its signature names, so a request
/// with no such signature, or a token signed by someone else, gets nothing.
#[tokio::test]
#[serial]
async fn a_simplespace_exchange_needs_its_signature_and_its_token() {
    common::require_db!();
    let app = TestApp::new_with_encryption().await;
    enable_spaces(&app).await;
    let (space, _, token, _) = own_did_space_and_token(&app, "unsigned").await;

    let req = Request::builder()
        .method("POST")
        .uri("/xrpc/com.atproto.space.getSpaceCredential")
        .header("content-type", "application/json")
        .header("authorization", format!("Bearer {token}"))
        .body(Body::from(json!({ "space": space }).to_string()))
        .unwrap();
    let resp = app.router.clone().oneshot(req).await.unwrap();
    assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);
    assert_eq!(json_of(resp).await["error"], json!("BadSpaceSignature"));

    let resp = app
        .router
        .clone()
        .oneshot(simplespace_credential_req(
            &space,
            "not-a-token",
            &syncer_key(),
        ))
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::BAD_REQUEST);
    assert_eq!(
        json_of(resp).await["error"],
        json!("InvalidDelegationToken")
    );
}

/// A simplespace PDS addresses its delegation tokens to the space host as
/// `#atproto_space_host`. The simplespace exchange accepts that; the Oct 29
/// and Nov 12 exchanges, which address `#atproto_pds`, do not.
#[tokio::test]
#[serial]
async fn the_simplespace_exchange_accepts_a_token_for_the_space_host() {
    use happyview::spaces::credential::{DelegationTokenClaims, sign_delegation_token};

    common::require_db!();
    let app = TestApp::new_with_encryption().await;
    setup_and_get_delegation_token(&app).await;

    let mut bytes = [0u8; 32];
    {
        use rand::Rng;
        rand::rng().fill_bytes(&mut bytes);
    }
    let account_key = k256::ecdsa::SigningKey::from_slice(&bytes).unwrap();
    let mut multikey = vec![0xe7, 0x01];
    multikey.extend_from_slice(account_key.verifying_key().to_sec1_point(true).as_bytes());
    let plc_store = common::plc::setup_mock_plc(&app.mock_server).await;
    plc_store.write().await.insert(
        MEMBER.to_string(),
        json!({
            "id": MEMBER,
            "verificationMethod": [{
                "id": format!("{MEMBER}#atproto"),
                "type": "Multikey",
                "controller": MEMBER,
                "publicKeyMultibase": multibase::encode(multibase::Base::Base58Btc, multikey),
            }],
            "service": [],
        }),
    );
    let token = || {
        let now = chrono::Utc::now().timestamp() as u64;
        sign_delegation_token(
            &DelegationTokenClaims {
                iss: MEMBER.to_string(),
                sub: space_uri(),
                aud: format!("{AUTHORITY}#atproto_space_host"),
                iat: now,
                exp: now + 60,
                jti: Uuid::new_v4().to_string(),
            },
            &account_key,
        )
        .unwrap()
    };

    let resp = app
        .router
        .clone()
        .oneshot(credential_req(&token(), Some(&syncer_key())))
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::BAD_REQUEST, "Oct 29 exchange");
    assert_eq!(
        json_of(resp).await["error"],
        json!("InvalidDelegationToken")
    );

    let resp = app
        .router
        .clone()
        .oneshot(simplespace_credential_req(
            &space_uri(),
            &token(),
            &syncer_key(),
        ))
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK, "simplespace exchange");
}

/// An account the space no longer admits gets the same answer as one it never
/// knew, even with a delegation token it obtained while it was a member.
#[tokio::test]
#[serial]
async fn an_account_the_space_no_longer_admits_is_told_it_was_not_found() {
    common::require_db!();
    let app = TestApp::new_with_encryption().await;
    let token = setup_and_get_delegation_token(&app).await;
    let space = spaces_db::get_space_by_address(
        &app.state.db,
        app.state.db_backend,
        AUTHORITY,
        "com.example.mint",
        "main",
    )
    .await
    .unwrap()
    .unwrap();
    assert!(
        spaces_db::remove_member(&app.state.db, app.state.db_backend, &space.id, MEMBER)
            .await
            .unwrap()
    );

    let resp = app
        .router
        .clone()
        .oneshot(credential_req(&token, Some(&syncer_key())))
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::BAD_REQUEST);
    assert_eq!(json_of(resp).await["error"], json!("SpaceNotFound"));
}

/// The assertions in a request are checked against its address before the
/// space is looked up, so a bad delegation token or client attestation is
/// answered alike for a space that exists and one that does not.
#[tokio::test]
#[serial]
async fn bad_assertions_are_answered_alike_for_any_address() {
    common::require_db!();
    let app = TestApp::new_with_encryption().await;
    enable_spaces(&app).await;
    let existing = seed_space(&app, "assertions", Policy::MemberList).await;
    let missing = format!("at://{AUTHORITY}/space/com.example.mint/no-such-space");
    let key = happyview::spaces::http_signature::did_key(syncer_key().verifying_key());

    for field in ["delegationToken", "clientAttestation"] {
        let mut answers = Vec::new();
        for space in [&existing, &missing] {
            let req = Request::builder()
                .method("POST")
                .uri("/xrpc/com.atproto.space.getSpaceCredential")
                .header("content-type", "application/json")
                .body(Body::from(
                    json!({
                        "space": space,
                        "credentialKid": key,
                        field: "garbage.garbage.garbage",
                    })
                    .to_string(),
                ))
                .unwrap();
            let resp = app.router.clone().oneshot(req).await.unwrap();
            answers.push((resp.status(), json_of(resp).await["error"].clone()));
        }
        assert_eq!(answers[0], answers[1], "{field}: {answers:?}");
        assert_eq!(answers[0].0, StatusCode::BAD_REQUEST, "{field}");
    }
}

/// An account the space admits, coming through an app its allow list does
/// not name, is told the app is not authorized.
#[tokio::test]
#[serial]
async fn an_admitted_account_through_another_app_is_told_the_app_is_not_authorized() {
    use base64::Engine;
    use p256::ecdsa::signature::Signer;
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, ResponseTemplate};

    common::require_db!();
    let app = TestApp::new_with_encryption().await;
    enable_spaces(&app).await;
    // A space anyone may read admits every account.
    let space = seed_space_with_apps(
        &app,
        "other-app",
        Policy::Public,
        AppAccess::AllowList {
            allowed: vec!["https://allowed.example/client-metadata.json".into()],
        },
    )
    .await;

    let app_key = syncer_key();
    let point = app_key.verifying_key().to_sec1_point(false);
    let b64 = base64::engine::general_purpose::URL_SAFE_NO_PAD;
    Mock::given(method("GET"))
        .and(path("/client-metadata.json"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "jwks": { "keys": [{
                "kty": "EC", "crv": "P-256", "kid": "k1",
                "x": b64.encode(point.x().unwrap()),
                "y": b64.encode(point.y().unwrap()),
            }]},
        })))
        .mount(&app.mock_server)
        .await;
    let client_id = format!("{}/client-metadata.json", app.mock_server.uri());
    let now = chrono::Utc::now().timestamp() as u64;
    let header = b64.encode(
        json!({ "typ": "atproto-client-attestation+jwt", "alg": "ES256", "kid": "k1" }).to_string(),
    );
    let payload = b64.encode(
        json!({
            "iss": client_id, "sub": client_id, "aud": format!("{AUTHORITY}#atproto_pds"),
            "iat": now, "exp": now + 60, "jti": Uuid::new_v4().to_string(),
        })
        .to_string(),
    );
    let signature: p256::ecdsa::Signature = app_key.sign(format!("{header}.{payload}").as_bytes());
    let attestation = format!("{header}.{payload}.{}", b64.encode(signature.to_bytes()));

    let req = Request::builder()
        .method("POST")
        .uri("/xrpc/com.atproto.space.getSpaceCredential")
        .header("content-type", "application/json")
        .body(Body::from(
            json!({
                "space": space,
                "credentialKid": happyview::spaces::http_signature::did_key(
                    syncer_key().verifying_key()
                ),
                "clientAttestation": attestation,
            })
            .to_string(),
        ))
        .unwrap();
    let resp = app.router.clone().oneshot(req).await.unwrap();
    assert_eq!(resp.status(), StatusCode::FORBIDDEN);
    assert_eq!(json_of(resp).await["error"], json!("AppNotAuthorized"));
}

/// A client attestation from an app whose metadata this test serves,
/// addressed to `aud`. Returns the attestation and the app's client id.
async fn attestation_from_an_app(app: &TestApp, aud: &str) -> (String, String) {
    use base64::Engine;
    use p256::ecdsa::signature::Signer;
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, ResponseTemplate};

    let app_key = syncer_key();
    let point = app_key.verifying_key().to_sec1_point(false);
    let b64 = base64::engine::general_purpose::URL_SAFE_NO_PAD;
    Mock::given(method("GET"))
        .and(path("/client-metadata.json"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "jwks": { "keys": [{
                "kty": "EC", "crv": "P-256", "kid": "k1",
                "x": b64.encode(point.x().unwrap()),
                "y": b64.encode(point.y().unwrap()),
            }]},
        })))
        .mount(&app.mock_server)
        .await;
    let client_id = format!("{}/client-metadata.json", app.mock_server.uri());
    let now = chrono::Utc::now().timestamp() as u64;
    let header = b64.encode(
        json!({ "typ": "atproto-client-attestation+jwt", "alg": "ES256", "kid": "k1" }).to_string(),
    );
    let payload = b64.encode(
        json!({
            "iss": client_id, "sub": client_id, "aud": aud,
            "iat": now, "exp": now + 60, "jti": Uuid::new_v4().to_string(),
        })
        .to_string(),
    );
    let signature: p256::ecdsa::Signature = app_key.sign(format!("{header}.{payload}").as_bytes());
    (
        format!("{header}.{payload}.{}", b64.encode(signature.to_bytes())),
        client_id,
    )
}

/// An account the space does not admit is answered `SpaceNotFound` even when
/// it comes through an app the space does not allow: the account is settled
/// first.
#[tokio::test]
#[serial]
async fn a_refused_account_through_another_app_is_told_the_space_was_not_found() {
    common::require_db!();
    let app = TestApp::new_with_encryption().await;
    let token = setup_and_get_delegation_token(&app).await;
    let mut space = spaces_db::get_space_by_address(
        &app.state.db,
        app.state.db_backend,
        AUTHORITY,
        "com.example.mint",
        "main",
    )
    .await
    .unwrap()
    .unwrap();
    space.app_access = AppAccess::AllowList {
        allowed: vec!["https://allowed.example/client-metadata.json".into()],
    };
    spaces_db::update_space(&app.state.db, app.state.db_backend, &space)
        .await
        .unwrap();
    assert!(
        spaces_db::remove_member(&app.state.db, app.state.db_backend, &space.id, MEMBER)
            .await
            .unwrap()
    );
    let (attestation, _) = attestation_from_an_app(&app, &format!("{AUTHORITY}#atproto_pds")).await;

    let req = Request::builder()
        .method("POST")
        .uri("/xrpc/com.atproto.space.getSpaceCredential")
        .header("content-type", "application/json")
        .body(Body::from(
            json!({
                "space": space_uri(),
                "credentialKid": happyview::spaces::http_signature::did_key(
                    syncer_key().verifying_key()
                ),
                "delegationToken": token,
                "clientAttestation": attestation,
            })
            .to_string(),
        ))
        .unwrap();
    let resp = app.router.clone().oneshot(req).await.unwrap();
    assert_eq!(resp.status(), StatusCode::BAD_REQUEST);
    assert_eq!(json_of(resp).await["error"], json!("SpaceNotFound"));
}

/// Simplespace addressed a client attestation to the space's bare DID. The
/// simplespace exchange takes one so addressed, and not one addressed to the
/// Nov 12 audience, which simplespace clients never used.
#[tokio::test]
#[serial]
async fn the_simplespace_exchange_takes_an_attestation_for_the_bare_space_did() {
    common::require_db!();
    // Each case gets an app of its own: a delegation token is used once, and
    // each app serves one attesting client's metadata.
    for (case, nov12_aud) in [("did", false), ("pds", true)] {
        let app = TestApp::new_with_encryption().await;
        enable_spaces(&app).await;
        let key = syncer_key();
        let (space, space_did, token, _) =
            own_did_space_and_token(&app, &format!("attested-{case}")).await;
        let aud = if nov12_aud {
            format!("{space_did}#atproto_pds")
        } else {
            space_did.clone()
        };
        let (attestation, _) = attestation_from_an_app(&app, &aud).await;

        let headers =
            happyview::spaces::http_signature::sign_legacy(&key, &format!("Bearer {token}"), None);
        let mut req = Request::builder()
            .method("POST")
            .uri("/xrpc/com.atproto.space.getSpaceCredential")
            .header("content-type", "application/json");
        for (name, value) in &headers {
            req = req.header(name, value);
        }
        let req = req
            .body(Body::from(
                json!({ "space": space, "clientAttestation": attestation }).to_string(),
            ))
            .unwrap();
        let resp = app.router.clone().oneshot(req).await.unwrap();
        let status = resp.status();
        let body = json_of(resp).await;
        if nov12_aud {
            assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
            assert_eq!(body["error"], json!("InvalidClientAttestation"), "{body}");
            assert!(
                body["message"].as_str().unwrap().contains("aud"),
                "refused for its audience: {body}"
            );
        } else {
            assert_eq!(status, StatusCode::OK, "{body}");
            assert!(body["credential"].is_string(), "{body}");
        }
    }
}

/// A credential issued while a member's removal is committing follows the
/// removal: the credential is stored in a transaction that waits on the space
/// row the removal holds and checks the member list again before the insert,
/// so it is refused rather than left standing after the removal's revocation.
#[tokio::test]
#[serial]
async fn a_credential_issued_while_a_removal_commits_follows_the_removal() {
    common::require_db!();
    let app = TestApp::new_with_encryption().await;
    let backend = app.state.db_backend;
    let token = setup_and_get_delegation_token(&app).await;
    let space = spaces_db::get_space_by_address(
        &app.state.db,
        backend,
        AUTHORITY,
        "com.example.mint",
        "main",
    )
    .await
    .unwrap()
    .unwrap();

    // A removal, as `removeMembers` makes it: the space row first, then the
    // member and its outstanding credentials (none yet), not yet committed.
    let mut removal = happyview::db::begin_write(&app.state.db, backend)
        .await
        .unwrap();
    spaces_db::lock_space_for_members(&mut *removal, backend, &space.id)
        .await
        .unwrap();
    assert!(
        spaces_db::remove_member(&mut *removal, backend, &space.id, MEMBER)
            .await
            .unwrap()
    );
    spaces_db::revoke_space_credentials_for_member(&mut *removal, backend, &space.id, MEMBER)
        .await
        .unwrap();

    // The request is admitted by the member list as committed, and reaches
    // the insert while the removal is still open.
    let router = app.router.clone();
    let key = syncer_key();
    let mint = tokio::spawn(async move {
        let resp = router
            .oneshot(credential_req(&token, Some(&key)))
            .await
            .unwrap();
        let status = resp.status();
        (status, json_of(resp).await)
    });
    until_waiting_on_a_lock(&app).await;
    removal.commit().await.unwrap();

    let (status, body) = mint.await.unwrap();
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert_eq!(body["error"], json!("SpaceNotFound"));
    let outstanding =
        spaces_db::outstanding_credential_jtis(&app.state.db, backend, &space.id, MEMBER)
            .await
            .unwrap();
    assert!(outstanding.is_empty(), "{outstanding:?}");
}

/// A simplespace exchange asking for a credential bound to a DPoP key
/// thumbprint is told this host binds credentials to a did:key.
#[tokio::test]
#[serial]
async fn a_simplespace_exchange_naming_a_dpop_key_is_told_the_binding_offered() {
    common::require_db!();
    let app = TestApp::new_with_encryption().await;
    enable_spaces(&app).await;
    let space = seed_space(&app, "dpop", Policy::Public).await;

    let req = Request::builder()
        .method("POST")
        .uri("/xrpc/com.atproto.space.getSpaceCredential")
        .header("content-type", "application/json")
        .body(Body::from(
            json!({ "space": space, "dpopJkt": "0ZcOCORZNYy-DWpqq30jZyJGHTN0d2HglBV3uiguA4I" })
                .to_string(),
        ))
        .unwrap();
    let resp = app.router.clone().oneshot(req).await.unwrap();
    assert_eq!(resp.status(), StatusCode::BAD_REQUEST);
    let body = json_of(resp).await;
    assert_eq!(body["error"], json!("InvalidRequest"));
    assert!(
        body["message"]
            .as_str()
            .unwrap_or_default()
            .contains("did:key"),
        "{body}"
    );
}

/// Wait until a request on another connection is waiting on a lock, on
/// Postgres; on SQLite, give it time to reach its `BEGIN IMMEDIATE`.
async fn until_waiting_on_a_lock(app: &TestApp) {
    if app.state.db_backend != happyview::db::DatabaseBackend::Postgres {
        tokio::time::sleep(std::time::Duration::from_millis(300)).await;
        return;
    }
    for _ in 0..100 {
        let waiting: i64 = happyview::db::query_scalar(
            "SELECT count(*) FROM pg_stat_activity WHERE datname = current_database() AND wait_event_type = 'Lock'",
        )
        .fetch_one(&app.state.db)
        .await
        .unwrap();
        if waiting > 0 {
            return;
        }
        tokio::time::sleep(std::time::Duration::from_millis(30)).await;
    }
}

/// A credential issued while the space's read policy is being changed
/// follows the new policy: the space is read again under its row lock before
/// the credential is stored.
#[tokio::test]
#[serial]
async fn a_credential_issued_while_the_policy_changes_follows_the_new_policy() {
    common::require_db!();
    let app = TestApp::new_with_encryption().await;
    let backend = app.state.db_backend;
    enable_spaces(&app).await;
    let uri = seed_space(&app, "policy-change", Policy::Public).await;
    let mut space = spaces_db::get_space_by_address(
        &app.state.db,
        backend,
        AUTHORITY,
        "com.example.mint",
        "policy-change",
    )
    .await
    .unwrap()
    .unwrap();

    // The space becomes a member list, not yet committed.
    let mut change = happyview::db::begin_write(&app.state.db, backend)
        .await
        .unwrap();
    space.read_policy = Policy::MemberList;
    spaces_db::update_space(&mut *change, backend, &space)
        .await
        .unwrap();

    let router = app.router.clone();
    let mint = tokio::spawn(async move {
        let resp = router.oneshot(bare_credential_req(&uri)).await.unwrap();
        let status = resp.status();
        (status, json_of(resp).await)
    });
    until_waiting_on_a_lock(&app).await;
    change.commit().await.unwrap();

    let (status, body) = mint.await.unwrap();
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert_eq!(body["error"], json!("SpaceNotFound"));
}

/// A space that takes another's members the simplespace way
/// (`is_delegation`) reads those members again under a lock on that space's
/// row too, so a removal committing there is seen before the credential is
/// stored.
#[tokio::test]
#[serial]
async fn a_credential_issued_while_a_removal_commits_in_a_delegated_space_follows_it() {
    common::require_db!();
    let app = TestApp::new_with_encryption().await;
    let backend = app.state.db_backend;
    // "main" holds MEMBER directly; "outer" takes main's members.
    let token_for_main = setup_and_get_delegation_token(&app).await;
    drop(token_for_main);
    let main = spaces_db::get_space_by_address(
        &app.state.db,
        backend,
        AUTHORITY,
        "com.example.mint",
        "main",
    )
    .await
    .unwrap()
    .unwrap();
    let outer_uri = seed_space(&app, "outer", Policy::MemberList).await;
    let outer = spaces_db::get_space_by_address(
        &app.state.db,
        backend,
        AUTHORITY,
        "com.example.mint",
        "outer",
    )
    .await
    .unwrap()
    .unwrap();
    // An entry added by main's administrator.
    assert!(
        spaces_db::insert_delegation_if_allowed(
            &app.state.db,
            backend,
            &SpaceMember {
                id: Uuid::new_v4().to_string(),
                space_id: outer.id.clone(),
                did: space_uri(),
                access: MemberAccess::READ,
                is_delegation: true,
                granted_by: Some(AUTHORITY.to_string()),
                created_at: now_rfc3339(),
            },
            spaces_db::DelegationConsent::Granted(&main.id),
        )
        .await
        .unwrap()
    );

    // MEMBER's delegation token for "outer".
    let (name, value) = cookie_for(&app, MEMBER);
    let req = Request::builder()
        .method("GET")
        .uri(format!(
            "/xrpc/com.atproto.space.getDelegationToken?space={}",
            urlencoding::encode(&outer_uri)
        ))
        .header(name, value)
        .body(Body::empty())
        .unwrap();
    let resp = app.router.clone().oneshot(req).await.unwrap();
    assert_eq!(resp.status(), StatusCode::OK, "getDelegationToken failed");
    let token = json_of(resp).await["token"].as_str().unwrap().to_string();

    // MEMBER's removal from "main", not yet committed.
    let mut removal = happyview::db::begin_write(&app.state.db, backend)
        .await
        .unwrap();
    spaces_db::lock_space_for_members(&mut *removal, backend, &main.id)
        .await
        .unwrap();
    assert!(
        spaces_db::remove_member(&mut *removal, backend, &main.id, MEMBER)
            .await
            .unwrap()
    );

    let router = app.router.clone();
    let mint = tokio::spawn(async move {
        let req = Request::builder()
            .method("POST")
            .uri("/xrpc/com.atproto.space.getSpaceCredential")
            .header("content-type", "application/json")
            .body(Body::from(
                json!({
                    "space": outer_uri,
                    "delegationToken": token,
                    "credentialKid": happyview::spaces::http_signature::did_key(
                        syncer_key().verifying_key()
                    ),
                })
                .to_string(),
            ))
            .unwrap();
        let resp = router.oneshot(req).await.unwrap();
        let status = resp.status();
        (status, json_of(resp).await)
    });
    until_waiting_on_a_lock(&app).await;
    removal.commit().await.unwrap();

    let (status, body) = mint.await.unwrap();
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert_eq!(body["error"], json!("SpaceNotFound"));
    let outstanding =
        spaces_db::outstanding_credential_jtis(&app.state.db, backend, &outer.id, MEMBER)
            .await
            .unwrap();
    assert!(outstanding.is_empty(), "{outstanding:?}");
}

/// `authorizeSpaceSync`, the merged Nov 12 name of the exchange, as a
/// `credentialKey` request.
fn authorize_req(
    delegation_token: &str,
    key: &p256::ecdsa::SigningKey,
    extra: Value,
) -> Request<Body> {
    let mut body = json!({
        "space": space_uri(),
        "delegationToken": delegation_token,
        "credentialKey": happyview::spaces::http_signature::did_key(key.verifying_key()),
    });
    body.as_object_mut()
        .unwrap()
        .extend(extra.as_object().unwrap().clone());
    Request::builder()
        .method("POST")
        .uri("/xrpc/com.atproto.space.authorizeSpaceSync")
        .header("content-type", "application/json")
        .body(Body::from(body.to_string()))
        .unwrap()
}

/// `authorizeSpaceSync` is the same exchange as `getSpaceCredential`. Before
/// the space's first update there is no `spaceRev`.
#[tokio::test]
#[serial]
async fn authorize_space_sync_mints_a_credential() {
    common::require_db!();
    let app = TestApp::new_with_encryption().await;
    let token = setup_and_get_delegation_token(&app).await;
    let key = syncer_key();
    let resp = app
        .router
        .clone()
        .oneshot(authorize_req(&token, &key, json!({})))
        .await
        .unwrap();
    let status = resp.status();
    let body = json_of(resp).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let claims = claims_of(body["credential"].as_str().unwrap());
    assert_eq!(claims["sub"], json!(space_uri()));
    assert_eq!(
        claims["cnf"]["kid"],
        json!(happyview::spaces::http_signature::did_key(
            key.verifying_key()
        ))
    );
    assert!(body.get("spaceRev").is_none(), "{body}");
}

/// Once the space has been updated, the response carries its revision.
#[tokio::test]
#[serial]
async fn authorize_space_sync_returns_the_space_revision() {
    common::require_db!();
    let app = TestApp::new_with_encryption().await;
    let token = setup_and_get_delegation_token(&app).await;
    let space = spaces_db::get_space_by_address(
        &app.state.db,
        app.state.db_backend,
        AUTHORITY,
        "com.example.mint",
        "main",
    )
    .await
    .unwrap()
    .unwrap();
    let mut conn = app.state.db.acquire().await.unwrap();
    let recorded = happyview::spaces::writers::record(
        &mut conn,
        app.state.db_backend,
        &space.id,
        MEMBER,
        &happyview::tid::generate_tid(),
        &[0u8; 32],
    )
    .await
    .unwrap();
    drop(conn);
    let happyview::spaces::writers::Recorded::Advanced { space_rev, .. } = recorded else {
        panic!("the first write advances the space");
    };

    let resp = app
        .router
        .clone()
        .oneshot(authorize_req(&token, &syncer_key(), json!({})))
        .await
        .unwrap();
    let status = resp.status();
    let body = json_of(resp).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["spaceRev"], json!(space_rev));
}

/// A notification registration isn't taken through the exchange yet, so a
/// request carrying one is refused by name, under either name of the method.
#[tokio::test]
#[serial]
async fn a_registration_in_the_exchange_is_refused_by_name() {
    common::require_db!();
    let app = TestApp::new_with_encryption().await;
    let token = setup_and_get_delegation_token(&app).await;
    let notify = json!({ "notify": { "endpoint": "https://syncer.example", "token": "t" } });

    let resp = app
        .router
        .clone()
        .oneshot(authorize_req(&token, &syncer_key(), notify.clone()))
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::BAD_REQUEST);
    let body = json_of(resp).await;
    assert_eq!(body["error"], json!("InvalidRequest"));
    assert!(
        body["message"].as_str().unwrap().contains("notify"),
        "{body}"
    );

    let mut req = credential_req(&token, Some(&syncer_key()));
    let (parts, body) = req.into_parts();
    let bytes = body.collect().await.unwrap().to_bytes();
    let mut value: Value = serde_json::from_slice(&bytes).unwrap();
    value["notify"] = notify["notify"].clone();
    req = Request::from_parts(parts, Body::from(value.to_string()));
    let resp = app.router.clone().oneshot(req).await.unwrap();
    assert_eq!(resp.status(), StatusCode::BAD_REQUEST);
    assert_eq!(json_of(resp).await["error"], json!("InvalidRequest"));

    // The token was not spent on a refused request.
    let resp = app
        .router
        .clone()
        .oneshot(authorize_req(&token, &syncer_key(), json!({})))
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
}

fn exchange_req(method: &str, space: &str, delegation_token: Option<&str>) -> Request<Body> {
    let key = happyview::spaces::http_signature::did_key(syncer_key().verifying_key());
    let mut body = match method {
        "authorizeSpaceSync" => json!({ "space": space, "credentialKey": key }),
        _ => json!({ "space": space, "credentialKid": key }),
    };
    if let Some(token) = delegation_token {
        body["delegationToken"] = json!(token);
    }
    Request::builder()
        .method("POST")
        .uri(format!("/xrpc/com.atproto.space.{method}"))
        .header("content-type", "application/json")
        .body(Body::from(body.to_string()))
        .unwrap()
}

/// After deleteSpace, a request whose delegation token verifies is told the
/// space was deleted; one with no verified assertion is told it isn't found.
#[tokio::test]
#[serial]
async fn a_deleted_space_answers_space_deleted_to_a_verified_request() {
    common::require_db!();
    let app = TestApp::new_with_encryption().await;
    enable_spaces(&app).await;
    let creator = format!("did:plc:creator{}", Uuid::new_v4().simple());
    let (space, space_did) = create_on_its_own_did(&app, &creator, "deleted").await;

    let (name, value) = cookie_for(&app, &creator);
    // A token is spent once verified, so each request takes its own.
    let mut tokens = Vec::new();
    for _ in 0..5 {
        let req = Request::builder()
            .uri(format!(
                "/xrpc/com.atproto.space.getDelegationToken?space={}",
                urlencoding::encode(&space)
            ))
            .header(name.clone(), value.clone())
            .body(Body::empty())
            .unwrap();
        let resp = app.router.clone().oneshot(req).await.unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        tokens.push(json_of(resp).await["token"].as_str().unwrap().to_string());
    }

    // Before the deletion, the same request is answered with a credential.
    let resp = app
        .router
        .clone()
        .oneshot(exchange_req(
            "authorizeSpaceSync",
            &space,
            Some(&tokens.pop().unwrap()),
        ))
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);

    let req = Request::builder()
        .method("POST")
        .uri("/xrpc/com.atproto.space.deleteSpace")
        .header(name, value)
        .header("content-type", "application/json")
        .body(Body::from(json!({ "space": space }).to_string()))
        .unwrap();
    let resp = app.router.clone().oneshot(req).await.unwrap();
    assert!(resp.status().is_success(), "deleteSpace: {}", resp.status());

    let at_space = format!("at:space/{space_did}/com.example.mint/deleted");
    for method in ["authorizeSpaceSync", "getSpaceCredential"] {
        for form in [&space, &at_space] {
            let resp = app
                .router
                .clone()
                .oneshot(exchange_req(method, form, Some(&tokens.pop().unwrap())))
                .await
                .unwrap();
            assert_eq!(resp.status(), StatusCode::BAD_REQUEST, "{method} {form}");
            assert_eq!(
                json_of(resp).await["error"],
                json!("SpaceDeleted"),
                "{method} {form}"
            );
        }

        let resp = app
            .router
            .clone()
            .oneshot(exchange_req(method, &space, None))
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::BAD_REQUEST, "{method}");
        assert_eq!(
            json_of(resp).await["error"],
            json!("SpaceNotFound"),
            "{method}"
        );
    }
}

/// A space created again after its deletion issues credentials, and a space
/// DID whose space was never created answers SpaceNotFound to a verified
/// request.
#[tokio::test]
#[serial]
async fn only_a_deleted_space_answers_space_deleted() {
    common::require_db!();
    let app = TestApp::new_with_encryption().await;
    enable_spaces(&app).await;
    let creator = format!("did:plc:creator{}", Uuid::new_v4().simple());
    let (space, space_did) = create_on_its_own_did(&app, &creator, "again").await;
    let (name, value) = cookie_for(&app, &creator);
    let token = |app: &TestApp| {
        let req = Request::builder()
            .uri(format!(
                "/xrpc/com.atproto.space.getDelegationToken?space={}",
                urlencoding::encode(&space)
            ))
            .header(name.clone(), value.clone())
            .body(Body::empty())
            .unwrap();
        let router = app.router.clone();
        async move {
            let resp = router.oneshot(req).await.unwrap();
            assert_eq!(resp.status(), StatusCode::OK);
            json_of(resp).await["token"].as_str().unwrap().to_string()
        }
    };
    let verified = token(&app).await;

    let req = Request::builder()
        .method("POST")
        .uri("/xrpc/com.atproto.space.deleteSpace")
        .header(name.clone(), value.clone())
        .header("content-type", "application/json")
        .body(Body::from(json!({ "space": space }).to_string()))
        .unwrap();
    assert!(
        app.router
            .clone()
            .oneshot(req)
            .await
            .unwrap()
            .status()
            .is_success()
    );

    // Created again: the same DID, out of deletion.
    let (again, again_did) = create_on_its_own_did(&app, &creator, "again").await;
    assert_eq!(again_did, space_did);
    let resp = app
        .router
        .clone()
        .oneshot(exchange_req(
            "authorizeSpaceSync",
            &again,
            Some(&token(&app).await),
        ))
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);

    // A space DID whose genesis was never submitted names no space, deleted
    // or not; a token verified for another space doesn't make it one.
    happyview::db::query(&happyview::db::adapt_sql(
        "UPDATE happyview_space_authorities SET plc_state = 'prepared', deleted_at = NULL WHERE did = ?",
        app.state.db_backend,
    ))
    .bind(&space_did)
    .execute(&app.state.db)
    .await
    .unwrap();
    let other = format!("at:space/{space_did}/com.example.mint/never");
    let resp = app
        .router
        .clone()
        .oneshot(exchange_req("authorizeSpaceSync", &other, None))
        .await
        .unwrap();
    assert_eq!(json_of(resp).await["error"], json!("SpaceNotFound"));
    let resp = app
        .router
        .clone()
        .oneshot(exchange_req("authorizeSpaceSync", &other, Some(&verified)))
        .await
        .unwrap();
    assert_eq!(
        json_of(resp).await["error"],
        json!("InvalidDelegationToken")
    );
}
