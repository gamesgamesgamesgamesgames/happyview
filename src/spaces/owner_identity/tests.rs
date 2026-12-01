use super::*;
use crate::db::adapt_sql;
use p256::ecdsa::signature::Signer;
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

const CREATOR: &str = "did:plc:creator";
const INSTANCE: &str = "did:plc:abcdefghijklmnopqrstuvwx";
const SCOPE: &str = "atproto rpc:dev.happyview.space.addRotationKey?aud=*";

fn p256_key(seed: u8) -> (p256::ecdsa::SigningKey, String) {
    let key = p256::ecdsa::SigningKey::from_slice(&[seed; 32]).unwrap();
    let did_key = happyview_plc::private_key_to_did_key(&[seed; 32]).unwrap();
    (key, did_key)
}

fn k256_key(seed: u8) -> (k256::ecdsa::SigningKey, String) {
    let key = k256::ecdsa::SigningKey::from_slice(&[seed; 32]).unwrap();
    let mut bytes = vec![0xe7, 0x01];
    bytes.extend_from_slice(key.verifying_key().to_sec1_point(true).as_bytes());
    let did_key = format!(
        "did:key:{}",
        multibase::encode(multibase::Base::Base58Btc, &bytes)
    );
    (key, did_key)
}

fn jws(alg: &str, claims: serde_json::Value, sign: impl Fn(&[u8]) -> Vec<u8>) -> String {
    let header =
        URL_SAFE_NO_PAD.encode(serde_json::json!({ "alg": alg, "typ": "JWT" }).to_string());
    let payload = URL_SAFE_NO_PAD.encode(claims.to_string());
    let message = format!("{header}.{payload}");
    format!(
        "{message}.{}",
        URL_SAFE_NO_PAD.encode(sign(message.as_bytes()))
    )
}

fn claims(space_did: &str, key: &str, iat: i64, exp: i64) -> serde_json::Value {
    serde_json::json!({
        "iss": CREATOR, "aud": space_did, "lxm": ADD_ROTATION_KEY,
        "key": key, "iat": iat, "exp": exp,
    })
}

fn p256_proof(key: &p256::ecdsa::SigningKey, claims: serde_json::Value) -> String {
    jws("ES256", claims, |m| {
        let sig: p256::ecdsa::Signature = key.sign(m);
        sig.normalize_s().to_bytes().to_vec()
    })
}

const NOW: i64 = 1_800_000_000;
const SPACE_DID: &str = "did:plc:space";

#[test]
fn a_proof_signed_by_the_key_for_this_addition_passes() {
    let (key, did_key) = p256_key(9);
    let proof = p256_proof(&key, claims(SPACE_DID, &did_key, NOW, NOW + 120));
    verify_proof(&proof, CREATOR, SPACE_DID, &did_key, NOW).unwrap();

    let (key, did_key) = k256_key(9);
    let proof = jws("ES256K", claims(SPACE_DID, &did_key, NOW, NOW + 120), |m| {
        let sig: k256::ecdsa::Signature = key.sign(m);
        sig.normalize_s().to_bytes().to_vec()
    });
    verify_proof(&proof, CREATOR, SPACE_DID, &did_key, NOW).unwrap();
}

#[test]
fn a_proof_is_refused_unless_everything_matches() {
    let (key, did_key) = p256_key(9);
    let (other, other_did_key) = p256_key(10);
    let good = claims(SPACE_DID, &did_key, NOW, NOW + 120);
    let with = |field: &str, value: serde_json::Value| {
        let mut c = good.clone();
        c[field] = value;
        c
    };
    for (why, proof, key_named) in [
        (
            "signed by another key",
            p256_proof(&other, good.clone()),
            did_key.clone(),
        ),
        (
            "for another key",
            p256_proof(&other, claims(SPACE_DID, &other_did_key, NOW, NOW + 120)),
            did_key.clone(),
        ),
        (
            "from someone else",
            p256_proof(&key, with("iss", "did:plc:other".into())),
            did_key.clone(),
        ),
        (
            "for another space",
            p256_proof(&key, with("aud", "did:plc:otherspace".into())),
            did_key.clone(),
        ),
        (
            "for another method",
            p256_proof(&key, with("lxm", "dev.happyview.space.other".into())),
            did_key.clone(),
        ),
        (
            "expired",
            p256_proof(&key, claims(SPACE_DID, &did_key, NOW - 600, NOW - 300)),
            did_key.clone(),
        ),
        (
            "too long-lived",
            p256_proof(&key, claims(SPACE_DID, &did_key, NOW, NOW + 3600)),
            did_key.clone(),
        ),
        (
            "issued in the future",
            p256_proof(&key, claims(SPACE_DID, &did_key, NOW + 600, NOW + 700)),
            did_key.clone(),
        ),
        (
            "the wrong algorithm",
            jws("ES256K", good.clone(), |m| {
                let sig: p256::ecdsa::Signature = key.sign(m);
                sig.to_bytes().to_vec()
            }),
            did_key.clone(),
        ),
        ("not a JWS", "not.a.jws.at.all".to_string(), did_key.clone()),
        (
            "for a key that isn't a did:key",
            p256_proof(&key, good.clone()),
            "z123".to_string(),
        ),
    ] {
        assert!(
            matches!(
                verify_proof(&proof, CREATOR, SPACE_DID, &key_named, NOW),
                Err(AppError::BadRequest(_))
            ),
            "{why}"
        );
    }
}

