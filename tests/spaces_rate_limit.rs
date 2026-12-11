//! The space routes spend a rate-limit budget per caller: a registered API
//! client its client's, a signed-in user or a service its own, and anyone
//! else the address it calls from.

mod common;

use axum::body::Body;
use axum::extract::ConnectInfo;
use axum::http::{Request, StatusCode};
use serde_json::json;
use serial_test::serial;
use std::net::SocketAddr;
use tower::ServiceExt;

use common::app::TestApp;

const SPACE: &str = "at:space/did:plc:ratelimited/com.example.t/k";

/// An instance whose default budget is one call, refilled too slowly to
/// matter here.
async fn app_with_budget_of_one() -> TestApp {
    let mut app = TestApp::new_with_encryption().await;
    app.state.config.default_rate_limit_capacity = 1;
    app.state.config.default_rate_limit_refill_rate = 0.000_1;
    app.state.config.trusted_proxies = vec!["10.0.0.0/8".parse().unwrap()];
    app.rebuild_router();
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
            .is_success()
    );
    app
}

fn get_space(from: &str, forwarded_for: Option<&str>) -> Request<Body> {
    let peer: SocketAddr = format!("{from}:4000").parse().unwrap();
    let mut req = Request::builder()
        .uri(format!(
            "/xrpc/com.atproto.space.getSpace?space={}",
            urlencoding::encode(SPACE)
        ))
        .extension(ConnectInfo(peer));
    if let Some(ff) = forwarded_for {
        req = req.header("x-forwarded-for", ff);
    }
    req.body(Body::empty()).unwrap()
}

async fn status(app: &TestApp, req: Request<Body>) -> StatusCode {
    app.router.clone().oneshot(req).await.unwrap().status()
}

/// Anonymous callers from two addresses have budgets of their own, and each
/// is refused once its budget is spent.
#[tokio::test]
#[serial]
async fn anonymous_callers_spend_a_budget_per_address() {
    common::require_db!();
    let app = app_with_budget_of_one().await;

    let first = app
        .router
        .clone()
        .oneshot(get_space("203.0.113.1", None))
        .await
        .unwrap();
    assert_ne!(first.status(), StatusCode::TOO_MANY_REQUESTS);
    assert!(first.headers().contains_key("ratelimit-limit"));
    assert_eq!(
        status(&app, get_space("203.0.113.1", None)).await,
        StatusCode::TOO_MANY_REQUESTS
    );

    assert_ne!(
        status(&app, get_space("203.0.113.2", None)).await,
        StatusCode::TOO_MANY_REQUESTS
    );
    assert_eq!(
        status(&app, get_space("203.0.113.2", None)).await,
        StatusCode::TOO_MANY_REQUESTS
    );
}

/// Behind a trusted proxy the forwarded address is the caller's; from
/// anywhere else `X-Forwarded-For` is ignored.
#[tokio::test]
#[serial]
async fn a_trusted_proxy_names_the_caller() {
    common::require_db!();
    let app = app_with_budget_of_one().await;

    for client in ["198.51.100.1", "198.51.100.2"] {
        assert_ne!(
            status(&app, get_space("10.0.0.5", Some(client))).await,
            StatusCode::TOO_MANY_REQUESTS,
            "{client}"
        );
        assert_eq!(
            status(&app, get_space("10.0.0.5", Some(client))).await,
            StatusCode::TOO_MANY_REQUESTS,
            "{client}"
        );
    }

    // An untrusted peer can't pick a fresh address for each call.
    assert_ne!(
        status(&app, get_space("203.0.113.9", Some("198.51.100.3"))).await,
        StatusCode::TOO_MANY_REQUESTS
    );
    assert_eq!(
        status(&app, get_space("203.0.113.9", Some("198.51.100.4"))).await,
        StatusCode::TOO_MANY_REQUESTS
    );
}

