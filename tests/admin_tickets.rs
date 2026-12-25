//! Management tickets on the admin API: a trusted issuer's ticket naming a
//! user, presented with a proof for the request, authenticates that user with
//! their own permissions, and nothing else. A v2 ticket carries a role
//! instead, and its holder gets that role's fixed permissions without being a
//! user here.

mod common;

use axum::body::Body;
use axum::http::{Request, StatusCode};
use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use common::app::TestApp;
use p256::ecdsa::{Signature, SigningKey, signature::Signer};
use rand::Rng;
use serde_json::{Value, json};
use serial_test::serial;
use sha2::{Digest, Sha256};
use tower::ServiceExt;

const ISS: &str = "https://issuer.example";
const AUD: &str = "hpy:instance:test";
const ORIGIN: &str = "http://127.0.0.1:0";

fn new_key() -> SigningKey {
    let mut bytes = [0u8; 32];
    rand::rng().fill_bytes(&mut bytes);
    SigningKey::from_slice(&bytes).unwrap()
}

fn public_jwk(key: &SigningKey) -> Value {
    let point = key.verifying_key().to_sec1_point(false);
    json!({
        "kty": "EC",
        "crv": "P-256",
        "x": URL_SAFE_NO_PAD.encode(point.x().unwrap()),
        "y": URL_SAFE_NO_PAD.encode(point.y().unwrap()),
    })
}

fn thumbprint(key: &SigningKey) -> String {
    let jwk = public_jwk(key);
    let canonical = format!(
        r#"{{"crv":"P-256","kty":"EC","x":"{}","y":"{}"}}"#,
        jwk["x"].as_str().unwrap(),
        jwk["y"].as_str().unwrap()
    );
    URL_SAFE_NO_PAD.encode(Sha256::digest(canonical.as_bytes()))
}

fn sign(key: &SigningKey, header: &Value, claims: &Value) -> String {
    let h = URL_SAFE_NO_PAD.encode(serde_json::to_vec(header).unwrap());
    let c = URL_SAFE_NO_PAD.encode(serde_json::to_vec(claims).unwrap());
    let input = format!("{h}.{c}");
    let sig: Signature = key.sign(input.as_bytes());
    format!("{input}.{}", URL_SAFE_NO_PAD.encode(sig.to_bytes()))
}

fn b64_sha256(bytes: &[u8]) -> String {
    URL_SAFE_NO_PAD.encode(Sha256::digest(bytes))
}

fn now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs()
}

struct Issuer {
    key: SigningKey,
    caller: SigningKey,
}

impl Issuer {
    fn new() -> Self {
        Issuer {
            key: new_key(),
            caller: new_key(),
        }
    }

    fn trust(&self) -> happyview::auth::ticket::TicketTrust {
        let mut jwk = public_jwk(&self.key);
        jwk["kid"] = json!("k1");
        let jwks = json!({ "keys": [jwk] }).to_string();
        happyview::auth::ticket::TicketTrust::parse(Some(ISS), Some(AUD), Some(&jwks))
            .unwrap()
            .unwrap()
    }

    fn ticket(&self, did: &str) -> String {
        self.ticket_and_jti(did).0
    }

    /// A ticket for `did`, and its `jti`.
    fn ticket_and_jti(&self, did: &str) -> (String, String) {
        self.ticket_with_claims(did, json!({}))
    }

    /// A v2 ticket for `did` carrying `role`.
    fn role_ticket(&self, did: &str, role: &str) -> String {
        self.ticket_with_claims(did, json!({ "v": 2, "role": role }))
            .0
    }

    /// A v1 ticket for `did` with `extra` claims set over its own, and its
    /// `jti`.
    fn ticket_with_claims(&self, did: &str, extra: Value) -> (String, String) {
        let iat = now();
        let jti = uuid::Uuid::new_v4().to_string();
        let mut claims = json!({
            "iss": ISS, "sub": did, "aud": AUD,
            "cnf": { "jkt": thumbprint(&self.caller) },
            "iat": iat, "exp": iat + 60,
            "jti": jti, "v": 1,
        });
        for (k, v) in extra.as_object().unwrap() {
            claims[k] = v.clone();
        }
        let ticket = sign(
            &self.key,
            &json!({ "alg": "ES256", "typ": "hv-ticket+jwt", "kid": "k1" }),
            &claims,
        );
        (ticket, jti)
    }

    /// A request to `path` with a ticket for `did`, its proof claiming
    /// `proof_body` as the body while the request sends `body`.
    fn request(
        &self,
        did: &str,
        method: &str,
        path: &str,
        body: &[u8],
        proof_body: &[u8],
        origin: &str,
    ) -> axum::http::request::Builder {
        let ticket = self.ticket(did);
        self.request_with(&ticket, method, path, body, proof_body, origin)
    }

    /// As [`Issuer::request`], with a ticket already issued.
    fn request_with(
        &self,
        ticket: &str,
        method: &str,
        path: &str,
        body: &[u8],
        proof_body: &[u8],
        origin: &str,
    ) -> axum::http::request::Builder {
        let has_body = !body.is_empty();
        let mut claims = json!({
            "htm": method,
            "htu": format!("{origin}{path}"),
            "hq": b64_sha256(b""),
            "bh": b64_sha256(proof_body),
            "ath": b64_sha256(ticket.as_bytes()),
            "iat": now(),
            "jti": uuid::Uuid::new_v4().to_string(),
        });
        if has_body {
            claims["ct"] = json!("application/json");
        }
        let proof = sign(
            &self.caller,
            &json!({ "alg": "ES256", "typ": "hv-ticket-proof+jwt", "jwk": public_jwk(&self.caller) }),
            &claims,
        );
        let mut builder = Request::builder()
            .method(method)
            .uri(path)
            .header("host", "127.0.0.1")
            .header("authorization", format!("HV-Ticket {ticket}"))
            .header("hv-ticket-proof", proof);
        if has_body {
            builder = builder.header("content-type", "application/json");
        }
        builder
    }
}

async fn app_trusting(issuer: &Issuer) -> TestApp {
    let mut app = TestApp::new().await;
    app.state.config.management_tickets = Some(issuer.trust());
    app.rebuild_router();
    app
}

async fn send(app: &TestApp, req: Request<Body>) -> StatusCode {
    app.unmarked_router().oneshot(req).await.unwrap().status()
}

async fn user_count(app: &TestApp) -> i64 {
    let (n,): (i64,) = sqlx::query_as("SELECT COUNT(*) FROM happyview_users")
        .fetch_one(&app.state.db)
        .await
        .unwrap();
    n
}

#[tokio::test]
#[serial]
async fn a_ticket_authenticates_its_user() {
    let issuer = Issuer::new();
    let app = app_trusting(&issuer).await;
    let req = issuer
        .request(&app.admin_did, "GET", "/admin/stats", b"", b"", ORIGIN)
        .body(Body::empty())
        .unwrap();
    assert_eq!(send(&app, req).await, StatusCode::OK);
}

