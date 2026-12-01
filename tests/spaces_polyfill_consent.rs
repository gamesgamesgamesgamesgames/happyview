//! Space access for repos HappyView holds, for users whose PDS can't grant
//! `space:` scopes (HAP-547).
//!
//! The mock PDS serves no spaces methods, so HappyView's detection reads it as
//! lacking spaces, and its authorization server grants no `space:` scope. An
//! operator's own app reaches the user's polyfill repo within the scopes it
//! registered; any other app needs the `dev.happyview.polyfillSpaces`
//! permission set granted for this instance.

mod common;

use axum::body::Body;
use axum::http::{Request, StatusCode};
use happyview::db::now_rfc3339;
use happyview::oauth::pds_write::generate_dpop_proof;
use happyview::spaces::db as spaces_db;
use happyview::spaces::types::*;
use http_body_util::BodyExt;
use serde_json::{Value, json};
use serial_test::serial;
use tower::ServiceExt;
use wiremock::matchers::{method as http_method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

use common::app::TestApp;

const DID: &str = "did:plc:polyfillconsentuser";
const TOKEN: &str = "polyfill-consent-access-token";
const SPACE_TYPE: &str = "com.example.gallery";
/// What the app registers: a space scope its PDS will never grant.
const REGISTERED: &str =
    "atproto transition:generic space:com.example.gallery?authority=*&collection=*";
/// What a PDS without spaces grants.
const GRANTED: &str = "atproto transition:generic";
/// The expanded permission set, for this instance's audience. The tests give
/// the instance a `PUBLIC_URL` with no port, since a `did:web` with one isn't
/// an audience a scope can name.
const POLYFILL_GRANT: &str = "rpc:dev.happyview.space.polyfill?aud=did%3Aweb%3Ahv.test%23happyview";
/// The include the app asks for, as HappyView names it.
const POLYFILL_INCLUDE: &str =
    "include:dev.happyview.polyfillSpaces?aud=did%3Aweb%3Ahv.test%23happyview";

async fn response_json(resp: axum::response::Response) -> Value {
    let body = resp.into_body().collect().await.unwrap().to_bytes();
    serde_json::from_slice(&body).unwrap_or(Value::Null)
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
    let status = app.router.clone().oneshot(req).await.unwrap().status();
    assert!(status.is_success(), "failed to enable spaces: {status}");
}

async fn authorization_server(app: &TestApp, scopes: &str) -> MockServer {
    let server = MockServer::start().await;
    let issuer = server.uri();
    Mock::given(http_method("GET"))
        .and(path("/.well-known/oauth-authorization-server"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "issuer": issuer,
            "token_endpoint": format!("{issuer}/oauth/token"),
        })))
        .mount(&server)
        .await;
    Mock::given(http_method("POST"))
        .and(path("/oauth/token"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "access_token": TOKEN,
            "refresh_token": "polyfill-refresh-token-rotated",
            "token_type": "DPoP",
            "expires_in": 3600,
            "sub": DID,
            "scope": scopes,
        })))
        .mount(&server)
        .await;
    Mock::given(http_method("GET"))
        .and(path(format!(
            "/pds/{DID}/.well-known/oauth-protected-resource"
        )))
        .respond_with(
            ResponseTemplate::new(200).set_body_json(json!({ "authorization_servers": [issuer] })),
        )
        .mount(&app.mock_server)
        .await;
    server
}