/// A caller with service auth from a DID of its own making is limited too.
#[tokio::test]
#[serial]
async fn a_service_auth_caller_spends_its_own_budget() {
    common::require_db!();
    let mut app = app_with_budget_of_one().await;
    let plc_store = common::plc::setup_mock_plc(&app.mock_server).await;
    let instance_did = app.setup_did_web().await;
    let method = "com.atproto.space.notifyRepoUpdate";
    let call = |auth: String| {
        Request::builder()
            .method("POST")
            .uri(format!("/xrpc/{method}"))
            .header("authorization", auth)
            .header("host", "127.0.0.1:0")
            .header("content-type", "application/json")
            .extension(ConnectInfo(
                "203.0.113.7:4000".parse::<SocketAddr>().unwrap(),
            ))
            .body(Body::from(json!({ "space": SPACE }).to_string()))
            .unwrap()
    };
    let auth = app
        .service_auth_jwt_for(
            &plc_store,
            "did:plc:selfmade",
            &instance_did,
            "",
            Some(method),
        )
        .await;
    assert_ne!(
        status(&app, call(auth)).await,
        StatusCode::TOO_MANY_REQUESTS
    );
    let auth = app
        .service_auth_jwt_for(
            &plc_store,
            "did:plc:selfmade",
            &instance_did,
            "",
            Some(method),
        )
        .await;
    assert_eq!(
        status(&app, call(auth)).await,
        StatusCode::TOO_MANY_REQUESTS
    );
    // Being new, its first call also spent the address's budget.
    assert_eq!(
        status(&app, get_space("203.0.113.7", None)).await,
        StatusCode::TOO_MANY_REQUESTS
    );
}

/// A signed-in caller through a registered API client spends the client's
/// budget, not the address's.
#[tokio::test]
#[serial]
async fn an_api_client_spends_its_clients_budget() {
    common::require_db!();
    let app = app_with_budget_of_one().await;
    let (client_key, client_secret, _id) = app.create_api_client("confidential", None).await;
    {
        use sha2::{Digest, Sha256};
        app.state.rate_limiter.register_client_identity(
            client_key.clone(),
            happyview::rate_limit::ClientIdentity {
                secrets: vec![happyview::rate_limit::SecretHash {
                    id: "s".into(),
                    hash: hex::encode(Sha256::digest(client_secret.as_bytes())),
                }],
                client_uri: "https://test.example.com".into(),
            },
        );
    }
    app.state.rate_limiter.register_client_limit(
        client_key.clone(),
        Some(2),
        Some(0.000_1),
        happyview::rate_limit::BudgetScope::Client,
        1,
        0.000_1,
    );
    let (name, value) = app.admin_cookie();
    let call = || {
        Request::builder()
            .uri(format!(
                "/xrpc/com.atproto.space.getSpace?space={}",
                urlencoding::encode(SPACE)
            ))
            .header(name.clone(), value.clone())
            .header("x-client-key", &client_key)
            .header("x-client-secret", &client_secret)
            .extension(ConnectInfo(
                "203.0.113.8:4000".parse::<SocketAddr>().unwrap(),
            ))
            .body(Body::empty())
            .unwrap()
    };
    // The client's own budget is two, not the instance's one.
    assert_ne!(status(&app, call()).await, StatusCode::TOO_MANY_REQUESTS);
    assert_ne!(status(&app, call()).await, StatusCode::TOO_MANY_REQUESTS);
    assert_eq!(status(&app, call()).await, StatusCode::TOO_MANY_REQUESTS);
    // The address it called from has spent nothing.
    assert_ne!(
        status(&app, get_space("203.0.113.8", None)).await,
        StatusCode::TOO_MANY_REQUESTS
    );
}

/// The credential exchange charges its own budget once, not twice.
#[tokio::test]
#[serial]
async fn the_credential_exchange_is_charged_once() {
    common::require_db!();
    let app = app_with_budget_of_one().await;
    app.state.rate_limiter.register_client_limit(
        "anonymous".into(),
        Some(1),
        Some(0.000_1),
        happyview::rate_limit::BudgetScope::Client,
        100,
        2.0,
    );
    let req = Request::builder()
        .method("POST")
        .uri("/xrpc/com.atproto.space.authorizeSpaceSync")
        .header("content-type", "application/json")
        .extension(ConnectInfo(
            "203.0.113.10:4000".parse::<SocketAddr>().unwrap(),
        ))
        .body(Body::from(json!({ "space": SPACE }).to_string()))
        .unwrap();
    assert_ne!(status(&app, req).await, StatusCode::TOO_MANY_REQUESTS);
}