#[tokio::test]
#[serial]
async fn the_proof_covers_the_body() {
    let issuer = Issuer::new();
    let app = app_trusting(&issuer).await;
    let body = serde_json::to_vec(&json!({ "value": "x" })).unwrap();

    let req = issuer
        .request(
            &app.admin_did,
            "PUT",
            "/admin/settings/app_name",
            &body,
            &body,
            ORIGIN,
        )
        .body(Body::from(body.clone()))
        .unwrap();
    assert!(send(&app, req).await.is_success());

    let other = serde_json::to_vec(&json!({ "value": "y" })).unwrap();
    let req = issuer
        .request(
            &app.admin_did,
            "PUT",
            "/admin/settings/app_name",
            &other,
            &body,
            ORIGIN,
        )
        .body(Body::from(other))
        .unwrap();
    assert_eq!(send(&app, req).await, StatusCode::UNAUTHORIZED);
}

#[tokio::test]
#[serial]
async fn a_ticket_for_another_origin_is_refused() {
    let issuer = Issuer::new();
    let app = app_trusting(&issuer).await;
    let req = issuer
        .request(
            &app.admin_did,
            "GET",
            "/admin/stats",
            b"",
            b"",
            "https://elsewhere.example",
        )
        .body(Body::empty())
        .unwrap();
    assert_eq!(send(&app, req).await, StatusCode::UNAUTHORIZED);
}

#[tokio::test]
#[serial]
async fn a_ticket_with_a_cookie_is_refused() {
    let issuer = Issuer::new();
    let app = app_trusting(&issuer).await;
    let cookie = app.admin_cookie();
    let req = issuer
        .request(&app.admin_did, "GET", "/admin/stats", b"", b"", ORIGIN)
        .header(cookie.0, cookie.1)
        .body(Body::empty())
        .unwrap();
    assert_eq!(send(&app, req).await, StatusCode::BAD_REQUEST);
}

#[tokio::test]
#[serial]
async fn tickets_are_off_unless_configured() {
    let issuer = Issuer::new();
    let app = TestApp::new().await;
    let req = issuer
        .request(&app.admin_did, "GET", "/admin/stats", b"", b"", ORIGIN)
        .body(Body::empty())
        .unwrap();
    assert_eq!(send(&app, req).await, StatusCode::UNAUTHORIZED);
}

#[tokio::test]
#[serial]
async fn a_ticket_never_creates_a_user() {
    let issuer = Issuer::new();
    let app = app_trusting(&issuer).await;

    let req = issuer
        .request("did:plc:stranger", "GET", "/admin/stats", b"", b"", ORIGIN)
        .body(Body::empty())
        .unwrap();
    assert_eq!(send(&app, req).await, StatusCode::FORBIDDEN);

    // Not even on an instance with no users yet, where the first sign-in
    // would otherwise become the super user.
    sqlx::query("DELETE FROM happyview_user_permissions")
        .execute(&app.state.db)
        .await
        .unwrap();
    sqlx::query("DELETE FROM happyview_users")
        .execute(&app.state.db)
        .await
        .unwrap();
    let req = issuer
        .request("did:plc:stranger", "GET", "/admin/stats", b"", b"", ORIGIN)
        .body(Body::empty())
        .unwrap();
    assert_eq!(send(&app, req).await, StatusCode::FORBIDDEN);
    assert_eq!(user_count(&app).await, 0);
}

/// A job that inherits its creator's auth runs with that DID's stored OAuth
/// session (`jobs::worker`). Admin routes authenticate callers who may not
/// have one of their own, a management ticket's included, so no admin route
/// may create such a job. `create_job` also refuses one at run time while a
/// ticket request is being handled; this keeps the admin routes from relying
/// on that.
#[test]
fn no_admin_route_creates_a_job_that_inherits_auth() {
    let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src/admin");
    let mut calls = 0;
    for entry in std::fs::read_dir(&dir).unwrap() {
        let path = entry.unwrap().path();
        if path.extension().and_then(|e| e.to_str()) != Some("rs") {
            continue;
        }
        let src = std::fs::read_to_string(&path).unwrap();
        let mut rest = src.as_str();
        while let Some(at) = rest.find("create_job(") {
            let args = call_args(&rest[at + "create_job(".len()..]);
            // create_job(state, job_type, input, created_by, inherit_auth, ...)
            assert_eq!(
                args.get(4).map(String::as_str),
                Some("false"),
                "{} creates a job with inherit_auth = {:?}",
                path.display(),
                args.get(4)
            );
            calls += 1;
            rest = &rest[at + 1..];
        }
    }
    assert!(
        calls > 0,
        "found no create_job calls; has the function moved?"
    );
}

/// The top-level, comma-separated arguments of a call whose `(` was just
/// consumed, trimmed.
fn call_args(src: &str) -> Vec<String> {
    let (mut depth, mut args, mut current) = (0i32, Vec::new(), String::new());
    for c in src.chars() {
        match c {
            '(' | '[' | '{' => depth += 1,
            ')' | ']' | '}' if depth == 0 => break,
            ')' | ']' | '}' => depth -= 1,
            ',' if depth == 0 => {
                args.push(current.trim().to_string());
                current.clear();
                continue;
            }
            _ => {}
        }
        current.push(c);
    }
    if !current.trim().is_empty() {
        args.push(current.trim().to_string());
    }
    args
}

#[tokio::test]
#[serial]
async fn a_proof_is_used_once() {
    let issuer = Issuer::new();
    let app = app_trusting(&issuer).await;
    let first = issuer
        .request(&app.admin_did, "GET", "/admin/stats", b"", b"", ORIGIN)
        .body(Body::empty())
        .unwrap();
    let mut again = Request::builder().method("GET").uri("/admin/stats");
    for (name, value) in first.headers() {
        again = again.header(name, value);
    }
    assert_eq!(send(&app, first).await, StatusCode::OK);
    assert_eq!(
        send(&app, again.body(Body::empty()).unwrap()).await,
        StatusCode::UNAUTHORIZED
    );
}

/// A request whose ticket fails is refused on its headers, before its body is
/// read: an oversized body gets the ticket's 401, not the 413 that reading it
/// would.
#[tokio::test]
#[serial]
async fn a_failing_ticket_is_refused_before_its_body_is_read() {
    let issuer = Issuer::new();
    let app = app_trusting(&issuer).await;
    let huge = vec![b' '; happyview::auth::ticket::MAX_BODY_BYTES + 1];
    let req = issuer
        .request(
            &app.admin_did,
            "PUT",
            "/admin/settings/app_name",
            b"{}",
            b"{}",
            "https://elsewhere.example",
        )
        .body(Body::from(huge.clone()))
        .unwrap();
    assert_eq!(send(&app, req).await, StatusCode::UNAUTHORIZED);

    // With a valid ticket the same body is read, and is too large.
    let req = issuer
        .request(
            &app.admin_did,
            "PUT",
            "/admin/settings/app_name",
            b"{}",
            b"{}",
            ORIGIN,
        )
        .body(Body::from(huge))
        .unwrap();
    assert_eq!(send(&app, req).await, StatusCode::PAYLOAD_TOO_LARGE);
}

/// Copy a request's method, URI and headers, to send it again with `body`.
fn resend_with(req: &Request<Body>, body: &[u8]) -> Request<Body> {
    let mut again = Request::builder()
        .method(req.method().clone())
        .uri(req.uri().clone());
    for (name, value) in req.headers() {
        again = again.header(name, value);
    }
    again.body(Body::from(body.to_vec())).unwrap()
}