/// Provision a DPoP key and register a session whose PDS is the mock server.
/// The authorization server is returned so it keeps running.
async fn try_register_session(
    app: &TestApp,
    registered: &str,
    granted: &str,
    require_space_consent: bool,
) -> (String, Value, MockServer, StatusCode, Value) {
    let scopes = registered;
    let issuer = authorization_server(app, granted).await;
    let (client_key, client_secret, client_id) = app.create_api_client("confidential", None).await;

    let sql = happyview::db::adapt_sql(
        "UPDATE happyview_api_clients SET scopes = ? WHERE id = ?",
        app.state.db_backend,
    );
    happyview::db::query(&sql)
        .bind(scopes)
        .bind(&client_id)
        .execute(&app.state.db)
        .await
        .expect("failed to widen test client scopes");
    happyview::db::query(&happyview::db::adapt_sql(
        "UPDATE happyview_api_clients SET require_space_consent = ? WHERE id = ?",
        app.state.db_backend,
    ))
    .bind(i32::from(require_space_consent))
    .bind(&client_id)
    .execute(&app.state.db)
    .await
    .expect("failed to set the consent setting");

    let key_req = Request::builder()
        .method("POST")
        .uri("/oauth/dpop-keys")
        .header("content-type", "application/json")
        .header("host", "127.0.0.1")
        .header("x-client-key", &client_key)
        .header("x-client-secret", &client_secret)
        .body(Body::from("{}"))
        .unwrap();
    let key_resp = app.router.clone().oneshot(key_req).await.unwrap();
    assert_eq!(key_resp.status(), StatusCode::CREATED);
    let key_body = response_json(key_resp).await;
    let provision_id = key_body["provision_id"].as_str().unwrap().to_string();
    let dpop_key = key_body["dpop_key"].clone();

    app.mock_session_verification(DID, DID).await;
    let pds_url = format!("{}/pds/{DID}", app.mock_server.uri());

    let session_req = Request::builder()
        .method("POST")
        .uri("/oauth/sessions")
        .header("content-type", "application/json")
        .header("host", "127.0.0.1")
        .header("x-client-key", &client_key)
        .header("x-client-secret", &client_secret)
        .body(Body::from(
            serde_json::to_vec(&json!({
                "provision_id": provision_id,
                "did": DID,
                "access_token": TOKEN,
                "refresh_token": "space-forward-refresh-token",
                "expires_at": (chrono::Utc::now() + chrono::Duration::hours(1)).to_rfc3339(),
                "scopes": scopes,
                "pds_url": pds_url,
                "issuer": issuer.uri(),
            }))
            .unwrap(),
        ))
        .unwrap();
    let session_resp = app.router.clone().oneshot(session_req).await.unwrap();
    let status = session_resp.status();
    let body = response_json(session_resp).await;
    (client_key, dpop_key, issuer, status, body)
}

async fn register_session(
    app: &TestApp,
    registered: &str,
    granted: &str,
    require_space_consent: bool,
) -> (String, Value, MockServer) {
    let (client_key, dpop_key, issuer, status, body) =
        try_register_session(app, registered, granted, require_space_consent).await;
    assert_eq!(
        status,
        StatusCode::CREATED,
        "session registration failed: {body}"
    );
    (client_key, dpop_key, issuer)
}

fn dpop_request(
    http_verb: &str,
    uri: &str,
    client_key: &str,
    dpop_key: &Value,
    body: Option<&Value>,
) -> Request<Body> {
    let path_only = uri.split('?').next().unwrap_or(uri);
    let request_url = format!("http://127.0.0.1:0{path_only}");
    let proof = generate_dpop_proof(dpop_key, http_verb, &request_url, TOKEN, None)
        .expect("failed to generate DPoP proof");

    let builder = Request::builder()
        .method(http_verb)
        .uri(uri)
        .header("host", "127.0.0.1:0")
        .header("x-client-key", client_key)
        .header("authorization", format!("DPoP {TOKEN}"))
        .header("dpop", proof);
    match body {
        Some(body) => builder
            .header("content-type", "application/json")
            .body(Body::from(serde_json::to_vec(body).unwrap()))
            .unwrap(),
        None => builder.body(Body::empty()).unwrap(),
    }
}

async fn new_app() -> TestApp {
    let mut app = TestApp::new_with_encryption().await;
    app.state.config.public_url = "http://hv.test".into();
    app.rebuild_router();
    enable_spaces(&app).await;
    app
}

/// The answer a PDS with no such method gives, as the reference does.
fn not_implemented() -> ResponseTemplate {
    ResponseTemplate::new(501).set_body_json(json!({
        "error": "MethodNotImplemented",
        "message": "Method not implemented",
    }))
}

/// Make the mock PDS say, to anyone, that it has no spaces methods.
async fn pds_without_spaces(app: &TestApp) {
    for nsid in [
        "com.atproto.space.listSpaces",
        "com.atproto.space.zzzProbeControlDoesNotExist",
    ] {
        Mock::given(http_method("GET"))
            .and(path(format!("/pds/{DID}/xrpc/{nsid}")))
            .respond_with(not_implemented())
            .mount(&app.mock_server)
            .await;
    }
}

/// An app on a PDS that says it has no spaces.
async fn app_without_spaces() -> TestApp {
    let app = new_app().await;
    pds_without_spaces(&app).await;
    app
}

