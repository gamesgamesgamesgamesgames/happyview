mod common;

use serde_json::{Value, json};
use serial_test::serial;
use wiremock::matchers::{method, path, query_param};
use wiremock::{Mock, ResponseTemplate};

use common::app::TestApp;
use happyview::record_proof::fixture::Signer;

const NET: &str = "com.example.net.thing";
const AUTHORITY: &str = "did:plc:netauthority";

fn net() -> Value {
    json!({
        "lexicon": 1, "id": NET,
        "defs": {"main": {"type": "record", "key": "tid", "record": {
            "type": "object", "properties": {"text": {"type": "string"}},
        }}},
    })
}

/// `net()` with an optional field the authority hasn't published.
fn wider() -> Value {
    let mut lexicon = net();
    lexicon["defs"]["main"]["record"]["properties"]["extra"] = json!({"type": "string"});
    lexicon
}

fn record_of(lexicon: &Value) -> Value {
    let mut record = lexicon.clone();
    record["$type"] = json!("com.atproto.lexicon.schema");
    record
}

fn cid_of(lexicon: &Value) -> String {
    happyview::cid_verify::compute_record_cid(&record_of(lexicon))
        .unwrap()
        .to_string()
}

fn signer() -> Signer {
    Signer::new(9)
}

fn answer_for_authority(app: &TestApp) {
    app.state
        .lexicon_authorities
        .fix(NET, signer().authority(AUTHORITY, &app.mock_server.uri()));
}

/// `NET`'s record as its authority publishes `lexicon`, with its proof.
fn proven(lexicon: &Value) -> ResponseTemplate {
    ResponseTemplate::new(200).set_body_bytes(signer().lexicon_car(AUTHORITY, &record_of(lexicon)))
}

/// Has the mock server answer for `NET`'s authority, publishing `lexicon`.
async fn publish(app: &TestApp, lexicon: Value) {
    answer_for_authority(app);
    Mock::given(method("GET"))
        .and(path("/xrpc/com.atproto.sync.getRecord"))
        .and(query_param("rkey", NET))
        .respond_with(proven(&lexicon))
        .mount(&app.mock_server)
        .await;
}

/// Has `NET`'s authority answer, but its record can't be fetched.
async fn unreachable(app: &TestApp) {
    answer_for_authority(app);
    Mock::given(method("GET"))
        .and(path("/xrpc/com.atproto.sync.getRecord"))
        .respond_with(ResponseTemplate::new(502))
        .mount(&app.mock_server)
        .await;
}

/// Serves a library at `/<id>/manifest.json` with `manifest` merged in.
async fn serve(app: &TestApp, id: &str, manifest: Value, exports: &str) -> String {
    let mut full = json!({
        "id": id, "name": id, "version": "1.0.0", "api_version": "2",
        "plugin_type": "library", "capabilities": [], "wasm_file": "plugin.wasm",
    });
    for (k, v) in manifest.as_object().unwrap() {
        full[k] = v.clone();
    }
    Mock::given(method("GET"))
        .and(path(format!("/{id}/manifest.json")))
        .respond_with(ResponseTemplate::new(200).set_body_json(full))
        .mount(&app.mock_server)
        .await;
    let wasm = wat::parse_str(format!(
        "(module (memory (export \"memory\") 1) \
         (func (export \"alloc\") (param i32) (result i32) i32.const 8) \
         (func (export \"dealloc\") (param i32 i32)) {exports})"
    ))
    .unwrap();
    Mock::given(method("GET"))
        .and(path(format!("/{id}/plugin.wasm")))
        .respond_with(ResponseTemplate::new(200).set_body_raw(wasm, "application/wasm"))
        .mount(&app.mock_server)
        .await;
    format!("{}/{id}/manifest.json", app.mock_server.uri())
}

async fn preview(app: &TestApp, url: &str) -> Value {
    let (status, preview) = app
        .post_json_status("/admin/plugins/preview", json!({ "url": url }))
        .await;
    assert_eq!(status, 200, "{preview}");
    preview
}