fn resend(req: &Request<Body>) -> Request<Body> {
    resend_with(req, b"")
}

#[tokio::test]
#[serial]
async fn a_ticket_request_carrying_another_credential_or_an_upgrade_is_refused() {
    let issuer = Issuer::new();
    let app = app_trusting(&issuer).await;
    for (name, value) in [
        ("dpop", "eyJ.e30.x"),
        ("x-client-key", "hvc_test"),
        ("upgrade", "websocket"),
    ] {
        let req = issuer
            .request(&app.admin_did, "GET", "/admin/stats", b"", b"", ORIGIN)
            .header(name, value)
            .body(Body::empty())
            .unwrap();
        assert_eq!(send(&app, req).await, StatusCode::BAD_REQUEST, "{name}");
    }
}

/// One ticket serves many requests, each with its own proof; each proof is
/// accepted once.
#[tokio::test]
#[serial]
async fn one_ticket_serves_many_requests_with_a_proof_each() {
    let issuer = Issuer::new();
    let app = app_trusting(&issuer).await;
    let ticket = issuer.ticket(&app.admin_did);
    let first = issuer
        .request_with(&ticket, "GET", "/admin/stats", b"", b"", ORIGIN)
        .body(Body::empty())
        .unwrap();
    let second = issuer
        .request_with(&ticket, "GET", "/admin/stats", b"", b"", ORIGIN)
        .body(Body::empty())
        .unwrap();
    let (first_again, second_again) = (resend(&first), resend(&second));

    assert_eq!(send(&app, first).await, StatusCode::OK);
    assert_eq!(send(&app, second).await, StatusCode::OK);
    assert_eq!(send(&app, second_again).await, StatusCode::UNAUTHORIZED);
    assert_eq!(send(&app, first_again).await, StatusCode::UNAUTHORIZED);
}

/// With tickets off, a ticket request is refused without its body being read,
/// however large.
#[tokio::test]
#[serial]
async fn tickets_off_refuse_a_large_body_without_reading_it() {
    let issuer = Issuer::new();
    let app = TestApp::new().await;
    let huge = vec![b' '; happyview::auth::ticket::MAX_BODY_BYTES + 1];
    let req = issuer
        .request(
            &app.admin_did,
            "PUT",
            "/admin/settings/app_name",
            b"{}",
            b"{}",
            ORIGIN,
        )
        .body(Body::from(huge))
        .unwrap();
    assert_eq!(send(&app, req).await, StatusCode::UNAUTHORIZED);
}

/// `(detail, actor_did)` of each event of `event_type`, oldest first.
async fn events(app: &TestApp, event_type: &str) -> Vec<(Value, Option<String>)> {
    let rows: Vec<(String, Option<String>)> = happyview::db::query_as(&happyview::db::adapt_sql(
        "SELECT detail, actor_did FROM happyview_event_logs WHERE event_type = ? ORDER BY created_at",
        app.state.db_backend,
    ))
    .bind(event_type)
    .fetch_all(&app.state.db)
    .await
    .unwrap();
    rows.into_iter()
        .map(|(d, a)| (serde_json::from_str(&d).unwrap(), a))
        .collect()
}

#[tokio::test]
#[serial]
async fn the_event_log_records_the_ticket() {
    let issuer = Issuer::new();
    let app = app_trusting(&issuer).await;
    let (ticket, jti) = issuer.ticket_and_jti(&app.admin_did);
    let body = serde_json::to_vec(&json!({ "value": "Ticketed" })).unwrap();
    let req = issuer
        .request_with(
            &ticket,
            "PUT",
            "/admin/settings/app_name",
            &body,
            &body,
            ORIGIN,
        )
        .body(Body::from(body.clone()))
        .unwrap();
    let again = resend_with(&req, &body);
    assert!(send(&app, req).await.is_success());

    let updated = events(&app, "setting.updated").await;
    let (detail, actor) = updated.last().expect("a setting.updated event");
    assert_eq!(actor.as_deref(), Some(app.admin_did.as_str()));
    assert_eq!(detail["auth"], "ticket");
    assert_eq!(detail["ticket"]["jti"], jti.as_str());
    assert_eq!(detail["ticket"]["iss"], ISS);
    assert_eq!(detail["ticket"]["jkt"], thumbprint(&issuer.caller).as_str());

    // A replayed proof is refused, and recorded as a refused ticket.
    assert_eq!(send(&app, again).await, StatusCode::UNAUTHORIZED);
    let refused = events(&app, "ticket.refused").await;
    let (detail, actor) = refused.last().expect("a ticket.refused event");
    assert_eq!(actor.as_deref(), Some(app.admin_did.as_str()));
    assert_eq!(detail["step"], "replay");
    assert_eq!(detail["path"], "/admin/settings/app_name");
    assert_eq!(detail["ticket"]["jti"], jti.as_str());

    // So is a ticket for someone who isn't a user here.
    let req = issuer
        .request("did:plc:stranger", "GET", "/admin/stats", b"", b"", ORIGIN)
        .body(Body::empty())
        .unwrap();
    assert_eq!(send(&app, req).await, StatusCode::FORBIDDEN);
    let refused = events(&app, "ticket.refused").await;
    let (detail, actor) = refused.last().unwrap();
    assert_eq!(actor.as_deref(), Some("did:plc:stranger"));
    assert_eq!(detail["step"], "not_a_user");
    assert_eq!(detail["auth"], "ticket");

    // A ticket the issuer didn't sign is only traced.
    let before = events(&app, "ticket.refused").await.len();
    let stranger = Issuer::new();
    let req = stranger
        .request(&app.admin_did, "GET", "/admin/stats", b"", b"", ORIGIN)
        .body(Body::empty())
        .unwrap();
    assert_eq!(send(&app, req).await, StatusCode::UNAUTHORIZED);
    assert_eq!(events(&app, "ticket.refused").await.len(), before);
}

async fn add_user(app: &TestApp, did: &str, permissions: &[&str]) {
    let s = &app.state;
    let user_id = uuid::Uuid::new_v4().to_string();
    let now = happyview::db::now_rfc3339();
    happyview::db::query(&happyview::db::adapt_sql(
        "INSERT INTO happyview_users (id, did, is_super, created_at) VALUES (?, ?, 0, ?)",
        s.db_backend,
    ))
    .bind(&user_id)
    .bind(did)
    .bind(&now)
    .execute(&s.db)
    .await
    .unwrap();
    for permission in permissions {
        happyview::db::query(&happyview::db::adapt_sql(
            "INSERT INTO happyview_user_permissions (user_id, permission, granted_at) VALUES (?, ?, ?)",
            s.db_backend,
        ))
        .bind(&user_id)
        .bind(*permission)
        .bind(&now)
        .execute(&s.db)
        .await
        .unwrap();
    }
}

/// On a route the hosting platform's key may also call, a ticket is still
/// its user, with that user's permissions.
#[tokio::test]
#[serial]
async fn a_ticket_on_a_platform_route_is_its_user() {
    let issuer = Issuer::new();
    let app = app_trusting(&issuer).await;
    add_user(&app, "did:plc:viewer", &[]).await;
    add_user(&app, "did:plc:metrics", &["metrics:read"]).await;

    let req = issuer
        .request(
            "did:plc:viewer",
            "GET",
            "/admin/metrics/scripts",
            b"",
            b"",
            ORIGIN,
        )
        .body(Body::empty())
        .unwrap();
    assert_eq!(send(&app, req).await, StatusCode::FORBIDDEN);

    let req = issuer
        .request(
            "did:plc:metrics",
            "GET",
            "/admin/metrics/scripts",
            b"",
            b"",
            ORIGIN,
        )
        .body(Body::empty())
        .unwrap();
    assert_eq!(send(&app, req).await, StatusCode::OK);
}

