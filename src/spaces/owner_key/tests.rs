//! A space's creator adding their own key: every gate, end to end through
//! the router, and what each refusal leaves unspent.

use super::*;
use axum::body::Body;
use axum::http::Request;
use tower::ServiceExt;
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

const CREATOR: &str = "did:plc:ownerkeycreator";
const SOMEONE: &str = "did:plc:ownerkeysomeone";

struct World {
    state: AppState,
    plc: MockServer,
    space: Space,
    genesis: serde_json::Value,
}

async fn world() -> World {
    let mut state = crate::test_support::test_state_with_pool(
        crate::test_support::migrated_memory_pool().await,
    );
    let plc = MockServer::start().await;
    state.config.plc_url = plc.uri();
    state.config.public_url = "https://hv.example".into();
    state.config.session_secret = "a-session-secret-long-enough-for-cookie-auth-0123456789".into();
    Mock::given(method("POST"))
        .respond_with(ResponseTemplate::new(200))
        .mount(&plc)
        .await;
    let skey = uuid::Uuid::new_v4().simple().to_string();
    let did = crate::spaces::authority::create(&state, CREATOR, "com.example.forum", &skey, None)
        .await
        .unwrap();
    let genesis: serde_json::Value = plc.received_requests().await.unwrap()[0]
        .body_json()
        .unwrap();
    Mock::given(method("GET"))
        .and(path(format!("/{did}/log/audit")))
        .respond_with(
            ResponseTemplate::new(200).set_body_json(serde_json::json!([{
                "did": did, "cid": "bafyreigenesis", "nullified": false,
                "createdAt": "2026-12-01T00:00:00.000Z", "operation": genesis,
            }])),
        )
        .with_priority(5)
        .mount(&plc)
        .await;
    let now = now_rfc3339();
    let space = Space {
        id: uuid::Uuid::new_v4().to_string(),
        did: did.clone(),
        authority_did: did,
        creator_did: CREATOR.into(),
        type_nsid: "com.example.forum".into(),
        skey,
        display_name: None,
        description: None,
        read_policy: Default::default(),
        write_policy: Default::default(),
        app_access: Default::default(),
        config: Default::default(),
        revision: None,
        created_at: now.clone(),
        updated_at: now,
    };
    crate::spaces::db::create_space(&state.db, state.db_backend, &space)
        .await
        .unwrap();
    crate::admin::settings::put_setting(&state.db, SETTING, "on", state.db_backend)
        .await
        .unwrap();
    state
        .domain_cache
        .insert(crate::domain::Domain {
            id: "primary".into(),
            url: "https://hv.example".into(),
            is_primary: true,
            created_at: now_rfc3339(),
            updated_at: now_rfc3339(),
        })
        .await;
    World {
        state,
        plc,
        space,
        genesis,
    }
}

async fn log_is(plc: &MockServer, did: &str, ops: Vec<(&str, serde_json::Value)>) {
    let entries: Vec<serde_json::Value> = ops
        .into_iter()
        .map(|(cid, op)| {
            serde_json::json!({
                "did": did, "cid": cid, "nullified": false,
                "createdAt": "2026-12-01T00:00:00.000Z", "operation": op,
            })
        })
        .collect();
    Mock::given(method("GET"))
        .and(path(format!("/{did}/log/audit")))
        .respond_with(ResponseTemplate::new(200).set_body_json(entries))
        .with_priority(1)
        .mount(plc)
        .await;
}

fn p256_key(seed: u8) -> String {
    happyview_plc::private_key_to_did_key(&[seed; 32]).unwrap()
}