/// IPv6 callers in one /64 share a budget.
#[tokio::test]
#[serial]
async fn ipv6_callers_in_one_64_share_a_budget() {
    common::require_db!();
    let app = app_with_budget_of_one().await;
    let at = |addr: &str| {
        Request::builder()
            .uri(format!(
                "/xrpc/com.atproto.space.getSpace?space={}",
                urlencoding::encode(SPACE)
            ))
            .extension(ConnectInfo(
                format!("[{addr}]:4000").parse::<SocketAddr>().unwrap(),
            ))
            .body(Body::empty())
            .unwrap()
    };
    assert_ne!(
        status(&app, at("2001:db8:1:2::1")).await,
        StatusCode::TOO_MANY_REQUESTS
    );
    assert_eq!(
        status(&app, at("2001:db8:1:2::ffff")).await,
        StatusCode::TOO_MANY_REQUESTS
    );
    assert_ne!(
        status(&app, at("2001:db8:1:3::1")).await,
        StatusCode::TOO_MANY_REQUESTS
    );
}

/// A request whose authorization doesn't verify spends its address's budget
/// before it is refused.
#[tokio::test]
#[serial]
async fn a_failed_authorization_spends_the_address_budget() {
    common::require_db!();
    let app = app_with_budget_of_one().await;
    let bogus = || {
        Request::builder()
            .uri(format!(
                "/xrpc/com.atproto.space.getSpace?space={}",
                urlencoding::encode(SPACE)
            ))
            .header("authorization", "Bearer not.a.token")
            .extension(ConnectInfo(
                "203.0.113.20:4000".parse::<SocketAddr>().unwrap(),
            ))
            .body(Body::empty())
            .unwrap()
    };
    let first = status(&app, bogus()).await;
    assert_ne!(first, StatusCode::TOO_MANY_REQUESTS);
    assert!(first.is_client_error(), "{first}");
    assert_eq!(status(&app, bogus()).await, StatusCode::TOO_MANY_REQUESTS);
}

/// A signed-in caller with no client key spends a budget of its own.
#[tokio::test]
#[serial]
async fn a_signed_in_caller_without_a_client_key_spends_its_own_budget() {
    common::require_db!();
    let app = app_with_budget_of_one().await;
    let (name, value) =
        common::auth::admin_cookie_header("did:plc:ratelimiteduser", &app.state.cookie_key);
    let call = || {
        Request::builder()
            .uri(format!(
                "/xrpc/com.atproto.space.getSpace?space={}",
                urlencoding::encode(SPACE)
            ))
            .header(name.clone(), value.clone())
            .extension(ConnectInfo(
                "203.0.113.21:4000".parse::<SocketAddr>().unwrap(),
            ))
            .body(Body::empty())
            .unwrap()
    };
    assert_ne!(status(&app, call()).await, StatusCode::TOO_MANY_REQUESTS);
    assert_eq!(status(&app, call()).await, StatusCode::TOO_MANY_REQUESTS);
    // The address it called from has spent nothing.
    assert_ne!(
        status(&app, get_space("203.0.113.21", None)).await,
        StatusCode::TOO_MANY_REQUESTS
    );
}