/// A space HappyView hosts, with the user as its authority and creator.
async fn seed_space(app: &TestApp) -> Space {
    let now = now_rfc3339();
    let space = Space {
        id: uuid::Uuid::new_v4().to_string(),
        did: DID.into(),
        authority_did: DID.into(),
        creator_did: DID.into(),
        type_nsid: SPACE_TYPE.into(),
        skey: "main".into(),
        display_name: None,
        description: None,
        read_policy: Policy::MemberList,
        write_policy: Policy::MemberList,
        app_access: AppAccess::Open,
        config: SpaceConfig::default(),
        revision: None,
        created_at: now.clone(),
        updated_at: now,
    };
    spaces_db::create_space(&app.state.db, app.state.db_backend, &space)
        .await
        .expect("seed space");
    space
}

fn space_uri() -> String {
    format!("at:space/{DID}/{SPACE_TYPE}/main")
}

async fn create(app: &TestApp, client_key: &str, dpop_key: &Value) -> (StatusCode, Value) {
    let body = json!({
        "space": space_uri(),
        "repo": DID,
        "collection": "com.example.photo",
        "record": { "$type": "com.example.photo", "text": "hi" },
    });
    let resp = app
        .router
        .clone()
        .oneshot(dpop_request(
            "POST",
            "/xrpc/com.atproto.space.createRecord",
            client_key,
            dpop_key,
            Some(&body),
        ))
        .await
        .unwrap();
    let status = resp.status();
    (status, response_json(resp).await)
}

async fn set_consent(app: &TestApp, client_key: &str, required: bool) {
    happyview::db::query(&happyview::db::adapt_sql(
        "UPDATE happyview_api_clients SET require_space_consent = ? WHERE client_key = ?",
        app.state.db_backend,
    ))
    .bind(i32::from(required))
    .bind(client_key)
    .execute(&app.state.db)
    .await
    .unwrap();
}

/// The operator's own app reaches the user's polyfill repo with the scopes it
/// registered, though the PDS granted none.
#[tokio::test]
#[serial]
async fn an_own_app_writes_to_a_polyfill_repo_without_a_granted_space_scope() {
    common::require_db!();
    let app = app_without_spaces().await;
    seed_space(&app).await;
    let (client_key, dpop_key, _issuer) = register_session(&app, REGISTERED, GRANTED, false).await;

    let (status, body) = create(&app, &client_key, &dpop_key).await;
    assert!(status.is_success(), "{status}: {body}");
}

/// The relaxed path is bounded by what the session registered: a space type
/// it didn't register isn't reached.
#[tokio::test]
#[serial]
async fn an_own_app_is_bounded_by_its_registered_scopes() {
    common::require_db!();
    let app = app_without_spaces().await;
    seed_space(&app).await;
    let (client_key, dpop_key, _issuer) = register_session(
        &app,
        "atproto transition:generic space:com.example.other?authority=*&collection=*",
        GRANTED,
        false,
    )
    .await;

    let (status, body) = create(&app, &client_key, &dpop_key).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
    assert_ne!(body["error"], "SpaceConsentRequired", "{body}");
}

/// Any other app can't register a space scope its user's PDS didn't grant
/// without the permission set, and is told how to ask for it.
#[tokio::test]
#[serial]
async fn a_third_party_app_without_the_permission_set_is_told_to_ask_for_it() {
    common::require_db!();
    let app = app_without_spaces().await;
    seed_space(&app).await;
    let (_, _, _issuer, status, body) = try_register_session(&app, REGISTERED, GRANTED, true).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
    assert_eq!(body["error"], "SpaceConsentRequired", "{body}");
    assert!(
        body["message"]
            .as_str()
            .unwrap_or_default()
            .contains(POLYFILL_INCLUDE),
        "{body}"
    );
}

/// With the permission set granted for this instance, a third-party app
/// reaches the polyfill repo.
#[tokio::test]
#[serial]
async fn a_third_party_app_with_the_permission_set_writes() {
    common::require_db!();
    let app = app_without_spaces().await;
    seed_space(&app).await;
    let registered = format!("{REGISTERED} {POLYFILL_INCLUDE}");
    let granted = format!("{GRANTED} {POLYFILL_GRANT}");
    let (client_key, dpop_key, _issuer) = register_session(&app, &registered, &granted, true).await;

    let (status, body) = create(&app, &client_key, &dpop_key).await;
    assert!(status.is_success(), "{status}: {body}");
}