/// A proof already used is refused on its headers: replaying it with a large
/// body gets the replay's 401, not the 413 that reading the body would.
#[tokio::test]
#[serial]
async fn a_replayed_proof_is_refused_before_its_body_is_read() {
    let issuer = Issuer::new();
    let app = app_trusting(&issuer).await;
    let body = serde_json::to_vec(&json!({ "value": "Once" })).unwrap();
    let req = issuer
        .request(
            &app.admin_did,
            "PUT",
            "/admin/settings/app_name",
            &body,
            &body,
            ORIGIN,
        )
        .body(Body::from(body.clone()))
        .unwrap();
    let huge = vec![b' '; happyview::auth::ticket::MAX_BODY_BYTES + 1];
    let again = resend_with(&req, &huge);
    assert!(send(&app, req).await.is_success());
    assert_eq!(send(&app, again).await, StatusCode::UNAUTHORIZED);
    let refused = events(&app, "ticket.refused").await;
    assert_eq!(refused.last().unwrap().0["step"], "replay");
}

/// Repeating a refused request adds one event row per ticket and step, not
/// one per attempt.
#[tokio::test]
#[serial]
async fn a_refusal_is_logged_once_per_ticket_and_step() {
    let issuer = Issuer::new();
    let app = app_trusting(&issuer).await;
    let (ticket, jti) = issuer.ticket_and_jti(&app.admin_did);
    let before = events(&app, "ticket.refused").await.len();
    for _ in 0..3 {
        let req = issuer
            .request_with(
                &ticket,
                "GET",
                "/admin/stats",
                b"",
                b"",
                "https://elsewhere.example",
            )
            .body(Body::empty())
            .unwrap();
        assert_eq!(send(&app, req).await, StatusCode::UNAUTHORIZED);
    }
    let refused = events(&app, "ticket.refused").await;
    assert_eq!(refused.len(), before + 1);
    assert_eq!(refused.last().unwrap().0["ticket"]["jti"], jti.as_str());

    // Another step for the same ticket is its own row.
    let body = serde_json::to_vec(&json!({ "value": "x" })).unwrap();
    let other = serde_json::to_vec(&json!({ "value": "y" })).unwrap();
    for _ in 0..2 {
        let req = issuer
            .request_with(
                &ticket,
                "PUT",
                "/admin/settings/app_name",
                &other,
                &body,
                ORIGIN,
            )
            .body(Body::from(other.clone()))
            .unwrap();
        assert_eq!(send(&app, req).await, StatusCode::UNAUTHORIZED);
    }
    assert_eq!(events(&app, "ticket.refused").await.len(), before + 2);

    // A new ticket starts its own count.
    let req = issuer
        .request(
            &app.admin_did,
            "GET",
            "/admin/stats",
            b"",
            b"",
            "https://elsewhere.example",
        )
        .body(Body::empty())
        .unwrap();
    assert_eq!(send(&app, req).await, StatusCode::UNAUTHORIZED);
    assert_eq!(events(&app, "ticket.refused").await.len(), before + 3);
}

#[tokio::test]
#[serial]
async fn a_ticket_sets_up_the_service_identity_with_settings_manage_only() {
    let issuer = Issuer::new();
    let app = app_trusting(&issuer).await;
    let app = {
        let mut app = app;
        app.state.config.token_encryption_key = Some(common::db::TEST_ENCRYPTION_KEY);
        app.rebuild_router();
        app
    };

    let req = issuer
        .request(
            &app.admin_did,
            "GET",
            "/admin/service-identity/setup",
            b"",
            b"",
            ORIGIN,
        )
        .body(Body::empty())
        .unwrap();
    assert_eq!(send(&app, req).await, StatusCode::OK);

    let body = serde_json::to_vec(&json!({ "mode": "did_web" })).unwrap();
    let req = issuer
        .request(
            &app.admin_did,
            "PUT",
            "/admin/service-identity/mode",
            &body,
            &body,
            ORIGIN,
        )
        .body(Body::from(body.clone()))
        .unwrap();
    assert_eq!(send(&app, req).await, StatusCode::NO_CONTENT);

    // A ticket user without settings:manage can't.
    let viewer = "did:plc:ticketviewer";
    happyview::db::query(&happyview::db::adapt_sql(
        "INSERT INTO happyview_users (id, did, is_super, created_at) VALUES (?, ?, 0, ?)",
        app.state.db_backend,
    ))
    .bind(uuid::Uuid::new_v4().to_string())
    .bind(viewer)
    .bind(happyview::db::now_rfc3339())
    .execute(&app.state.db)
    .await
    .unwrap();
    let req = issuer
        .request(
            viewer,
            "PUT",
            "/admin/service-identity/mode",
            &body,
            &body,
            ORIGIN,
        )
        .body(Body::from(body))
        .unwrap();
    assert_eq!(send(&app, req).await, StatusCode::FORBIDDEN);

    // Confirming an attach takes the admin from the ticket alone: a state
    // another admin started isn't this caller's, whatever the body says.
    let now = chrono::Utc::now();
    happyview::db::query(&happyview::db::adapt_sql(
        "INSERT INTO happyview_identity_attach_states (state, caller_did, return_to, signed_in_did, created_at, expires_at) VALUES (?, ?, ?, ?, ?, ?)",
        app.state.db_backend,
    ))
    .bind("ticket-state")
    .bind("did:plc:someoneelse")
    .bind("https://dash.example/")
    .bind("did:plc:attached")
    .bind(now.to_rfc3339())
    .bind((now + chrono::Duration::minutes(5)).to_rfc3339())
    .execute(&app.state.db)
    .await
    .unwrap();
    let confirm = serde_json::to_vec(
        &json!({ "state": "ticket-state", "caller_did": "did:plc:someoneelse" }),
    )
    .unwrap();
    let req = issuer
        .request(
            &app.admin_did,
            "POST",
            "/admin/service-identity/setup/attach/confirm",
            &confirm,
            &confirm,
            ORIGIN,
        )
        .body(Body::from(confirm))
        .unwrap();
    assert_eq!(send(&app, req).await, StatusCode::FORBIDDEN);
}

// ---------------------------------------------------------------------------
// v2: tickets that carry a group role
// ---------------------------------------------------------------------------

/// Someone who holds a role in the group that owns the instance, and isn't a
/// user of it.
const MEMBER: &str = "did:plc:groupmember";

const LEXICON: &str = "com.example.ticketed";

/// Send `method path` with a v2 `role` ticket for `did` and a JSON `body`
/// (none when `Value::Null`), returning the status.
async fn as_role(
    app: &TestApp,
    issuer: &Issuer,
    did: &str,
    role: &str,
    method: &str,
    path: &str,
    body: Value,
) -> StatusCode {
    let ticket = issuer.role_ticket(did, role);
    with_ticket(app, issuer, &ticket, method, path, body).await
}