#[test]
fn only_the_dedicated_scope_counts() {
    for (scopes, ok) in [
        ("atproto rpc:dev.happyview.space.addRotationKey?aud=*", true),
        (
            &format!("atproto rpc:dev.happyview.space.addRotationKey?aud={INSTANCE}%23happyview")
                as &str,
            true,
        ),
        ("atproto transition:generic", false),
        ("atproto rpc:*?aud=*", false),
        (
            "atproto rpc:dev.happyview.space.addRotationKey?aud=did:web:other.example",
            false,
        ),
        ("atproto", false),
    ] {
        assert_eq!(holds_dedicated_scope(scopes, INSTANCE), ok, "{scopes}");
    }
}

/// A creator's app session, with `scopes` both registered and granted,
/// registered `granted_secs_ago`.
async fn session(state: &AppState, scopes: &str, granted_secs_ago: i64) -> Claims {
    let now = crate::db::now_rfc3339();
    let client_id = uuid::Uuid::new_v4().to_string();
    let client_key = format!("hvc_{}", uuid::Uuid::new_v4().simple());
    let dpop_key_id = uuid::Uuid::new_v4().to_string();
    crate::db::query(&adapt_sql(
        "INSERT INTO happyview_api_clients (id, client_key, client_secret_hash, name, client_id_url, client_uri, redirect_uris, scopes, client_type, is_active, created_by, created_at, updated_at) VALUES (?, ?, '', 'test', ?, '', '[]', '', 'confidential', 1, ?, ?, ?)",
        state.db_backend,
    ))
    .bind(&client_id)
    .bind(&client_key)
    .bind(format!("https://client.test/{client_id}"))
    .bind(CREATOR)
    .bind(&now)
    .bind(&now)
    .execute(&state.db)
    .await
    .unwrap();
    crate::db::query(&adapt_sql(
        "INSERT INTO happyview_dpop_keys (id, provision_id, api_client_id, private_key_enc, jwk_thumbprint, created_at) VALUES (?, ?, ?, X'00', '', ?)",
        state.db_backend,
    ))
    .bind(&dpop_key_id)
    .bind(uuid::Uuid::new_v4().to_string())
    .bind(&client_id)
    .bind(&now)
    .execute(&state.db)
    .await
    .unwrap();
    crate::db::query(&adapt_sql(
        "INSERT INTO happyview_dpop_sessions (id, api_client_id, dpop_key_id, user_did, access_token_enc, scopes, granted_scope, token_expires_at, granted_at, created_at, updated_at) VALUES (?, ?, ?, ?, X'00', ?, ?, ?, ?, ?, ?)",
        state.db_backend,
    ))
    .bind(uuid::Uuid::new_v4().to_string())
    .bind(&client_id)
    .bind(&dpop_key_id)
    .bind(CREATOR)
    .bind(scopes)
    .bind(scopes)
    .bind((chrono::Utc::now() + chrono::Duration::hours(1)).to_rfc3339())
    .bind((chrono::Utc::now() - chrono::Duration::seconds(granted_secs_ago)).to_rfc3339())
    .bind(&now)
    .bind(&now)
    .execute(&state.db)
    .await
    .unwrap();
    Claims::for_test(CREATOR, Some(&client_key), Some(&dpop_key_id))
}

struct Harness {
    state: AppState,
    _plc: MockServer,
    space: Space,
}

async fn harness(owner_mode: bool) -> Harness {
    let mut state = crate::test_support::test_state_with_pool(
        crate::test_support::migrated_memory_pool().await,
    );
    let plc = MockServer::start().await;
    state.config.plc_url = plc.uri();
    state.config.public_url = "https://hv.example".into();
    Mock::given(method("POST"))
        .respond_with(ResponseTemplate::new(200))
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
    let space = crate::spaces::service::create_space(
        &state,
        CREATOR,
        "com.example.forum",
        "general",
        None,
        None,
        None,
        None,
        None,
        None,
        None,
    )
    .await
    .unwrap();
    let genesis: serde_json::Value = plc.received_requests().await.unwrap()[0]
        .body_json()
        .unwrap();
    Mock::given(method("GET"))
        .and(path(format!("/{}/log/audit", space.did)))
        .respond_with(
            ResponseTemplate::new(200).set_body_json(serde_json::json!([{
                "did": space.did, "cid": "bafyreigenesis", "nullified": false,
                "createdAt": "2026-12-01T00:00:00.000Z", "operation": genesis,
            }])),
        )
        .mount(&plc)
        .await;
    if owner_mode {
        crate::admin::settings::put_setting(
            &state.db,
            ROTATION_KEYS_SETTING,
            "owner",
            state.db_backend,
        )
        .await
        .unwrap();
    }
    Harness {
        state,
        _plc: plc,
        space,
    }
}