/// A body adding `url` that accepts everything its preview shows.
fn acceptance(url: &str, preview: &Value) -> Value {
    let declared = preview["capabilities"]["declared"].as_array().unwrap();
    let collections: serde_json::Map<String, Value> = declared
        .iter()
        .filter_map(|c| {
            Some((
                c["name"].as_str()?.to_string(),
                c.get("collections")?.clone(),
            ))
        })
        .collect();
    let lexicons: Vec<Value> = preview["lexicons"]
        .as_array()
        .unwrap()
        .iter()
        .map(|l| l["id"].clone())
        .chain(
            preview["network_lexicons"]
                .as_array()
                .into_iter()
                .flatten()
                .map(|l| l["nsid"].clone()),
        )
        .collect();
    json!({
        "url": url,
        "accepted_capabilities": declared.iter().map(|c| c["name"].clone()).collect::<Vec<_>>(),
        "accepted_collections": collections,
        "accepted_lexicons": lexicons,
    })
}

async fn install(app: &TestApp, url: &str) -> (u16, Value) {
    let preview = preview(app, url).await;
    let (status, body) = app
        .post_json_status("/admin/plugins", acceptance(url, &preview))
        .await;
    (status, body)
}

#[tokio::test]
#[serial]
async fn a_declared_lexicon_is_tracked_from_its_authority() {
    common::require_db!();
    let app = TestApp::new().await;
    publish(&app, net()).await;
    let url = serve(
        &app,
        "p",
        json!({ "network_lexicons": [{ "nsid": NET }] }),
        "",
    )
    .await;

    let preview = preview(&app, &url).await;
    let declared = &preview["network_lexicons"][0];
    assert_eq!(declared["nsid"], NET, "{preview}");
    assert_eq!(declared["authority_did"], AUTHORITY);
    assert_eq!(declared["cid"], cid_of(&net()));
    assert_eq!(declared["bundled"], false);
    assert!(declared.get("problem").is_none(), "{declared}");

    let without = json!({ "url": url, "accepted_capabilities": [], "accepted_lexicons": [] });
    let (status, body) = app.post_json_status("/admin/plugins", without).await;
    assert_eq!(status, 400, "a declared lexicon needs consent: {body}");

    let (status, body) = install(&app, &url).await;
    assert_eq!(status, 200, "{body}");
    let lexicon = app.get_json(&format!("/admin/lexicons/{NET}")).await;
    assert_eq!(lexicon["layer"], "network", "{lexicon}");
    assert_eq!(lexicon["authority_did"], AUTHORITY);
    assert_eq!(lexicon["lexicon_json"], record_of(&net()));
    assert_eq!(lexicon["declared_by"], json!(["p"]));
}

#[tokio::test]
#[serial]
async fn a_pinned_cid_must_match_what_the_authority_publishes() {
    common::require_db!();
    let app = TestApp::new().await;
    publish(&app, net()).await;
    let stale = serve(
        &app,
        "stale",
        json!({ "network_lexicons": [{ "nsid": NET, "cid": cid_of(&wider()) }] }),
        "",
    )
    .await;
    let preview_body = preview(&app, &stale).await;
    let problem = preview_body["network_lexicons"][0]["problem"]
        .as_str()
        .unwrap();
    assert!(problem.contains("pinned"), "{problem}");
    let (status, body) = install(&app, &stale).await;
    assert_eq!(status, 400, "{body}");
    assert!(app.state.plugin_registry.get("stale").await.is_none());

    let pinned = serve(
        &app,
        "pinned",
        json!({ "network_lexicons": [{ "nsid": NET, "cid": cid_of(&net()) }] }),
        "",
    )
    .await;
    let (status, body) = install(&app, &pinned).await;
    assert_eq!(status, 200, "{body}");
}

#[tokio::test]
#[serial]
async fn an_unreachable_authority_needs_a_shipped_copy() {
    common::require_db!();
    let app = TestApp::new().await;
    unreachable(&app).await;
    let bare = serve(
        &app,
        "bare",
        json!({ "network_lexicons": [{ "nsid": NET }] }),
        "",
    )
    .await;
    let (status, body) = install(&app, &bare).await;
    assert_eq!(status, 400, "{body}");
    assert!(body.to_string().contains("ships no copy"), "{body}");

    let bundled = serve(
        &app,
        "bundled",
        json!({ "network_lexicons": [{ "nsid": NET }], "lexicons": [net()] }),
        "",
    )
    .await;
    let (status, body) = install(&app, &bundled).await;
    assert_eq!(status, 200, "{body}");
    let lexicon = app.get_json(&format!("/admin/lexicons/{NET}")).await;
    assert_eq!(lexicon["layer"], "plugin", "{lexicon}");
    assert_eq!(lexicon["plugin_id"], "bundled");
}