/// Send `method path` with `ticket` and a JSON `body` (none when
/// `Value::Null`), returning the status.
async fn with_ticket(
    app: &TestApp,
    issuer: &Issuer,
    ticket: &str,
    method: &str,
    path: &str,
    body: Value,
) -> StatusCode {
    let bytes = if body.is_null() {
        Vec::new()
    } else {
        serde_json::to_vec(&body).unwrap()
    };
    let req = issuer
        .request_with(ticket, method, path, &bytes, &bytes, ORIGIN)
        .body(Body::from(bytes.clone()))
        .unwrap();
    send(app, req).await
}

async fn super_user_id(app: &TestApp) -> String {
    let sql = happyview::db::adapt_sql(
        "SELECT id FROM happyview_users WHERE did = ?",
        app.state.db_backend,
    );
    let (id,): (String,) = happyview::db::query_as(&sql)
        .bind(&app.admin_did)
        .fetch_one(&app.state.db)
        .await
        .unwrap();
    id
}

async fn seed_script(app: &TestApp, id: &str) {
    let now = happyview::db::now_rfc3339();
    let sql = happyview::db::adapt_sql(
        "INSERT INTO happyview_scripts (id, script_type, body, created_at, updated_at) \
         VALUES (?, 'lua', 'function handle() end', ?, ?)",
        app.state.db_backend,
    );
    happyview::db::query(&sql)
        .bind(id)
        .bind(&now)
        .bind(&now)
        .execute(&app.state.db)
        .await
        .unwrap();
}

fn lexicon_body() -> Value {
    json!({ "lexicon_json": {
        "lexicon": 1, "id": LEXICON,
        "defs": { "main": { "type": "record", "key": "tid",
            "record": { "type": "object", "properties": { "title": { "type": "string" } } } } }
    }, "backfill": false })
}

/// Writes across the admin API, each with a body its handler accepts, so a
/// refusal can only be for want of permission.
async fn writes(app: &TestApp) -> Vec<(&'static str, String, Value)> {
    let super_id = super_user_id(app).await;
    vec![
        (
            "PUT",
            "/admin/settings/app_name".into(),
            json!({ "value": "x" }),
        ),
        ("POST", "/admin/lexicons".into(), lexicon_body()),
        (
            "DELETE",
            format!("/admin/scripts/{}", "record.index:com.example.seeded"),
            Value::Null,
        ),
        (
            "POST",
            "/admin/script-variables".into(),
            json!({ "key": "K", "value": "v" }),
        ),
        (
            "POST",
            "/admin/api-keys".into(),
            json!({ "name": "k", "permissions": [] }),
        ),
        (
            "POST",
            "/admin/users".into(),
            json!({ "did": "did:plc:someoneelse", "template": "viewer" }),
        ),
        (
            "PATCH",
            format!("/admin/users/{super_id}/permissions"),
            json!({ "grant": [], "revoke": [] }),
        ),
        ("DELETE", format!("/admin/users/{super_id}"), Value::Null),
        (
            "POST",
            "/admin/users/transfer-super".into(),
            json!({ "target_user_id": super_id }),
        ),
        ("POST", "/admin/events/purge".into(), json!({})),
    ]
}

#[tokio::test]
#[serial]
async fn a_member_ticket_reads_and_is_refused_every_write() {
    let issuer = Issuer::new();
    let app = app_trusting(&issuer).await;
    seed_script(&app, "record.index:com.example.seeded").await;
    let users_before = user_count(&app).await;

    for path in [
        "/admin/stats",
        "/admin/lexicons",
        "/admin/scripts",
        "/admin/users",
        "/admin/events",
    ] {
        assert_eq!(
            as_role(&app, &issuer, MEMBER, "member", "GET", path, Value::Null).await,
            StatusCode::OK,
            "GET {path}"
        );
    }
    for (method, path, body) in writes(&app).await {
        assert_eq!(
            as_role(&app, &issuer, MEMBER, "member", method, &path, body).await,
            StatusCode::FORBIDDEN,
            "{method} {path}"
        );
    }
    // Nothing was stored for the member, and nothing they asked for happened.
    assert_eq!(user_count(&app).await, users_before);
    let scripts: (i64,) = sqlx::query_as("SELECT COUNT(*) FROM happyview_scripts")
        .fetch_one(&app.state.db)
        .await
        .unwrap();
    assert_eq!(scripts.0, 1);
}

#[tokio::test]
#[serial]
async fn a_deployer_ticket_edits_scripts_and_lexicons_and_not_users() {
    let issuer = Issuer::new();
    let app = app_trusting(&issuer).await;
    seed_script(&app, "record.index:com.example.seeded").await;
    let users_before = user_count(&app).await;

    assert_eq!(
        as_role(
            &app,
            &issuer,
            MEMBER,
            "deployer",
            "POST",
            "/admin/lexicons",
            lexicon_body()
        )
        .await,
        StatusCode::CREATED
    );
    assert!(
        as_role(
            &app,
            &issuer,
            MEMBER,
            "deployer",
            "DELETE",
            "/admin/scripts/record.index:com.example.seeded",
            Value::Null,
        )
        .await
        .is_success()
    );
    // Instance settings stay with `admin`.
    assert_eq!(
        as_role(
            &app,
            &issuer,
            MEMBER,
            "deployer",
            "PUT",
            "/admin/settings/app_name",
            json!({ "value": "Deployed" }),
        )
        .await,
        StatusCode::FORBIDDEN
    );

    let super_id = super_user_id(&app).await;
    for (method, path, body) in [
        (
            "POST",
            "/admin/users".to_string(),
            json!({ "did": "did:plc:someoneelse", "template": "viewer" }),
        ),
        (
            "PATCH",
            format!("/admin/users/{super_id}/permissions"),
            json!({ "grant": [], "revoke": [] }),
        ),
        ("DELETE", format!("/admin/users/{super_id}"), Value::Null),
        (
            "POST",
            "/admin/users/transfer-super".to_string(),
            json!({ "target_user_id": super_id }),
        ),
    ] {
        assert_eq!(
            as_role(&app, &issuer, MEMBER, "deployer", method, &path, body).await,
            StatusCode::FORBIDDEN,
            "{method} {path}"
        );
    }
    assert_eq!(user_count(&app).await, users_before);
}