/// Requiring consent of an app that didn't need it takes the polyfill path
/// from its sessions until their users sign in again, with an error the app
/// can act on.
#[tokio::test]
#[serial]
async fn requiring_consent_stops_existing_sessions_with_a_distinct_error() {
    common::require_db!();
    let app = app_without_spaces().await;
    seed_space(&app).await;
    let (client_key, dpop_key, _issuer) = register_session(&app, REGISTERED, GRANTED, false).await;
    let (status, _) = create(&app, &client_key, &dpop_key).await;
    assert!(status.is_success());

    set_consent(&app, &client_key, true).await;
    let (status, body) = create(&app, &client_key, &dpop_key).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
    assert_eq!(body["error"], "SpaceConsentRequired", "{body}");
}

/// Once the repo has moved to the user's PDS, only a real grant counts.
#[tokio::test]
#[serial]
async fn a_native_repo_gets_no_polyfill_access() {
    common::require_db!();
    let app = app_without_spaces().await;
    let space = seed_space(&app).await;
    let (client_key, dpop_key, _issuer) = register_session(&app, REGISTERED, GRANTED, false).await;

    let mut conn = app.state.db.acquire().await.unwrap();
    let mut st =
        spaces_db::get_or_create_repo_state(&mut conn, app.state.db_backend, &space.id, DID)
            .await
            .unwrap();
    st.host_mode = happyview::spaces::host_mode::HostMode::Native;
    spaces_db::update_repo_state(&mut *conn, app.state.db_backend, &st)
        .await
        .unwrap();
    drop(conn);

    let (status, body) = create(&app, &client_key, &dpop_key).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
    assert_ne!(body["error"], "SpaceConsentRequired", "{body}");
}

/// A PDS that serves spaces can grant `space:` itself, so registering one it
/// didn't grant is refused as before, whatever the app.
#[tokio::test]
#[serial]
async fn a_pds_with_spaces_must_grant_the_scope_itself() {
    common::require_db!();
    let app = new_app().await;
    seed_space(&app).await;
    // The probe: the auth-gated method answers 401, a method that can't
    // exist answers 400.
    Mock::given(http_method("GET"))
        .and(path(format!(
            "/pds/{DID}/xrpc/com.atproto.space.listSpaces"
        )))
        .respond_with(ResponseTemplate::new(401))
        .mount(&app.mock_server)
        .await;
    Mock::given(http_method("GET"))
        .and(path(format!(
            "/pds/{DID}/xrpc/com.atproto.space.zzzProbeControlDoesNotExist"
        )))
        .respond_with(ResponseTemplate::new(400))
        .mount(&app.mock_server)
        .await;

    let (_, _, _issuer, status, body) =
        try_register_session(&app, REGISTERED, GRANTED, false).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert!(
        body["error"]
            .as_str()
            .unwrap_or_default()
            .contains("did not grant"),
        "{body}"
    );
}

/// Make the mock PDS answer every spaces call alike, with `401`, as a PDS that
/// demands sign-in for any unknown path does: that says nothing about spaces.
async fn pds_answers_everything_with_401(app: &TestApp) {
    for nsid in [
        "com.atproto.space.listSpaces",
        "com.atproto.space.zzzProbeControlDoesNotExist",
    ] {
        Mock::given(http_method("GET"))
            .and(path(format!("/pds/{DID}/xrpc/{nsid}")))
            .respond_with(
                ResponseTemplate::new(401).set_body_json(json!({ "error": "AuthMissing" })),
            )
            .mount(&app.mock_server)
            .await;
    }
}

/// A PDS whose answers are inconclusive, even to a signed-in call, isn't
/// treated as lacking spaces: registering a space scope it didn't grant is
/// refused as before.
#[tokio::test]
#[serial]
async fn an_inconclusive_pds_gets_no_relaxed_path_at_registration() {
    common::require_db!();
    let app = new_app().await;
    seed_space(&app).await;
    pds_answers_everything_with_401(&app).await;

    let (_, _, _issuer, status, body) =
        try_register_session(&app, REGISTERED, GRANTED, false).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
}