#[tokio::test]
#[serial]
async fn a_shipped_fallback_must_be_one_the_authoritys_copy_serves() {
    common::require_db!();
    let app = TestApp::new().await;
    publish(&app, net()).await;
    let ahead = serve(
        &app,
        "ahead",
        json!({ "network_lexicons": [{ "nsid": NET }], "lexicons": [wider()] }),
        "",
    )
    .await;
    let (status, body) = install(&app, &ahead).await;
    assert_eq!(status, 400, "{body}");

    let behind = serve(
        &app,
        "behind",
        json!({ "network_lexicons": [{ "nsid": NET }], "lexicons": [net()] }),
        "",
    )
    .await;
    let (status, body) = install(&app, &behind).await;
    assert_eq!(status, 200, "{body}");
    let lexicon = app.get_json(&format!("/admin/lexicons/{NET}")).await;
    assert_eq!(
        lexicon["layer"], "network",
        "the authority's copy is used: {lexicon}"
    );
}

#[tokio::test]
#[serial]
async fn a_declared_lexicon_stays_while_its_plugin_is_installed() {
    common::require_db!();
    let app = TestApp::new().await;
    publish(&app, net()).await;
    let url = serve(
        &app,
        "p",
        json!({ "network_lexicons": [{ "nsid": NET }] }),
        "",
    )
    .await;
    let (status, body) = install(&app, &url).await;
    assert_eq!(status, 200, "{body}");

    for path in [
        format!("/admin/lexicons/{NET}"),
        format!("/admin/network-lexicons/{NET}"),
    ] {
        let (status, body) = app.delete_json(&path).await;
        assert_eq!(status, 409, "{path}: {body}");
        assert_eq!(body["error"], "LexiconClaimed");
        assert_eq!(body["claims"][0]["plugin_id"], "p");
    }

    let (status, body) = app
        .post_json_status("/admin/lexicons", json!({ "lexicon_json": wider() }))
        .await;
    assert_eq!(status, 409, "{body}");

    Mock::given(method("GET"))
        .and(path("/xrpc/com.atproto.sync.getRecord"))
        .respond_with(
            ResponseTemplate::new(400).set_body_json(json!({ "error": "RecordNotFound" })),
        )
        .with_priority(1)
        .mount(&app.mock_server)
        .await;
    let event = happyview::record_handler::RecordEvent {
        did: AUTHORITY.into(),
        collection: "com.atproto.lexicon.schema".into(),
        rkey: NET.into(),
        action: "delete".into(),
        record: None,
        cid: None,
        rev: None,
    };
    assert_eq!(
        happyview::record_handler::handle_record_event(&app.state, &event).await,
        happyview::record_handler::RecordOutcome::SchemaEvent
    );
    let lexicon = app.get_json(&format!("/admin/lexicons/{NET}")).await;
    assert_eq!(lexicon["pending_update"]["kind"], "delete", "{lexicon}");
    assert_eq!(lexicon["pending_update"]["plugins"], json!(["p"]));
}

#[tokio::test]
#[serial]
async fn a_record_script_for_a_declared_lexicon_runs_as_shipped() {
    common::require_db!();
    let app = TestApp::new().await;
    publish(&app, net()).await;
    let url = serve(
        &app,
        "p",
        json!({
            "network_lexicons": [{ "nsid": NET }],
            "record_scripts": [NET],
            "capabilities": ["record_scripts:shipped"],
        }),
        "(func (export \"handle_record\") (param i32 i32) (result i64) i64.const 0)",
    )
    .await;
    let (status, body) = install(&app, &url).await;
    assert_eq!(status, 200, "{body}");
}

#[tokio::test]
#[serial]
async fn declaring_network_lexicons_needs_lexicons_create() {
    common::require_db!();
    let app = TestApp::new().await;
    publish(&app, net()).await;
    let url = serve(
        &app,
        "p",
        json!({ "network_lexicons": [{ "nsid": NET }] }),
        "",
    )
    .await;
    let preview = preview(&app, &url).await;

    let sql = happyview::db::adapt_sql(
        "UPDATE happyview_users SET is_super = 0 WHERE did = ?",
        app.state.db_backend,
    );
    happyview::db::query(&sql)
        .bind(&app.admin_did)
        .execute(&app.state.db)
        .await
        .unwrap();
    for permission in ["plugins:read", "plugins:create"] {
        let sql = happyview::db::adapt_sql(
            "INSERT INTO happyview_user_permissions (user_id, permission, granted_at)
             SELECT id, ?, ? FROM happyview_users WHERE did = ?",
            app.state.db_backend,
        );
        happyview::db::query(&sql)
            .bind(permission)
            .bind("2026-01-01T00:00:00+00:00")
            .bind(&app.admin_did)
            .execute(&app.state.db)
            .await
            .unwrap();
    }
    let (status, body) = app
        .post_json_status("/admin/plugins", acceptance(&url, &preview))
        .await;
    assert_eq!(status, 403, "{body}");
    assert!(app.state.plugin_registry.get("p").await.is_none());
}