#[tokio::test]
#[serial]
async fn an_admin_ticket_manages_everything_but_users() {
    let issuer = Issuer::new();
    let app = app_trusting(&issuer).await;
    let users_before = user_count(&app).await;

    assert!(
        as_role(
            &app,
            &issuer,
            MEMBER,
            "admin",
            "PUT",
            "/admin/settings/app_name",
            json!({ "value": "Admin" }),
        )
        .await
        .is_success()
    );
    assert_eq!(
        as_role(
            &app,
            &issuer,
            MEMBER,
            "admin",
            "GET",
            "/admin/users",
            Value::Null
        )
        .await,
        StatusCode::OK
    );

    let super_id = super_user_id(&app).await;
    for (method, path, body) in [
        (
            "PATCH",
            format!("/admin/users/{super_id}/permissions"),
            json!({ "grant": [], "revoke": ["lexicons:read"] }),
        ),
        ("DELETE", format!("/admin/users/{super_id}"), Value::Null),
        (
            "POST",
            "/admin/users/transfer-super".to_string(),
            json!({ "target_user_id": super_id }),
        ),
        // A key needs a user to own it, and a role ticket's holder isn't one.
        (
            "POST",
            "/admin/api-keys".to_string(),
            json!({ "name": "k", "permissions": [] }),
        ),
    ] {
        assert_eq!(
            as_role(&app, &issuer, MEMBER, "admin", method, &path, body).await,
            StatusCode::FORBIDDEN,
            "{method} {path}"
        );
    }
    let sql = happyview::db::adapt_sql(
        "SELECT is_super FROM happyview_users WHERE did = ?",
        app.state.db_backend,
    );
    let (still_super,): (i32,) = happyview::db::query_as(&sql)
        .bind(&app.admin_did)
        .fetch_one(&app.state.db)
        .await
        .unwrap();
    assert_eq!(still_super, 1);
    assert_eq!(user_count(&app).await, users_before);
}

/// The role decides, even for a DID that is also a user here: a super user's
/// `member` ticket only reads.
#[tokio::test]
#[serial]
async fn a_role_ticket_uses_its_role_not_the_user_row() {
    let issuer = Issuer::new();
    let app = app_trusting(&issuer).await;
    assert_eq!(
        as_role(
            &app,
            &issuer,
            &app.admin_did,
            "member",
            "PUT",
            "/admin/settings/app_name",
            json!({ "value": "x" }),
        )
        .await,
        StatusCode::FORBIDDEN
    );
}

#[tokio::test]
#[serial]
async fn a_v2_ticket_without_a_known_role_or_past_its_time_is_refused() {
    let issuer = Issuer::new();
    let app = app_trusting(&issuer).await;
    for extra in [
        json!({ "v": 2 }),
        json!({ "v": 2, "role": "billing" }),
        json!({ "v": 2, "role": "owner" }),
    ] {
        let (ticket, _) = issuer.ticket_with_claims(MEMBER, extra.clone());
        let req = issuer
            .request_with(&ticket, "GET", "/admin/stats", b"", b"", ORIGIN)
            .body(Body::empty())
            .unwrap();
        assert_eq!(send(&app, req).await, StatusCode::UNAUTHORIZED, "{extra}");
    }

    let iat = now() - 200;
    let (ticket, _) = issuer.ticket_with_claims(
        MEMBER,
        json!({ "v": 2, "role": "admin", "iat": iat, "exp": iat + 60 }),
    );
    let req = issuer
        .request_with(&ticket, "GET", "/admin/stats", b"", b"", ORIGIN)
        .body(Body::empty())
        .unwrap();
    let resp = app.unmarked_router().oneshot(req).await.unwrap();
    assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);
}

/// v1 is unchanged: a user's ticket gets that user's permissions, a ticket
/// for anyone else is refused, and a `role` claim on it means nothing.
#[tokio::test]
#[serial]
async fn a_v1_ticket_behaves_as_before() {
    let issuer = Issuer::new();
    let app = app_trusting(&issuer).await;

    let (ticket, _) = issuer.ticket_with_claims(MEMBER, json!({ "role": "admin" }));
    let req = issuer
        .request_with(&ticket, "GET", "/admin/stats", b"", b"", ORIGIN)
        .body(Body::empty())
        .unwrap();
    assert_eq!(send(&app, req).await, StatusCode::FORBIDDEN);

    add_user(&app, MEMBER, &["stats:read"]).await;
    let (ticket, _) = issuer.ticket_with_claims(MEMBER, json!({ "role": "admin" }));
    let req = issuer
        .request_with(&ticket, "GET", "/admin/stats", b"", b"", ORIGIN)
        .body(Body::empty())
        .unwrap();
    assert_eq!(send(&app, req).await, StatusCode::OK);
    let body = serde_json::to_vec(&json!({ "value": "x" })).unwrap();
    let (ticket, _) = issuer.ticket_with_claims(MEMBER, json!({ "role": "admin" }));
    let req = issuer
        .request_with(
            &ticket,
            "PUT",
            "/admin/settings/app_name",
            &body,
            &body,
            ORIGIN,
        )
        .body(Body::from(body.clone()))
        .unwrap();
    assert_eq!(send(&app, req).await, StatusCode::FORBIDDEN);

    let iat = now() - 200;
    let (ticket, _) =
        issuer.ticket_with_claims(&app.admin_did, json!({ "iat": iat, "exp": iat + 60 }));
    let req = issuer
        .request_with(&ticket, "GET", "/admin/stats", b"", b"", ORIGIN)
        .body(Body::empty())
        .unwrap();
    assert_eq!(send(&app, req).await, StatusCode::UNAUTHORIZED);
}

#[tokio::test]
#[serial]
async fn the_event_log_records_a_ticket_role() {
    let issuer = Issuer::new();
    let app = app_trusting(&issuer).await;
    assert!(
        as_role(
            &app,
            &issuer,
            MEMBER,
            "admin",
            "PUT",
            "/admin/settings/app_name",
            json!({ "value": "Logged" }),
        )
        .await
        .is_success()
    );
    let updated = events(&app, "setting.updated").await;
    let (detail, actor) = updated.last().expect("a setting.updated event");
    assert_eq!(actor.as_deref(), Some(MEMBER));
    assert_eq!(detail["ticket"]["role"], "admin");
}

/// Role tickets don't manage instance users: membership is managed in the
/// group, so access from a role ends with the role. An `admin` ticket can't
/// add a user, change one's permissions or remove one, its own DID's or
/// anyone else's.
#[tokio::test]
#[serial]
async fn a_role_ticket_never_manages_users() {
    let issuer = Issuer::new();
    let app = app_trusting(&issuer).await;
    add_user(&app, "did:plc:colleague", &["stats:read"]).await;
    let sql = happyview::db::adapt_sql(
        "SELECT id FROM happyview_users WHERE did = ?",
        app.state.db_backend,
    );
    let (colleague,): (String,) = happyview::db::query_as(&sql)
        .bind("did:plc:colleague")
        .fetch_one(&app.state.db)
        .await
        .unwrap();
    let users_before = user_count(&app).await;

    for role in ["admin", "deployer", "member"] {
        for (method, path, body) in [
            (
                "POST",
                "/admin/users".to_string(),
                json!({ "did": MEMBER, "template": "viewer" }),
            ),
            (
                "POST",
                "/admin/users".to_string(),
                json!({ "did": "did:plc:someoneelse", "template": "viewer" }),
            ),
            (
                "PATCH",
                format!("/admin/users/{colleague}/permissions"),
                json!({ "grant": ["lexicons:read"], "revoke": [] }),
            ),
            ("DELETE", format!("/admin/users/{colleague}"), Value::Null),
        ] {
            assert_eq!(
                as_role(&app, &issuer, MEMBER, role, method, &path, body).await,
                StatusCode::FORBIDDEN,
                "{role}: {method} {path}"
            );
        }
    }
    assert_eq!(user_count(&app).await, users_before);
    let sql = happyview::db::adapt_sql(
        "SELECT COUNT(*) FROM happyview_user_permissions WHERE user_id = ?",
        app.state.db_backend,
    );
    let (perms,): (i64,) = happyview::db::query_as(&sql)
        .bind(&colleague)
        .fetch_one(&app.state.db)
        .await
        .unwrap();
    assert_eq!(perms, 1);

    // Reading users is still a read.
    assert_eq!(
        as_role(
            &app,
            &issuer,
            MEMBER,
            "member",
            "GET",
            "/admin/users",
            Value::Null
        )
        .await,
        StatusCode::OK
    );
}

