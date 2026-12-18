mod common;

use serde_json::{Value, json};
use serial_test::serial;
use wiremock::matchers::{method, path};
use wiremock::{Mock, ResponseTemplate};

use common::app::TestApp;

const RECORD: &str = "com.example.plugin.thing";
const QUERY: &str = "com.example.plugin.list";

fn record() -> Value {
    json!({
        "lexicon": 1, "id": RECORD,
        "defs": {"main": {"type": "record", "key": "tid", "record": {"type": "object", "properties": {}}}},
    })
}

fn query() -> Value {
    json!({"lexicon": 1, "id": QUERY, "defs": {"main": {"type": "query"}}})
}

/// Serves a library at `/<id>/manifest.json` shipping `RECORD` and `QUERY`,
/// with `extra` merged into its manifest and `exports` added to its module.
async fn serve(app: &TestApp, id: &str, extra: Value, exports: &str) -> String {
    let mut manifest = json!({
        "id": id, "name": id, "version": "1.0.0", "api_version": "2",
        "plugin_type": "library", "capabilities": [], "wasm_file": "plugin.wasm",
        "lexicons": [record(), query()],
    });
    for (k, v) in extra.as_object().unwrap() {
        manifest[k] = v.clone();
    }
    Mock::given(method("GET"))
        .and(path(format!("/{id}/manifest.json")))
        .respond_with(ResponseTemplate::new(200).set_body_json(manifest))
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

#[tokio::test]
#[serial]
async fn a_plugins_lexicons_come_and_go_with_it() {
    common::require_db!();
    let app = TestApp::new().await;
    let url = serve(&app, "p", json!({}), "").await;

    let (status, body) = app
        .post_json_status("/admin/plugins", json!({ "url": url }))
        .await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(body["lexicons"], json!([RECORD, QUERY]));

    let (status, lexicon) = app
        .get_json_status(&format!("/admin/lexicons/{RECORD}"))
        .await;
    assert_eq!(status, 200, "{lexicon}");
    assert_eq!(lexicon["layer"], "plugin");
    assert_eq!(lexicon["plugin_id"], "p");
    assert_eq!(lexicon["indexed"], true);

    let (status, _) = app.delete_json(&format!("/admin/lexicons/{RECORD}")).await;
    assert_eq!(status, 409);

    let (status, body) = app
        .post_json_status(
            "/admin/lexicons",
            json!({ "lexicon_json": record(), "indexed": false }),
        )
        .await;
    assert_eq!(status, 200, "{body}");
    let lexicon = app.get_json(&format!("/admin/lexicons/{RECORD}")).await;
    assert_eq!(lexicon["indexed"], false);
    assert_eq!(lexicon["layer"], "plugin");

    let mut changed = record();
    changed["description"] = json!("edited");
    let (status, _) = app
        .post_json_status("/admin/lexicons", json!({ "lexicon_json": changed }))
        .await;
    assert_eq!(status, 409);

    let (status, body) = app.delete_json("/admin/plugins/p").await;
    assert_eq!(status, 409, "{body}");
    assert_eq!(body["lexicons"], json!([QUERY, RECORD]));
    assert!(app.state.plugin_registry.get("p").await.is_some());

    let (status, body) = app
        .delete_json(&format!(
            "/admin/plugins/p?keep_lexicons={QUERY}&remove_lexicons={RECORD}"
        ))
        .await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(body["lexicons"]["kept"], json!([QUERY]));
    assert_eq!(body["lexicons"]["removed"], json!([RECORD]));
    assert_eq!(body["delete_records_jobs"][0]["collection"], RECORD);
    assert!(app.state.plugin_registry.get("p").await.is_none());

    let (status, _) = app
        .get_json_status(&format!("/admin/lexicons/{RECORD}"))
        .await;
    assert_eq!(status, 404);
    let kept = app.get_json(&format!("/admin/lexicons/{QUERY}")).await;
    assert_eq!(kept["layer"], "manual");
}

#[tokio::test]
#[serial]
async fn a_plugin_without_lexicons_still_removes_with_204() {
    common::require_db!();
    let app = TestApp::new().await;
    let url = serve(&app, "bare", json!({ "lexicons": [] }), "").await;
    let (status, body) = app
        .post_json_status("/admin/plugins", json!({ "url": url }))
        .await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(body["lexicons"], json!([]));
    let (status, _) = app.delete_json("/admin/plugins/bare").await;
    assert_eq!(status, 204);
}

#[tokio::test]
#[serial]
async fn record_scripts_need_the_handler_export() {
    common::require_db!();
    let app = TestApp::new().await;
    let url = serve(&app, "noexport", json!({ "record_scripts": [RECORD] }), "").await;
    let (status, body) = app
        .post_json_status("/admin/plugins", json!({ "url": url }))
        .await;
    assert_eq!(status, 400, "{body}");
    assert!(body.to_string().contains("handle_record"), "{body}");

    let url = serve(
        &app,
        "withexport",
        json!({ "record_scripts": [RECORD] }),
        "(func (export \"handle_record\") (param i32 i32) (result i64) i64.const 0)",
    )
    .await;
    let (status, body) = app
        .post_json_status("/admin/plugins", json!({ "url": url }))
        .await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(body["record_scripts"], json!([RECORD]));
}