/// An unauthenticated call from a proven API client spends the client's
/// budget, not its address's.
#[tokio::test]
#[serial]
async fn an_anonymous_call_from_a_proven_client_spends_the_clients_budget() {
    common::require_db!();
    let app = app_with_budget_of_one().await;
    let (client_key, client_secret, _id) = app.create_api_client("confidential", None).await;
    {
        use sha2::{Digest, Sha256};
        app.state.rate_limiter.register_client_identity(
            client_key.clone(),
            happyview::rate_limit::ClientIdentity {
                secrets: vec![happyview::rate_limit::SecretHash {
                    id: "s".into(),
                    hash: hex::encode(Sha256::digest(client_secret.as_bytes())),
                }],
                client_uri: "https://test.example.com".into(),
            },
        );
    }
    app.state.rate_limiter.register_client_limit(
        client_key.clone(),
        Some(2),
        Some(0.000_1),
        happyview::rate_limit::BudgetScope::Client,
        1,
        0.000_1,
    );
    let call = || {
        Request::builder()
            .uri(format!(
                "/xrpc/com.atproto.space.getSpace?space={}",
                urlencoding::encode(SPACE)
            ))
            .header("x-client-key", &client_key)
            .header("x-client-secret", &client_secret)
            .extension(ConnectInfo(
                "203.0.113.22:4000".parse::<SocketAddr>().unwrap(),
            ))
            .body(Body::empty())
            .unwrap()
    };
    assert_ne!(status(&app, call()).await, StatusCode::TOO_MANY_REQUESTS);
    assert_ne!(status(&app, call()).await, StatusCode::TOO_MANY_REQUESTS);
    assert_eq!(status(&app, call()).await, StatusCode::TOO_MANY_REQUESTS);
    assert_ne!(
        status(&app, get_space("203.0.113.22", None)).await,
        StatusCode::TOO_MANY_REQUESTS
    );
}

/// A service DID not seen lately also spends its address's budget; one seen
/// lately spends only its own.
#[tokio::test]
#[serial]
async fn a_new_service_did_spends_its_address_budget() {
    common::require_db!();
    let mut app = app_with_budget_of_one().await;
    app.state.config.default_rate_limit_capacity = 2;
    app.rebuild_router();
    let plc_store = common::plc::setup_mock_plc(&app.mock_server).await;
    let instance_did = app.setup_did_web().await;
    let method = "com.atproto.space.notifyRepoUpdate";
    let call = |auth: String| {
        Request::builder()
            .method("POST")
            .uri(format!("/xrpc/{method}"))
            .header("authorization", auth)
            .header("host", "127.0.0.1:0")
            .header("content-type", "application/json")
            .extension(ConnectInfo(
                "203.0.113.30:4000".parse::<SocketAddr>().unwrap(),
            ))
            .body(Body::from(json!({ "space": SPACE }).to_string()))
            .unwrap()
    };
    let as_did = |did: &'static str| {
        let app = &app;
        let plc_store = &plc_store;
        let instance_did = instance_did.clone();
        async move {
            app.service_auth_jwt_for(plc_store, did, &instance_did, "", Some(method))
                .await
        }
    };
    // A new DID: its own budget and the address's.
    assert_ne!(
        status(&app, call(as_did("did:plc:minted-a").await)).await,
        StatusCode::TOO_MANY_REQUESTS
    );
    // Seen: only its own.
    assert_ne!(
        status(&app, call(as_did("did:plc:minted-a").await)).await,
        StatusCode::TOO_MANY_REQUESTS
    );
    // Another new DID spends the address's second call.
    assert_ne!(
        status(&app, call(as_did("did:plc:minted-b").await)).await,
        StatusCode::TOO_MANY_REQUESTS
    );
    // A third new DID finds the address's budget spent.
    assert_eq!(
        status(&app, call(as_did("did:plc:minted-c").await)).await,
        StatusCode::TOO_MANY_REQUESTS
    );
}