/// Role tickets don't create lasting credentials: no role can make or change
/// an API client, or add, revoke or rotate its secrets and keys. Listing them
/// is a read, and never shows a secret.
#[tokio::test]
#[serial]
async fn a_role_ticket_never_creates_a_lasting_credential() {
    let issuer = Issuer::new();
    let app = app_trusting(&issuer).await;
    let (status, client) = app
        .post_json_status(
            "/admin/api-clients",
            json!({
                "name": "existing",
                "client_id_url": "https://existing.example.com/oauth-client-metadata.json",
                "client_uri": "https://existing.example.com",
                "redirect_uris": ["https://existing.example.com/callback"],
                "scopes": "atproto",
                "client_type": "confidential",
            }),
        )
        .await;
    assert_eq!(status, 201, "{client}");
    let id = client["id"].as_str().unwrap().to_string();

    for role in ["admin", "deployer", "member"] {
        for (method, path, body) in [
            (
                "POST",
                "/admin/api-clients".to_string(),
                json!({
                    "name": "new",
                    "client_id_url": "https://new.example.com/oauth-client-metadata.json",
                    "client_uri": "https://new.example.com",
                    "redirect_uris": ["https://new.example.com/callback"],
                    "scopes": "atproto",
                    "client_type": "confidential",
                }),
            ),
            (
                "POST",
                format!("/admin/api-clients/{id}/secrets"),
                json!({ "label": "another" }),
            ),
            (
                "DELETE",
                format!("/admin/api-clients/{id}/secrets/some-secret"),
                Value::Null,
            ),
            (
                "POST",
                format!("/admin/api-clients/{id}/auth-key"),
                json!({}),
            ),
            (
                "POST",
                format!("/admin/api-clients/{id}/auth-key/rotate"),
                json!({}),
            ),
            (
                "POST",
                "/admin/api-keys".to_string(),
                json!({ "name": "k", "permissions": [] }),
            ),
        ] {
            assert_eq!(
                as_role(&app, &issuer, MEMBER, role, method, &path, body).await,
                StatusCode::FORBIDDEN,
                "{role}: {method} {path}"
            );
        }
        assert_eq!(
            as_role(
                &app,
                &issuer,
                MEMBER,
                role,
                "GET",
                &format!("/admin/api-clients/{id}/secrets"),
                Value::Null,
            )
            .await,
            StatusCode::OK,
            "{role}: list secrets"
        );
    }
    let (n,): (i64,) = sqlx::query_as("SELECT COUNT(*) FROM happyview_api_clients")
        .fetch_one(&app.state.db)
        .await
        .unwrap();
    assert_eq!(n, 1);
}