#[tokio::test]
#[serial]
async fn a_fallback_follows_the_authority_once_it_can_be_reached() {
    common::require_db!();
    let app = TestApp::new().await;
    unreachable(&app).await;
    let url = serve(
        &app,
        "p",
        json!({ "network_lexicons": [{ "nsid": NET }], "lexicons": [net()] }),
        "",
    )
    .await;
    let (status, body) = install(&app, &url).await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(
        app.get_json(&format!("/admin/lexicons/{NET}")).await["layer"],
        "plugin"
    );

    Mock::given(method("GET"))
        .and(path("/xrpc/com.atproto.sync.getRecord"))
        .and(query_param("rkey", NET))
        .respond_with(proven(&net()))
        .with_priority(1)
        .mount(&app.mock_server)
        .await;
    happyview::plugin::network_lexicons::upgrade_fallbacks(&app.state).await;
    let lexicon = app.get_json(&format!("/admin/lexicons/{NET}")).await;
    assert_eq!(lexicon["layer"], "network", "{lexicon}");
    assert_eq!(lexicon["authority_did"], AUTHORITY);
}

#[tokio::test]
#[serial]
async fn a_declared_record_another_key_signed_is_not_installed() {
    common::require_db!();
    let app = TestApp::new().await;
    answer_for_authority(&app);
    Mock::given(method("GET"))
        .and(path("/xrpc/com.atproto.sync.getRecord"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_bytes(Signer::new(10).lexicon_car(AUTHORITY, &record_of(&net()))),
        )
        .mount(&app.mock_server)
        .await;
    let url = serve(
        &app,
        "p",
        json!({ "network_lexicons": [{ "nsid": NET }] }),
        "",
    )
    .await;
    let (status, body) = install(&app, &url).await;
    assert_eq!(status, 400, "{body}");
    assert!(body.to_string().contains("couldn't be verified"), "{body}");
    let (status, _) = app.get_json_status(&format!("/admin/lexicons/{NET}")).await;
    assert_eq!(status, 404);
}

#[tokio::test]
#[serial]
async fn a_fallback_keeps_its_place_when_the_authority_publishes_another_than_the_pin() {
    common::require_db!();
    let app = TestApp::new().await;
    unreachable(&app).await;
    let url = serve(
        &app,
        "p",
        json!({ "network_lexicons": [{ "nsid": NET, "cid": cid_of(&net()) }], "lexicons": [net()] }),
        "",
    )
    .await;
    let (status, body) = install(&app, &url).await;
    assert_eq!(status, 200, "{body}");

    Mock::given(method("GET"))
        .and(path("/xrpc/com.atproto.sync.getRecord"))
        .and(query_param("rkey", NET))
        .respond_with(proven(&wider()))
        .with_priority(1)
        .mount(&app.mock_server)
        .await;
    happyview::plugin::network_lexicons::upgrade_fallbacks(&app.state).await;
    let lexicon = app.get_json(&format!("/admin/lexicons/{NET}")).await;
    assert_eq!(lexicon["layer"], "plugin", "{lexicon}");
}

fn scripted() -> Value {
    json!({
        "network_lexicons": [{ "nsid": NET }],
        "record_scripts": [NET],
        "capabilities": ["record_scripts:shipped"],
    })
}

const HANDLE_RECORD: &str =
    "(func (export \"handle_record\") (param i32 i32) (result i64) i64.const 0)";

#[tokio::test]
#[serial]
async fn a_record_script_for_a_lexicon_already_tracked_here_is_a_named_one() {
    common::require_db!();
    let app = TestApp::new().await;
    publish(&app, net()).await;
    app.state
        .lexicons
        .put_network(
            &app.state.db,
            app.state.db_backend,
            NET,
            happyview::catalog::LexiconWrite {
                lexicon_json: record_of(&net()),
                backfill: false,
                token_cost: None,
                authority_did: Some(AUTHORITY.into()),
                indexed: true,
                rate_limited: true,
            },
        )
        .await
        .unwrap();
    let url = serve(&app, "p", scripted(), HANDLE_RECORD).await;
    let (status, body) = app
        .post_json_status("/admin/plugins/preview", json!({ "url": url }))
        .await;
    assert_eq!(status, 400, "{body}");
    assert!(body.to_string().contains("record_scripts:named"), "{body}");
}

#[tokio::test]
#[serial]
async fn a_record_script_for_a_lexicon_its_declaration_tracked_stays_shipped() {
    common::require_db!();
    let app = TestApp::new().await;
    publish(&app, net()).await;
    let url = serve(&app, "p", scripted(), HANDLE_RECORD).await;
    let (status, body) = install(&app, &url).await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(app.state.lexicons.declared_by(NET).as_deref(), Some("p"));

    let preview = preview(&app, &url).await;
    let (status, body) = app
        .post_json_status("/admin/plugins/p/reload", acceptance(&url, &preview))
        .await;
    assert_eq!(status, 200, "{body}");

    let other = serve(&app, "q", scripted(), HANDLE_RECORD).await;
    let (status, body) = app
        .post_json_status("/admin/plugins/preview", json!({ "url": other }))
        .await;
    assert_eq!(status, 400, "{body}");
    assert!(body.to_string().contains("record_scripts:named"), "{body}");
}

#[tokio::test]
#[serial]
async fn a_record_script_is_named_again_once_its_declaring_plugin_is_reinstalled() {
    common::require_db!();
    let app = TestApp::new().await;
    publish(&app, net()).await;
    let url = serve(&app, "p", scripted(), HANDLE_RECORD).await;
    let (status, body) = install(&app, &url).await;
    assert_eq!(status, 200, "{body}");

    let (status, body) = app.delete_json("/admin/plugins/p").await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(body["network_lexicons_tracked"], json!([NET]));
    assert_eq!(app.state.lexicons.declared_by(NET), None);
    let fresh = happyview::catalog::LexiconCatalog::detached();
    fresh.load_from_db(&app.state.db).await.unwrap();
    assert_eq!(fresh.declared_by(NET), None, "cleared in the table too");

    let (status, body) = app
        .post_json_status("/admin/plugins/preview", json!({ "url": url }))
        .await;
    assert_eq!(status, 400, "{body}");
    assert!(body.to_string().contains("record_scripts:named"), "{body}");
}

#[tokio::test]
#[serial]
async fn a_preview_no_longer_holds_once_the_authority_publishes_another_document() {
    common::require_db!();
    let app = TestApp::new().await;
    publish(&app, net()).await;
    let url = serve(
        &app,
        "p",
        json!({ "network_lexicons": [{ "nsid": NET }] }),
        "",
    )
    .await;
    let preview = preview(&app, &url).await;

    Mock::given(method("GET"))
        .and(path("/xrpc/com.atproto.sync.getRecord"))
        .and(query_param("rkey", NET))
        .respond_with(proven(&wider()))
        .with_priority(1)
        .mount(&app.mock_server)
        .await;
    let mut body = acceptance(&url, &preview);
    body["preview_digest"] = preview["preview_digest"].clone();
    let (status, body) = app.post_json_status("/admin/plugins", body).await;
    assert_eq!(status, 409, "{body}");
    assert!(app.state.lexicons.get_network(NET).await.is_none());
}

#[tokio::test]
#[serial]
async fn an_authority_whose_did_document_is_slow_is_given_up_on() {
    common::require_db!();
    let app = TestApp::new().await;
    let slow = "did:plc:slowauthority";
    app.state.lexicon_authorities.fix_did(NET, slow);
    app.state
        .lexicon_authorities
        .limit_fetches(std::time::Duration::from_millis(200));
    Mock::given(method("GET"))
        .and(path(format!("/{slow}")))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_json(json!({ "id": slow }))
                .set_delay(std::time::Duration::from_secs(5)),
        )
        .mount(&app.mock_server)
        .await;

    let started = std::time::Instant::now();
    let (status, body) = app
        .post_json_status("/admin/network-lexicons", json!({ "nsid": NET }))
        .await;
    assert_eq!(status, 502, "{body}");
    assert!(body.to_string().contains("took too long"), "{body}");
    assert!(started.elapsed() < std::time::Duration::from_secs(2));
    assert!(app.state.lexicons.get_network(NET).await.is_none());
}