/// A Cookie header value carrying `pairs`, each signed as the instance signs.
fn cookies(state: &AppState, pairs: &[(&'static str, String)]) -> String {
    let mut jar = SignedCookieJar::new(state.cookie_key.clone());
    for (name, value) in pairs {
        jar = jar.add(Cookie::new(*name, value.clone()));
    }
    let response = jar.into_response();
    response
        .headers()
        .get_all(header::SET_COOKIE)
        .iter()
        .map(|v| v.to_str().unwrap().split(';').next().unwrap().to_string())
        .collect::<Vec<_>>()
        .join("; ")
}

impl World {
    /// An intent in `state`, signed in as `did` when given.
    async fn intent(&self, state: &str, did: Option<&str>) -> String {
        let id = hex::encode(uuid::Uuid::new_v4().as_bytes());
        let now = chrono::Utc::now();
        crate::db::query(
            "INSERT INTO happyview_owner_key_intents (id, space_id, did, state, address, created_at, expires_at) VALUES (?, ?, ?, ?, 'unknown', ?, ?)",
        )
        .bind(&id)
        .bind(&self.space.id)
        .bind(did)
        .bind(state)
        .bind(now.to_rfc3339())
        .bind((now + chrono::Duration::minutes(10)).to_rfc3339())
        .execute(&self.state.db)
        .await
        .unwrap();
        id
    }

    /// The two cookies a creator signed in as `did` carries back to the page.
    async fn signed_in(&self, did: &str) -> (String, String) {
        let intent = self.intent(SIGNED_IN, Some(did)).await;
        let token = crate::auth::reauth::mint(&self.state, did, &action(&intent))
            .await
            .unwrap();
        let header = cookies(
            &self.state,
            &[(INTENT_COOKIE, intent.clone()), (REAUTH_COOKIE, token)],
        );
        (intent, header)
    }

    async fn call(
        &self,
        verb: &str,
        uri: &str,
        headers: &[(&str, &str)],
        body: serde_json::Value,
    ) -> (StatusCode, HeaderMap, String) {
        let mut req = Request::builder()
            .method(verb)
            .uri(uri)
            .header("content-type", "application/json");
        if !headers.iter().any(|(k, _)| *k == "host") {
            req = req.header("host", "hv.example");
        }
        for (k, v) in headers {
            req = req.header(*k, *v);
        }
        let resp = crate::server::router(self.state.clone())
            .oneshot(req.body(Body::from(body.to_string())).unwrap())
            .await
            .unwrap();
        let status = resp.status();
        let headers = resp.headers().clone();
        let bytes = axum::body::to_bytes(resp.into_body(), 1 << 20)
            .await
            .unwrap();
        (
            status,
            headers,
            String::from_utf8_lossy(&bytes).into_owned(),
        )
    }

    fn add_uri(&self) -> String {
        format!("/owner/spaces/{}/rotation-keys", self.space.id)
    }

    fn add_body(&self, key: &str) -> serde_json::Value {
        serde_json::json!({ "key": key, "confirmDid": self.space.did })
    }

    async fn add(&self, cookie: &str, body: serde_json::Value) -> (StatusCode, String) {
        let (status, _, text) = self
            .call(
                "POST",
                &self.add_uri(),
                &[("cookie", cookie), ("sec-fetch-site", "same-origin")],
                body,
            )
            .await;
        (status, text)
    }

    async fn tokens(&self) -> i64 {
        let (n,): (i64,) = crate::db::query_as("SELECT COUNT(*) FROM happyview_reauth_tokens")
            .fetch_one(&self.state.db)
            .await
            .unwrap();
        n
    }

    async fn updates(&self) -> Vec<serde_json::Value> {
        self.plc
            .received_requests()
            .await
            .unwrap()
            .into_iter()
            .filter(|r| r.method.as_str() == "POST")
            .map(|r| r.body_json::<serde_json::Value>().unwrap())
            .filter(|op| !op["prev"].is_null())
            .collect()
    }

    async fn intent_state(&self, id: &str) -> String {
        let (s,): (String,) =
            crate::db::query_as("SELECT state FROM happyview_owner_key_intents WHERE id = ?")
                .bind(id)
                .fetch_one(&self.state.db)
                .await
                .unwrap();
        s
    }
}

#[tokio::test]
async fn the_creator_adds_one_key_ranked_first() {
    let w = world().await;
    let (intent, cookie) = w.signed_in(CREATOR).await;
    let key = p256_key(9);

    // The check echoes the key and spends nothing.
    let mut check = w.add_body(&key);
    check["checkOnly"] = true.into();
    let (status, body) = w.add(&cookie, check).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let echoed: serde_json::Value = serde_json::from_str(&body).unwrap();
    assert_eq!(echoed["curve"], "P-256");
    assert!(echoed["fingerprint"].as_str().unwrap().len() >= 12);
    assert_eq!(w.tokens().await, 1);
    assert!(w.updates().await.is_empty());

    let (status, body) = w.add(&cookie, w.add_body(&key)).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let ops = w.updates().await;
    assert_eq!(ops.len(), 1);
    assert_eq!(ops[0]["rotationKeys"][0], key);
    assert_eq!(
        ops[0]["rotationKeys"][1], w.genesis["rotationKeys"][0],
        "this instance's key ranks second"
    );
    assert_eq!(w.tokens().await, 0, "the token is spent");
    assert_eq!(w.intent_state(&intent).await, USED);
    assert!(
        crate::spaces::identity::owner_key_claimed(&w.state, &w.space.did)
            .await
            .unwrap()
    );
    let (events,): (i64,) =
        crate::db::query_as("SELECT COUNT(*) FROM happyview_event_logs WHERE event_type = ?")
            .bind(EVENT_ADDED)
            .fetch_one(&w.state.db)
            .await
            .unwrap();
    assert_eq!(events, 1);

    // One add, ever: a second sign-in can't add another.
    let (_, cookie) = w.signed_in(CREATOR).await;
    let (status, _) = w.add(&cookie, w.add_body(&p256_key(10))).await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert_eq!(w.tokens().await, 1, "refused before spending");
}

#[tokio::test]
async fn refusals_before_the_last_step_spend_nothing() {
    let w = world().await;
    let key = p256_key(9);
    let (_, cookie) = w.signed_in(CREATOR).await;

    // Not the space's DID typed in.
    let mut wrong = w.add_body(&key);
    wrong["confirmDid"] = "did:plc:other".into();
    assert_eq!(w.add(&cookie, wrong).await.0, StatusCode::BAD_REQUEST);
    // Not a canonical key.
    for bad in ["did:key:abc", "did:web:x", &format!("{key}x")] {
        assert_eq!(
            w.add(&cookie, w.add_body(bad)).await.0,
            StatusCode::BAD_REQUEST,
            "{bad}"
        );
    }
    // Cross-site, or with a token header.
    let (status, _, _) = w
        .call(
            "POST",
            &w.add_uri(),
            &[("cookie", &cookie), ("sec-fetch-site", "cross-site")],
            w.add_body(&key),
        )
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    let (status, _, _) = w
        .call(
            "POST",
            &w.add_uri(),
            &[
                ("cookie", &cookie),
                ("sec-fetch-site", "same-origin"),
                ("authorization", "Bearer x"),
            ],
            w.add_body(&key),
        )
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    // Without the browser's own cookies.
    let (status, _, _) = w
        .call(
            "POST",
            &w.add_uri(),
            &[("sec-fetch-site", "same-origin")],
            w.add_body(&key),
        )
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert_eq!(w.tokens().await, 1);
    assert!(w.updates().await.is_empty());
}

#[tokio::test]
async fn only_the_creator_signed_in_through_the_page_can_add() {
    let w = world().await;
    let key = p256_key(9);
    // Someone else signed in.
    let (_, cookie) = w.signed_in(SOMEONE).await;
    assert_eq!(
        w.add(&cookie, w.add_body(&key)).await.0,
        StatusCode::FORBIDDEN
    );
    // An intent that never finished signing in.
    let intent = w.intent(STARTED, None).await;
    let token = crate::auth::reauth::mint(&w.state, CREATOR, &action(&intent))
        .await
        .unwrap();
    let cookie = cookies(&w.state, &[(INTENT_COOKIE, intent), (REAUTH_COOKIE, token)]);
    assert_eq!(
        w.add(&cookie, w.add_body(&key)).await.0,
        StatusCode::FORBIDDEN
    );
    // A token for another intent.
    let (_, first) = w.signed_in(CREATOR).await;
    let (second_intent, _) = w.signed_in(CREATOR).await;
    let token = first
        .split("; ")
        .find(|c| c.starts_with(REAUTH_COOKIE))
        .unwrap()
        .to_string();
    let intent_cookie = cookies(&w.state, &[(INTENT_COOKIE, second_intent)]);
    assert_eq!(
        w.add(&format!("{intent_cookie}; {token}"), w.add_body(&key))
            .await
            .0,
        StatusCode::FORBIDDEN
    );
    assert!(w.updates().await.is_empty());
}

#[tokio::test]
async fn a_key_already_above_ours_means_no_owner_add() {
    let w = world().await;
    let mut above = w.genesis.clone();
    above["prev"] = "bafyreigenesis".into();
    let mut keys = vec![serde_json::Value::String(p256_key(3))];
    keys.extend(above["rotationKeys"].as_array().unwrap().clone());
    above["rotationKeys"] = keys.into();
    log_is(
        &w.plc,
        &w.space.did,
        vec![
            ("bafyreigenesis", w.genesis.clone()),
            ("bafyreiabove", above),
        ],
    )
    .await;
    let (_, cookie) = w.signed_in(CREATOR).await;
    assert_eq!(
        w.add(&cookie, w.add_body(&p256_key(9))).await.0,
        StatusCode::CONFLICT
    );
    assert_eq!(w.tokens().await, 1);
}

#[tokio::test]
async fn owner_mode_is_off_unless_turned_on_and_servable() {
    let mut w = world().await;
    let (_, cookie) = w.signed_in(CREATOR).await;
    let key = p256_key(9);
    crate::admin::settings::put_setting(&w.state.db, SETTING, "off", w.state.db_backend)
        .await
        .unwrap();
    assert_eq!(
        w.add(&cookie, w.add_body(&key)).await.0,
        StatusCode::NOT_FOUND
    );
    crate::admin::settings::put_setting(&w.state.db, SETTING, "on", w.state.db_backend)
        .await
        .unwrap();
    w.state.config.public_url = "http://hv.example".into();
    assert!(!enabled(&w.state).await, "no __Host- cookies without https");
    w.state.config.public_url = "https://hv.example".into();
    w.state.config.base_path = Some("/hv".into());
    assert!(!enabled(&w.state).await, "a base path shares the origin");
    w.state.config.base_path = None;
    assert!(enabled(&w.state).await);

    // Another of the instance's domains is refused.
    let (status, _, _) = w
        .call(
            "POST",
            &w.add_uri(),
            &[
                ("cookie", &cookie),
                ("sec-fetch-site", "same-origin"),
                ("host", "other.example"),
            ],
            w.add_body(&key),
        )
        .await;
    assert_ne!(status, StatusCode::OK);
    assert!(w.updates().await.is_empty());
}

#[tokio::test]
async fn the_page_says_the_same_whatever_is_unavailable() {
    let w = world().await;
    let page = |space: String| {
        let w = &w;
        async move {
            w.call(
                "GET",
                &format!("/owner/space-identity?space={space}"),
                &[],
                serde_json::json!({}),
            )
            .await
        }
    };
    let (status, headers, body) = page(w.space.id.clone()).await;
    assert_eq!(status, StatusCode::OK);
    assert!(body.contains(&w.space.did));
    assert!(body.contains("id=\"start\""));
    let csp = headers[header::CONTENT_SECURITY_POLICY].to_str().unwrap();
    assert!(csp.contains("default-src 'none'"));
    assert!(csp.contains("frame-ancestors 'none'"));
    assert!(csp.contains("require-trusted-types-for 'script'"));
    assert!(csp.contains(&csp_hash(SCRIPT)));
    assert_eq!(headers[header::CACHE_CONTROL], "no-store");
    assert_eq!(headers[header::X_FRAME_OPTIONS], "DENY");
    assert_eq!(headers[header::REFERRER_POLICY], "no-referrer");

    let (s1, _, unknown) = page(uuid::Uuid::new_v4().to_string()).await;
    let (s2, _, malformed) = page("%3Cscript%3Ealert(1)%3C%2Fscript%3E".into()).await;
    assert_eq!((s1, s2), (StatusCode::NOT_FOUND, StatusCode::NOT_FOUND));
    assert_eq!(unknown, malformed);
    assert!(!malformed.contains("<script>alert"));
    crate::admin::settings::put_setting(&w.state.db, SETTING, "off", w.state.db_backend)
        .await
        .unwrap();
    let (_, _, off) = page(w.space.id.clone()).await;
    assert_eq!(off, unknown);
}

#[tokio::test]
async fn the_page_asks_for_the_key_once_signed_in() {
    let w = world().await;
    let (_, cookie) = w.signed_in(CREATOR).await;
    let (status, _, body) = w
        .call(
            "GET",
            &format!("/owner/space-identity?space={}", w.space.id),
            &[("cookie", &cookie)],
            serde_json::json!({}),
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    assert!(body.contains("id=\"add\""));
    assert!(body.contains("Only paste a key you created yourself"));
}

#[tokio::test]
async fn a_page_on_another_domain_goes_to_the_primary_one() {
    let w = world().await;
    w.state
        .domain_cache
        .insert(crate::domain::Domain {
            id: "other".into(),
            url: "https://other.example".into(),
            is_primary: false,
            created_at: now_rfc3339(),
            updated_at: now_rfc3339(),
        })
        .await;
    let (status, headers, _) = w
        .call(
            "GET",
            &format!("/owner/space-identity?space={}", w.space.id),
            &[("host", "other.example")],
            serde_json::json!({}),
        )
        .await;
    assert!(status.is_redirection());
    assert_eq!(
        headers[header::LOCATION].to_str().unwrap(),
        format!(
            "https://hv.example/owner/space-identity?space={}",
            w.space.id
        )
    );
}

#[tokio::test]
async fn start_is_from_the_page_and_capped() {
    let w = world().await;
    let uri = format!("/owner/spaces/{}/start", w.space.id);
    let body = serde_json::json!({ "handle": "creator.test" });
    let (status, _, _) = w
        .call(
            "POST",
            &uri,
            &[("sec-fetch-site", "cross-site")],
            body.clone(),
        )
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    let (status, _, _) = w
        .call(
            "POST",
            &uri,
            &[("origin", "https://evil.example")],
            body.clone(),
        )
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    let (status, _, _) = w
        .call(
            "POST",
            &format!("/owner/spaces/{}/start", uuid::Uuid::new_v4()),
            &[("sec-fetch-site", "same-origin")],
            body.clone(),
        )
        .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let (status, _, _) = w
        .call(
            "POST",
            &uri,
            &[("sec-fetch-site", "same-origin")],
            serde_json::json!({ "handle": " " }),
        )
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);

    // Five from one address in ten minutes, then try again later.
    for _ in 0..PER_ADDRESS {
        w.intent(STARTED, None).await;
    }
    let (status, _, _) = w
        .call("POST", &uri, &[("sec-fetch-site", "same-origin")], body)
        .await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
}

#[tokio::test]
async fn a_dashboard_sign_in_cant_be_used_to_start_one() {
    let w = world().await;
    let (status, _, _) = w
        .call(
            "GET",
            "/auth/login?handle=creator.test&reauth=true&reauth_for=own-key:abc&redirect_uri=/dashboard/",
            &[],
            serde_json::json!({}),
        )
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn the_callback_binds_the_sign_in_to_its_browser() {
    let w = world().await;
    let intent = w.intent(STARTED, None).await;
    let jar_with = |value: &str| {
        let mut headers = HeaderMap::new();
        headers.insert(
            header::COOKIE,
            cookies(&w.state, &[(INTENT_COOKIE, value.to_string())])
                .parse()
                .unwrap(),
        );
        SignedCookieJar::from_headers(&headers, w.state.cookie_key.clone())
    };

    // Another browser's cookie, or none.
    assert!(
        finish_sign_in(
            &w.state,
            jar_with("someone-else"),
            &action(&intent),
            CREATOR
        )
        .await
        .is_err()
    );
    assert_eq!(w.intent_state(&intent).await, STARTED);

    let resp = finish_sign_in(&w.state, jar_with(&intent), &action(&intent), CREATOR)
        .await
        .unwrap();
    assert!(resp.status().is_redirection());
    let set: Vec<String> = resp
        .headers()
        .get_all(header::SET_COOKIE)
        .iter()
        .map(|v| v.to_str().unwrap().to_string())
        .collect();
    let reauth = set.iter().find(|c| c.starts_with(REAUTH_COOKIE)).unwrap();
    assert!(reauth.contains("SameSite=Strict"));
    assert!(reauth.contains("HttpOnly"));
    assert!(reauth.contains("Secure"));
    assert!(reauth.contains("Path=/"));
    assert_eq!(resp.headers()[header::CACHE_CONTROL], "no-store");
    assert_eq!(w.intent_state(&intent).await, SIGNED_IN);

    // Only once.
    assert!(
        finish_sign_in(&w.state, jar_with(&intent), &action(&intent), CREATOR)
            .await
            .is_err()
    );
    assert!(
        check_binding(&w.state, &jar_with(&intent), &action(&intent))
            .await
            .is_err(),
        "checked before the code is exchanged, too"
    );

    // Someone other than the creator gets no token.
    let other = w.intent(STARTED, None).await;
    let resp = finish_sign_in(&w.state, jar_with(&other), &action(&other), SOMEONE).await;
    assert!(resp.is_err());
    assert_eq!(w.intent_state(&other).await, STARTED);
}

#[tokio::test]
async fn a_cross_site_request_with_only_an_owner_cookie_is_refused() {
    let w = world().await;
    let (_, cookie) = w.signed_in(CREATOR).await;
    let (status, _, _) = w
        .call(
            "POST",
            &w.add_uri(),
            &[
                ("cookie", &cookie),
                ("origin", "https://evil.example"),
                ("sec-fetch-site", "cross-site"),
            ],
            w.add_body(&p256_key(9)),
        )
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
}

#[test]
fn only_canonical_keys_are_taken() {
    let p256 = p256_key(9);
    assert_eq!(canonical_key(&p256).unwrap().0, "P-256");
    let k256 = {
        let secret = k256::SecretKey::from_slice(&[9u8; 32]).unwrap();
        let point = secret.public_key().to_sec1_bytes();
        let point = k256::PublicKey::from_sec1_bytes(&point).unwrap();
        use k256::elliptic_curve::sec1::ToSec1Point;
        let mut bytes = vec![0xe7, 0x01];
        bytes.extend_from_slice(point.to_sec1_point(true).as_bytes());
        format!(
            "did:key:{}",
            multibase::encode(multibase::Base::Base58Btc, &bytes)
        )
    };
    assert_eq!(canonical_key(&k256).unwrap().0, "secp256k1");

    // An uncompressed point, another codec, another base, and no prefix.
    let (_, bytes) = multibase::decode(p256.trim_start_matches("did:key:")).unwrap();
    let point = p256::PublicKey::from_sec1_bytes(&bytes[2..]).unwrap();
    use p256::elliptic_curve::sec1::ToSec1Point;
    let mut long = vec![0x80, 0x24];
    long.extend_from_slice(point.to_sec1_point(false).as_bytes());
    let mut ed = vec![0xed, 0x01];
    ed.extend_from_slice(&[1u8; 32]);
    let mut off_curve = vec![0x80, 0x24, 0x02];
    off_curve.extend_from_slice(&[0xffu8; 32]);
    for bad in [
        format!(
            "did:key:{}",
            multibase::encode(multibase::Base::Base58Btc, &long)
        ),
        format!(
            "did:key:{}",
            multibase::encode(multibase::Base::Base58Btc, &ed)
        ),
        format!(
            "did:key:{}",
            multibase::encode(multibase::Base::Base32Lower, &bytes)
        ),
        format!(
            "did:key:{}",
            multibase::encode(multibase::Base::Base58Btc, &off_curve)
        ),
        p256.trim_start_matches("did:key:").to_string(),
    ] {
        assert!(canonical_key(&bad).is_err(), "{bad}");
    }
}

/// A directory that refuses the operation doesn't spend the creator's one
/// add.
#[tokio::test]
async fn a_refused_operation_leaves_the_add_unspent() {
    let w = world().await;
    Mock::given(method("POST"))
        .respond_with(
            ResponseTemplate::new(400).set_body_json(serde_json::json!({ "message": "refused" })),
        )
        .with_priority(1)
        .up_to_n_times(1)
        .mount(&w.plc)
        .await;
    let (_, cookie) = w.signed_in(CREATOR).await;
    let (status, _) = w.add(&cookie, w.add_body(&p256_key(9))).await;
    assert!(!status.is_success());
    assert!(
        !crate::spaces::identity::owner_key_claimed(&w.state, &w.space.did)
            .await
            .unwrap()
    );
    // A fresh sign-in can try again.
    let (_, cookie) = w.signed_in(CREATOR).await;
    let (status, body) = w.add(&cookie, w.add_body(&p256_key(9))).await;
    assert_eq!(status, StatusCode::OK, "{body}");
}

/// Two adds at once from two sign-ins: one lands.
#[tokio::test]
async fn concurrent_adds_land_once() {
    let w = world().await;
    let (_, first) = w.signed_in(CREATOR).await;
    let (_, second) = w.signed_in(CREATOR).await;
    let (a, b) = tokio::join!(
        w.add(&first, w.add_body(&p256_key(9))),
        w.add(&second, w.add_body(&p256_key(10)))
    );
    let landed = [a.0, b.0].iter().filter(|s| s.is_success()).count();
    assert_eq!(landed, 1, "{a:?} {b:?}");
    assert_eq!(w.updates().await.len(), 1);
}

#[tokio::test]
async fn one_space_can_start_only_so_many_sign_ins() {
    let w = world().await;
    let now = chrono::Utc::now();
    for n in 0..PER_SPACE {
        crate::db::query(
            "INSERT INTO happyview_owner_key_intents (id, space_id, did, state, address, created_at, expires_at) VALUES (?, ?, NULL, 'started', ?, ?, ?)",
        )
        .bind(format!("intent{n}"))
        .bind(&w.space.id)
        .bind(format!("address{n}"))
        .bind(now.to_rfc3339())
        .bind((now + chrono::Duration::minutes(10)).to_rfc3339())
        .execute(&w.state.db)
        .await
        .unwrap();
    }
    let (status, _, _) = w
        .call(
            "POST",
            &format!("/owner/spaces/{}/start", w.space.id),
            &[("sec-fetch-site", "same-origin")],
            serde_json::json!({ "handle": "creator.test" }),
        )
        .await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
}

#[tokio::test]
async fn the_host_is_read_from_the_header_or_the_uri() {
    let w = world().await;
    let uri = |u: &str| u.parse::<axum::http::Uri>().unwrap();
    let mut headers = HeaderMap::new();
    assert!(on_primary(
        &w.state,
        &headers,
        &uri("https://hv.example/owner/x")
    ));
    assert!(!on_primary(
        &w.state,
        &headers,
        &uri("https://other.example/owner/x")
    ));
    assert!(
        on_primary(&w.state, &headers, &uri("/owner/x")),
        "no host named"
    );
    headers.insert(header::HOST, "other.example".parse().unwrap());
    assert!(!on_primary(&w.state, &headers, &uri("/owner/x")));
}

#[tokio::test]
async fn key_checks_are_limited_per_sign_in() {
    let w = world().await;
    let (_, cookie) = w.signed_in(CREATOR).await;
    let mut check = w.add_body(&p256_key(9));
    check["checkOnly"] = true.into();
    for _ in 0..CHECKS_PER_SIGN_IN {
        assert_eq!(w.add(&cookie, check.clone()).await.0, StatusCode::OK);
    }
    assert_eq!(
        w.add(&cookie, check).await.0,
        StatusCode::SERVICE_UNAVAILABLE
    );
    // The add itself still goes through.
    let (status, body) = w.add(&cookie, w.add_body(&p256_key(9))).await;
    assert_eq!(status, StatusCode::OK, "{body}");
}