/// An inspector grant is made by, and recorded against, one user, so no role
/// ticket can make, list or end one.
#[tokio::test]
#[serial]
async fn a_role_ticket_never_touches_inspector_grants() {
    let issuer = Issuer::new();
    let app = app_trusting(&issuer).await;

    // The inspector is on, and the super user can make a grant, so a refusal
    // below comes from the role, not from the switch.
    let cookie = app.admin_cookie();
    let resp = app
        .router
        .clone()
        .oneshot(
            Request::builder()
                .method("PUT")
                .uri("/admin/settings/feature.space_inspector_enabled")
                .header(cookie.0, cookie.1)
                .header("content-type", "application/json")
                .body(Body::from(r#"{"value":"true"}"#))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::NO_CONTENT);
    let (status, grant) = app
        .post_json_status(
            "/admin/spaces/access-grants",
            json!({ "scope": "account", "target": "did:plc:someone", "reason": "a report" }),
        )
        .await;
    assert_eq!(status, 201, "{grant}");
    let grant_path = format!(
        "/admin/spaces/access-grants/{}",
        grant["id"].as_str().unwrap()
    );

    for role in ["admin", "deployer", "member"] {
        for (method, path, body) in [
            (
                "POST",
                "/admin/spaces/access-grants",
                json!({ "scope": "account", "target": "did:plc:someone", "reason": "a report" }),
            ),
            ("GET", "/admin/spaces/access-grants", Value::Null),
            ("DELETE", grant_path.as_str(), Value::Null),
        ] {
            assert_eq!(
                as_role(&app, &issuer, MEMBER, role, method, path, body).await,
                StatusCode::FORBIDDEN,
                "{role}: {method} {path}"
            );
        }
    }

    // The one grant is still the only one, and still live.
    let sql = happyview::db::adapt_sql(
        "SELECT COUNT(*) FROM happyview_space_access_grants WHERE revoked_at IS NULL",
        app.state.db_backend,
    );
    let (live,): (i64,) = happyview::db::query_as(&sql)
        .fetch_one(&app.state.db)
        .await
        .unwrap();
    assert_eq!(live, 1);
    let sql = happyview::db::adapt_sql(
        "SELECT COUNT(*) FROM happyview_space_access_grants",
        app.state.db_backend,
    );
    let (all,): (i64,) = happyview::db::query_as(&sql)
        .fetch_one(&app.state.db)
        .await
        .unwrap();
    assert_eq!(all, 1);
}

/// Every route that reads, changes or exports the service identity, or what
/// its DID document publishes, with a body that gets past its own parsing.
const IDENTITY_ROUTES: &[(&str, &str)] = &[
    ("GET", "/admin/service-identity"),
    ("PUT", "/admin/service-identity"),
    ("GET", "/admin/service-identity/setup"),
    ("PUT", "/admin/service-identity/mode"),
    ("POST", "/admin/service-identity/setup/did-web/check"),
    ("POST", "/admin/service-identity/setup/plc/register"),
    ("POST", "/admin/service-identity/setup/plc/request"),
    ("POST", "/admin/service-identity/setup/plc/submit"),
    ("POST", "/admin/service-identity/setup/plc/check"),
    ("GET", "/admin/service-identity/setup/rotation-key"),
    ("GET", "/admin/service-identity/setup/did-document"),
    ("POST", "/admin/service-identity/setup/attach/start"),
    ("POST", "/admin/service-identity/setup/attach/confirm"),
    ("POST", "/admin/service-identity/setup/complete"),
    ("POST", "/admin/service-entries"),
    ("POST", "/admin/service-entries/sync-plc"),
    ("POST", "/admin/verification-methods"),
    ("POST", "/admin/oauth/instance-key/rotate"),
];

fn identity_body() -> Value {
    json!({
        "mode": "not_exposed",
        "host": "x",
        "token": "x",
        "state": "x",
        "identifier": "x",
        "return_to": "http://127.0.0.1:0/",
        "fragment_id": "#x",
        "service_type": "X",
    })
}

async fn identity_rows(app: &TestApp) -> i64 {
    let (n,): (i64,) = sqlx::query_as("SELECT COUNT(*) FROM happyview_service_identity")
        .fetch_one(&app.state.db)
        .await
        .unwrap();
    n
}

#[tokio::test]
#[serial]
async fn the_service_identity_needs_settings_manage_from_every_ticket() {
    let issuer = Issuer::new();
    let app = app_trusting(&issuer).await;
    let app = {
        let mut app = app;
        app.state.config.token_encryption_key = Some(common::db::TEST_ENCRYPTION_KEY);
        app.rebuild_router();
        app
    };
    // A project member: a user of the instance whose permissions stop short
    // of settings.
    let member = "did:plc:projectmember";
    add_user(
        &app,
        member,
        &["lexicons:read", "lexicons:create", "scripts:manage"],
    )
    .await;
    let manager = "did:plc:settingsmanager";
    add_user(&app, manager, &["settings:manage"]).await;
    let before = identity_rows(&app).await;

    for (method, path) in IDENTITY_ROUTES {
        let body = if *method == "GET" {
            Vec::new()
        } else {
            serde_json::to_vec(&identity_body()).unwrap()
        };
        let req = issuer
            .request(member, method, path, &body, &body, ORIGIN)
            .body(Body::from(body.clone()))
            .unwrap();
        assert_eq!(
            send(&app, req).await,
            StatusCode::FORBIDDEN,
            "user ticket: {method} {path}"
        );
        for role in ["member", "deployer"] {
            let body = if *method == "GET" {
                Value::Null
            } else {
                identity_body()
            };
            assert_eq!(
                as_role(&app, &issuer, MEMBER, role, method, path, body).await,
                StatusCode::FORBIDDEN,
                "{role}: {method} {path}"
            );
        }
    }
    assert_eq!(identity_rows(&app).await, before);

    let req = issuer
        .request(
            manager,
            "GET",
            "/admin/service-identity/setup",
            b"",
            b"",
            ORIGIN,
        )
        .body(Body::empty())
        .unwrap();
    assert_eq!(send(&app, req).await, StatusCode::OK);
    assert_eq!(
        as_role(
            &app,
            &issuer,
            MEMBER,
            "admin",
            "GET",
            "/admin/service-identity/setup",
            Value::Null
        )
        .await,
        StatusCode::OK
    );
}

/// A v3 ticket for `did` limited to `max_role`, carrying `role` when given.
fn capped_ticket(issuer: &Issuer, did: &str, role: Option<&str>, max_role: &str) -> String {
    let mut claims = json!({ "v": 3, "max_role": max_role });
    if let Some(role) = role {
        claims["role"] = json!(role);
    }
    issuer.ticket_with_claims(did, claims).0
}

async fn as_capped(
    app: &TestApp,
    issuer: &Issuer,
    did: &str,
    role: Option<&str>,
    max_role: &str,
    (method, path, body): (&str, &str, Value),
) -> StatusCode {
    let ticket = capped_ticket(issuer, did, role, max_role);
    with_ticket(app, issuer, &ticket, method, path, body).await
}

fn set_app_name() -> (&'static str, &'static str, Value) {
    ("PUT", "/admin/settings/app_name", json!({ "value": "x" }))
}

fn read_stats() -> (&'static str, &'static str, Value) {
    ("GET", "/admin/stats", Value::Null)
}

#[tokio::test]
#[serial]
async fn a_capped_super_user_ticket_is_refused_above_its_max_role() {
    let issuer = Issuer::new();
    let app = app_trusting(&issuer).await;
    let admin = app.admin_did.clone();
    seed_script(&app, "record.index:com.example.seeded").await;

    assert_eq!(
        as_capped(&app, &issuer, &admin, None, "member", read_stats()).await,
        StatusCode::OK
    );
    for (method, path, body) in writes(&app).await {
        assert_eq!(
            as_capped(&app, &issuer, &admin, None, "member", (method, &path, body)).await,
            StatusCode::FORBIDDEN,
            "{method} {path}"
        );
    }

    assert_eq!(
        as_capped(
            &app,
            &issuer,
            &admin,
            None,
            "deployer",
            ("POST", "/admin/lexicons", lexicon_body())
        )
        .await,
        StatusCode::CREATED
    );
    assert_eq!(
        as_capped(&app, &issuer, &admin, None, "deployer", set_app_name()).await,
        StatusCode::FORBIDDEN
    );

    assert!(
        as_capped(&app, &issuer, &admin, None, "admin", set_app_name())
            .await
            .is_success()
    );
    let super_id = super_user_id(&app).await;
    assert_eq!(
        as_capped(
            &app,
            &issuer,
            &admin,
            None,
            "admin",
            (
                "POST",
                "/admin/users/transfer-super",
                json!({ "target_user_id": super_id })
            ),
        )
        .await,
        StatusCode::FORBIDDEN
    );
}

/// A max role only takes away: a user's capped ticket never gets a
/// permission the user lacks, and a capped role ticket never gets more than
/// its role.
#[tokio::test]
#[serial]
async fn a_max_role_never_raises_a_ticket() {
    let issuer = Issuer::new();
    let app = app_trusting(&issuer).await;
    add_user(&app, MEMBER, &["stats:read"]).await;

    assert_eq!(
        as_capped(&app, &issuer, MEMBER, None, "admin", read_stats()).await,
        StatusCode::OK
    );
    assert_eq!(
        as_capped(&app, &issuer, MEMBER, None, "admin", set_app_name()).await,
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        as_capped(
            &app,
            &issuer,
            MEMBER,
            Some("member"),
            "admin",
            set_app_name()
        )
        .await,
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        as_capped(
            &app,
            &issuer,
            MEMBER,
            Some("admin"),
            "member",
            set_app_name()
        )
        .await,
        StatusCode::FORBIDDEN
    );
    assert!(
        as_capped(
            &app,
            &issuer,
            MEMBER,
            Some("admin"),
            "admin",
            set_app_name()
        )
        .await
        .is_success()
    );

    assert_eq!(
        as_capped(
            &app,
            &issuer,
            "did:plc:stranger",
            None,
            "admin",
            read_stats()
        )
        .await,
        StatusCode::FORBIDDEN
    );
}

#[tokio::test]
#[serial]
async fn a_v3_ticket_without_a_known_max_role_is_refused() {
    let issuer = Issuer::new();
    let app = app_trusting(&issuer).await;
    for extra in [
        json!({ "v": 3 }),
        json!({ "v": 3, "role": "admin" }),
        json!({ "v": 3, "max_role": "owner" }),
        json!({ "v": 3, "role": "billing", "max_role": "member" }),
    ] {
        let (ticket, _) = issuer.ticket_with_claims(&app.admin_did, extra.clone());
        assert_eq!(
            with_ticket(&app, &issuer, &ticket, "GET", "/admin/stats", Value::Null).await,
            StatusCode::UNAUTHORIZED,
            "{extra}"
        );
    }
}

#[tokio::test]
#[serial]
async fn the_event_log_records_a_ticket_max_role() {
    let issuer = Issuer::new();
    let app = app_trusting(&issuer).await;
    let admin = app.admin_did.clone();
    assert!(
        as_capped(&app, &issuer, &admin, None, "admin", set_app_name())
            .await
            .is_success()
    );
    let updated = events(&app, "setting.updated").await;
    let (detail, _) = updated.last().expect("a setting.updated event");
    assert_eq!(detail["ticket"]["max_role"], "admin");
    assert!(detail["ticket"].get("role").is_none());
}