impl Harness {
    fn space_ref(&self) -> String {
        format!(
            "at:space/{}/{}/{}",
            self.space.did, self.space.type_nsid, self.space.skey
        )
    }

    async fn add(&self, claims: Claims, seed: u8) -> Result<Summary, AppError> {
        let (key, did_key) = p256_key(seed);
        let now = chrono::Utc::now().timestamp();
        let proof = p256_proof(&key, claims_for(&self.space.did, &did_key, now));
        add_rotation_key(
            State(self.state.clone()),
            xrpc(claims),
            Json(AddRotationKeyInput {
                space: self.space_ref(),
                key: did_key,
                position: None,
                proof,
            }),
        )
        .await
        .map(|Json(s)| s)
    }
}

fn claims_for(space_did: &str, key: &str, now: i64) -> serde_json::Value {
    claims(space_did, key, now, now + 120)
}

fn xrpc(identity: Claims) -> XrpcClaims {
    XrpcClaims {
        identity: Some(identity),
        space_credential: None,
        space_audience: None,
        service_auth: None,
    }
}

#[tokio::test]
async fn the_creator_adds_their_key_with_a_fresh_dedicated_grant_and_a_proof() {
    let h = harness(true).await;
    let claims = session(&h.state, SCOPE, 30).await;
    let summary = h.add(claims, 9).await.unwrap();
    assert_eq!(summary.rotation_keys_added, vec![p256_key(9).1]);

    let (actor,): (String,) = crate::db::query_as("SELECT actor_did FROM happyview_space_plc_ops")
        .fetch_one(&h.state.db)
        .await
        .unwrap();
    assert_eq!(actor, CREATOR);
}

#[tokio::test]
async fn nothing_reaches_owners_unless_the_operator_allows_it() {
    let h = harness(false).await;
    crate::admin::settings::put_setting(
        &h.state.db,
        ROTATION_KEYS_SETTING,
        "admin",
        h.state.db_backend,
    )
    .await
    .unwrap();
    let claims = session(&h.state, SCOPE, 30).await;
    assert!(matches!(
        h.add(claims, 9).await,
        Err(AppError::Forbidden(_))
    ));
}

#[tokio::test]
async fn only_the_creator_may_add_a_key() {
    let h = harness(true).await;
    let mut claims = session(&h.state, SCOPE, 30).await;
    claims = Claims::for_test(
        "did:plc:someoneelse",
        claims.client_key(),
        claims.dpop_key_id(),
    );
    assert!(matches!(
        h.add(claims, 9).await,
        Err(AppError::Forbidden(_))
    ));
}

#[tokio::test]
async fn a_stale_grant_must_be_renewed() {
    let h = harness(true).await;
    let claims = session(&h.state, SCOPE, GRANT_MAX_AGE_SECS + 60).await;
    let err = h.add(claims, 9).await.unwrap_err();
    assert!(
        matches!(&err, AppError::XrpcError { code, .. } if *code == "ReauthRequired"),
        "{err:?}"
    );
}

#[tokio::test]
async fn a_session_without_the_dedicated_scope_is_refused() {
    let h = harness(true).await;
    let claims = session(&h.state, "atproto transition:generic", 30).await;
    assert!(matches!(
        h.add(claims, 9).await,
        Err(AppError::Forbidden(_))
    ));
}

#[tokio::test]
async fn a_cookie_session_has_no_grant_to_check() {
    let h = harness(true).await;
    assert!(matches!(
        h.add(Claims::for_test(CREATOR, None, None), 9).await,
        Err(AppError::Forbidden(_))
    ));
}

#[tokio::test]
async fn the_creator_sees_the_identity_only_in_owner_mode() {
    let h = harness(true).await;
    let claims = session(&h.state, SCOPE, 30).await;
    let Json(view) = get_identity(
        State(h.state.clone()),
        xrpc(claims.clone()),
        Query(GetIdentityParams {
            space: h.space_ref(),
        }),
    )
    .await
    .unwrap();
    assert!(view.happyview_can_sign);

    let off = harness(false).await;
    let err = get_identity(
        State(off.state.clone()),
        xrpc(Claims::for_test(CREATOR, None, None)),
        Query(GetIdentityParams {
            space: off.space_ref(),
        }),
    )
    .await
    .err()
    .unwrap();
    assert!(matches!(err, AppError::Forbidden(_)), "{err:?}");
}