/// Once HappyView no longer knows the PDS lacks spaces, a session registered
/// on the polyfill path loses it, for an own app too.
#[tokio::test]
#[serial]
async fn an_unknown_pds_shuts_the_path_at_request_time() {
    common::require_db!();
    let app = app_without_spaces().await;
    seed_space(&app).await;
    let (client_key, dpop_key, _issuer) = register_session(&app, REGISTERED, GRANTED, false).await;
    let (status, _) = create(&app, &client_key, &dpop_key).await;
    assert!(status.is_success());

    happyview::db::query(&happyview::db::adapt_sql(
        "UPDATE happyview_space_pds_verdicts SET verdict = 'unknown', checked_at = ?",
        app.state.db_backend,
    ))
    .bind(now_rfc3339())
    .execute(&app.state.db)
    .await
    .unwrap();

    let (status, body) = create(&app, &client_key, &dpop_key).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
    assert_ne!(body["error"], "SpaceConsentRequired", "{body}");
}

/// A third-party app whose grant, when next confirmed, no longer holds the
/// permission set loses the path, and is told so.
#[tokio::test]
#[serial]
async fn a_third_party_app_whose_grant_drops_the_set_is_told_to_ask_again() {
    common::require_db!();
    let app = app_without_spaces().await;
    seed_space(&app).await;
    let registered = format!("{REGISTERED} {POLYFILL_INCLUDE}");
    let granted = format!("{GRANTED} {POLYFILL_GRANT}");
    let (client_key, dpop_key, _issuer) = register_session(&app, &registered, &granted, true).await;
    let (status, _) = create(&app, &client_key, &dpop_key).await;
    assert!(status.is_success());

    // The grant as the authorization server next reports it.
    happyview::db::query(&happyview::db::adapt_sql(
        "UPDATE happyview_dpop_sessions SET granted_scope = ?",
        app.state.db_backend,
    ))
    .bind(GRANTED)
    .execute(&app.state.db)
    .await
    .unwrap();

    let (status, body) = create(&app, &client_key, &dpop_key).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
    assert_eq!(body["error"], "SpaceConsentRequired", "{body}");
}

/// A PDS that answers every anonymous call with `401` (as bsky.social does),
/// and a signed-in one with what it has.
async fn pds_answering_only_signed_in(app: &TestApp) {
    Mock::given(http_method("GET"))
        .and(path(format!(
            "/pds/{DID}/xrpc/com.atproto.space.listSpaces"
        )))
        .and(wiremock::matchers::header_regex("authorization", "^DPoP "))
        .respond_with(not_implemented())
        .with_priority(1)
        .mount(&app.mock_server)
        .await;
    pds_answers_everything_with_401(app).await;
}

async fn stored_verdict(app: &TestApp, did: &str) -> Option<String> {
    happyview::db::query_as::<(String,)>(&happyview::db::adapt_sql(
        "SELECT verdict FROM happyview_space_pds_verdicts WHERE pds_endpoint = ? AND did = ?",
        app.state.db_backend,
    ))
    .bind(format!("{}/pds/{DID}", app.mock_server.uri()))
    .bind(did)
    .fetch_optional(&app.state.db)
    .await
    .unwrap()
    .map(|(v,)| v)
}

/// Where only a signed-in call says the methods are missing, that answer
/// opens the path for the user who was told, at registration and at use, and
/// is recorded for that user alone.
#[tokio::test]
#[serial]
async fn a_signed_in_answer_opens_the_path_for_that_user_only() {
    common::require_db!();
    let app = new_app().await;
    seed_space(&app).await;
    pds_answering_only_signed_in(&app).await;

    let (client_key, dpop_key, _issuer) = register_session(&app, REGISTERED, GRANTED, false).await;
    let (status, body) = create(&app, &client_key, &dpop_key).await;
    assert!(status.is_success(), "{status}: {body}");

    assert_eq!(stored_verdict(&app, DID).await.as_deref(), Some("absent"));
    // Nothing PDS-wide was taken from one account's answer.
    assert_eq!(stored_verdict(&app, "").await.as_deref(), Some("unknown"));
}

// ---------------------------------------------------------------------------
// listSpaces: the grant must cover the filter
// ---------------------------------------------------------------------------

/// A PDS that serves spaces, so the session's grant is its authorization
/// server's alone.
async fn pds_with_spaces(app: &TestApp) {
    Mock::given(http_method("GET"))
        .and(path(format!(
            "/pds/{DID}/xrpc/com.atproto.space.listSpaces"
        )))
        .respond_with(ResponseTemplate::new(401))
        .mount(&app.mock_server)
        .await;
    Mock::given(http_method("GET"))
        .and(path(format!(
            "/pds/{DID}/xrpc/com.atproto.space.zzzProbeControlDoesNotExist"
        )))
        .respond_with(ResponseTemplate::new(400))
        .mount(&app.mock_server)
        .await;
}