/// With the shipped defaults (DEFAULT_RATE_LIMIT_CAPACITY 100, refilling 2 a
/// second), an ordinary session's flow fits its budget: creating a space,
/// writing to it and reading it back.
#[tokio::test]
#[serial]
async fn an_ordinary_flow_fits_the_default_budget() {
    common::require_db!();
    let mut app = TestApp::new_with_encryption().await;
    app.state.config.default_rate_limit_capacity = 100;
    app.state.config.default_rate_limit_refill_rate = 2.0;
    app.rebuild_router();
    let (name, value) = app.admin_cookie();
    let enable = Request::builder()
        .method("PUT")
        .uri("/admin/settings/feature.spaces_enabled")
        .header(name, value)
        .header("content-type", "application/json")
        .body(Body::from(json!({ "value": "true" }).to_string()))
        .unwrap();
    assert!(
        app.router
            .clone()
            .oneshot(enable)
            .await
            .unwrap()
            .status()
            .is_success()
    );

    let user = "did:plc:ordinaryflow";
    let (name, value) = common::auth::admin_cookie_header(user, &app.state.cookie_key);
    let post = |nsid: &str, body: serde_json::Value| {
        Request::builder()
            .method("POST")
            .uri(format!("/xrpc/{nsid}"))
            .header(name.clone(), value.clone())
            .header("content-type", "application/json")
            .extension(ConnectInfo(
                "203.0.113.40:4000".parse::<SocketAddr>().unwrap(),
            ))
            .body(Body::from(body.to_string()))
            .unwrap()
    };
    let created = app
        .router
        .clone()
        .oneshot(post(
            "com.atproto.space.createSpace",
            json!({
                "spaceType": "com.example.ordinary",
                "skey": "flow",
                "policy": { "$type": "com.atproto.memberspace.policy" },
            }),
        ))
        .await
        .unwrap();
    assert!(created.status().is_success(), "{}", created.status());
    let body: serde_json::Value = serde_json::from_slice(
        &http_body_util::BodyExt::collect(created.into_body())
            .await
            .unwrap()
            .to_bytes(),
    )
    .unwrap();
    let space = body["uri"].as_str().unwrap().to_string();

    for i in 0..50 {
        let status = status(
            &app,
            post(
                "com.atproto.space.createRecord",
                json!({
                    "space": space,
                    "collection": "com.example.note",
                    "record": { "$type": "com.example.note", "text": format!("note {i}") },
                }),
            ),
        )
        .await;
        assert!(status.is_success(), "write {i}: {status}");
    }
    let read = Request::builder()
        .uri(format!(
            "/xrpc/com.atproto.space.listRecords?space={}&repo={user}&collection=com.example.note",
            urlencoding::encode(&space)
        ))
        .header(name.clone(), value.clone())
        .extension(ConnectInfo(
            "203.0.113.40:4000".parse::<SocketAddr>().unwrap(),
        ))
        .body(Body::empty())
        .unwrap();
    assert_eq!(status(&app, read).await, StatusCode::OK);
}

/// Everything logged at warn or above while the guard lives.
#[derive(Clone, Default)]
struct Logs(std::sync::Arc<std::sync::Mutex<Vec<u8>>>);

impl std::io::Write for Logs {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(buf);
        Ok(buf.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

impl<'a> tracing_subscriber::fmt::MakeWriter<'a> for Logs {
    type Writer = Logs;
    fn make_writer(&'a self) -> Logs {
        self.clone()
    }
}

/// A refused space call is logged by route and kind of budget, and never by
/// the address it came from.
#[tokio::test]
#[serial]
async fn a_refused_space_call_is_logged_by_route_and_budget_kind() {
    common::require_db!();
    let app = app_with_budget_of_one().await;
    let logs = Logs::default();
    let _guard = tracing::subscriber::set_default(
        tracing_subscriber::fmt()
            .with_writer(logs.clone())
            .with_ansi(false)
            .with_max_level(tracing::Level::WARN)
            .finish(),
    );

    assert_ne!(
        status(&app, get_space("203.0.113.50", None)).await,
        StatusCode::TOO_MANY_REQUESTS
    );
    assert_eq!(
        status(&app, get_space("203.0.113.50", None)).await,
        StatusCode::TOO_MANY_REQUESTS
    );

    let text = String::from_utf8_lossy(&logs.0.lock().unwrap()).into_owned();
    let line = text
        .lines()
        .find(|l| l.contains("rate limit reached"))
        .unwrap_or_else(|| panic!("no refusal logged:\n{text}"));
    assert!(line.contains("WARN"), "{line}");
    assert!(
        line.contains("route=\"com.atproto.space.getSpace\""),
        "{line}"
    );
    assert!(line.contains("budget=\"ip\""), "{line}");
    assert!(!line.contains("203.0.113.50"), "{line}");
}