async fn list_spaces(
    app: &TestApp,
    client_key: &str,
    dpop_key: &Value,
    query: &str,
) -> (StatusCode, Value) {
    let uri = if query.is_empty() {
        "/xrpc/com.atproto.space.listSpaces".to_string()
    } else {
        format!("/xrpc/com.atproto.space.listSpaces?{query}")
    };
    let resp = app
        .router
        .clone()
        .oneshot(dpop_request("GET", &uri, client_key, dpop_key, None))
        .await
        .unwrap();
    let status = resp.status();
    (status, response_json(resp).await)
}

/// The seeded space, with the user on its member list, so it is listed.
async fn seed_listed_space(app: &TestApp) {
    let space = seed_space(app).await;
    spaces_db::add_member(
        &app.state.db,
        app.state.db_backend,
        &SpaceMember {
            id: uuid::Uuid::new_v4().to_string(),
            space_id: space.id,
            did: DID.into(),
            access: MemberAccess::READ,
            is_delegation: false,
            granted_by: Some(DID.into()),
            created_at: now_rfc3339(),
        },
    )
    .await
    .expect("add member");
}

fn listed(body: &Value) -> Vec<String> {
    body["spaces"]
        .as_array()
        .map(|spaces| {
            spaces
                .iter()
                .filter_map(|s| s["space"].as_str().map(str::to_string))
                .collect()
        })
        .unwrap_or_default()
}

/// A grant for one space type lists that type, and no wider filter.
#[tokio::test]
#[serial]
async fn list_spaces_checks_the_grant_against_the_type_filter() {
    common::require_db!();
    let app = new_app().await;
    pds_with_spaces(&app).await;
    seed_listed_space(&app).await;
    let (client_key, dpop_key, _issuer) =
        register_session(&app, REGISTERED, REGISTERED, false).await;

    let (status, body) = list_spaces(
        &app,
        &client_key,
        &dpop_key,
        &format!("spaceType={SPACE_TYPE}"),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(listed(&body), [space_uri()], "{body}");

    // The earlier name of the type filter is checked the same way.
    let (status, body) =
        list_spaces(&app, &client_key, &dpop_key, &format!("type={SPACE_TYPE}")).await;
    assert_eq!(status, StatusCode::OK, "{body}");

    let q = format!(
        "spaceType={SPACE_TYPE}&spaceDid={}",
        urlencoding::encode(DID)
    );
    let (status, body) = list_spaces(&app, &client_key, &dpop_key, &q).await;
    assert_eq!(status, StatusCode::OK, "{body}");

    for query in [
        "",
        "spaceType=com.example.other",
        &format!("spaceDid={}", urlencoding::encode(DID)),
    ] {
        let (status, body) = list_spaces(&app, &client_key, &dpop_key, query).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{query}: {body}");
        assert!(listed(&body).is_empty(), "{query}: {body}");
    }
}

/// An unfiltered listing needs `space:*?authority=*`.
#[tokio::test]
#[serial]
async fn list_spaces_without_a_filter_takes_a_grant_for_every_space() {
    common::require_db!();
    let app = new_app().await;
    pds_with_spaces(&app).await;
    seed_listed_space(&app).await;
    let scopes = "atproto transition:generic space:*?authority=*&action=read_self";
    let (client_key, dpop_key, _issuer) = register_session(&app, scopes, scopes, false).await;

    let (status, body) = list_spaces(&app, &client_key, &dpop_key, "").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(listed(&body), [space_uri()], "{body}");
}

/// A grant whose authority defaults to `self` covers a listing filtered to
/// the user's own DID.
#[tokio::test]
#[serial]
async fn list_spaces_with_a_self_grant_takes_the_users_own_did_as_the_filter() {
    common::require_db!();
    let app = new_app().await;
    pds_with_spaces(&app).await;
    seed_listed_space(&app).await;
    let scopes = "atproto transition:generic space:com.example.gallery?action=read_self";
    let (client_key, dpop_key, _issuer) = register_session(&app, scopes, scopes, false).await;

    let own = format!(
        "spaceType={SPACE_TYPE}&spaceDid={}",
        urlencoding::encode(DID)
    );
    let (status, body) = list_spaces(&app, &client_key, &dpop_key, &own).await;
    assert_eq!(status, StatusCode::OK, "{body}");

    let any = format!("spaceType={SPACE_TYPE}");
    let (status, body) = list_spaces(&app, &client_key, &dpop_key, &any).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
}

/// For spaces HappyView holds, the session's registered scopes are checked
/// against the filter in the same way.
#[tokio::test]
#[serial]
async fn list_spaces_on_the_polyfill_path_checks_the_registered_scopes() {
    common::require_db!();
    let app = app_without_spaces().await;
    seed_listed_space(&app).await;
    let (client_key, dpop_key, _issuer) = register_session(&app, REGISTERED, GRANTED, false).await;

    let (status, body) = list_spaces(
        &app,
        &client_key,
        &dpop_key,
        &format!("spaceType={SPACE_TYPE}"),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(listed(&body), [space_uri()], "{body}");

    let (status, body) = list_spaces(&app, &client_key, &dpop_key, "").await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
}

/// A third-party app on the polyfill path needs the permission set to list.
#[tokio::test]
#[serial]
async fn list_spaces_on_the_polyfill_path_asks_a_third_party_app_for_consent() {
    common::require_db!();
    let app = app_without_spaces().await;
    seed_listed_space(&app).await;
    let (client_key, dpop_key, _issuer) = register_session(&app, REGISTERED, GRANTED, false).await;
    set_consent(&app, &client_key, true).await;

    let (status, body) = list_spaces(
        &app,
        &client_key,
        &dpop_key,
        &format!("spaceType={SPACE_TYPE}"),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
    assert_eq!(body["error"], "SpaceConsentRequired", "{body}");
}

/// The earlier alias is checked the same way.
#[tokio::test]
#[serial]
async fn list_spaces_alias_checks_the_grant_against_the_filter() {
    common::require_db!();
    let app = new_app().await;
    pds_with_spaces(&app).await;
    seed_listed_space(&app).await;
    let (client_key, dpop_key, _issuer) =
        register_session(&app, REGISTERED, REGISTERED, false).await;

    for (query, want) in [
        (format!("spaceType={SPACE_TYPE}"), StatusCode::OK),
        (String::new(), StatusCode::FORBIDDEN),
    ] {
        let uri = format!("/xrpc/dev.happyview.space.listSpaces?{query}");
        let resp = app
            .router
            .clone()
            .oneshot(dpop_request("GET", &uri, &client_key, &dpop_key, None))
            .await
            .unwrap();
        assert_eq!(resp.status(), want, "{query}");
    }
}

/// Naming another account's spaces with `did` takes a super admin signed in to
/// HappyView directly; an app's session can't, whoever it signs in.
#[tokio::test]
#[serial]
async fn list_spaces_names_another_account_only_on_a_first_party_session() {
    common::require_db!();
    let app = new_app().await;
    pds_with_spaces(&app).await;
    seed_listed_space(&app).await;
    happyview::db::query(&happyview::db::adapt_sql(
        "INSERT INTO happyview_users (id, did, is_super, created_at) VALUES (?, ?, 1, ?)",
        app.state.db_backend,
    ))
    .bind(uuid::Uuid::new_v4().to_string())
    .bind(DID)
    .bind(now_rfc3339())
    .execute(&app.state.db)
    .await
    .unwrap();
    let scopes = "atproto transition:generic space:*?authority=*&action=read_self";
    let (client_key, dpop_key, _issuer) = register_session(&app, scopes, scopes, false).await;

    for method in [
        "com.atproto.space.listSpaces",
        "dev.happyview.space.listSpaces",
    ] {
        let call = |query: String| {
            app.router.clone().oneshot(dpop_request(
                "GET",
                &format!("/xrpc/{method}?{query}"),
                &client_key,
                &dpop_key,
                None,
            ))
        };
        let resp = call("did=did%3Aplc%3Asomeoneelse".into()).await.unwrap();
        assert_eq!(resp.status(), StatusCode::FORBIDDEN, "{method}");
        let body = response_json(resp).await;
        assert!(
            body["error"]
                .as_str()
                .unwrap_or_default()
                .contains("lists only the caller's own spaces"),
            "{method}: {body}"
        );
        // Naming oneself is still the caller's own listing.
        let resp = call(format!("did={}", urlencoding::encode(DID)))
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK, "{method}");
        let resp = call(String::new()).await.unwrap();
        assert_eq!(resp.status(), StatusCode::OK, "{method}");
    }
}
