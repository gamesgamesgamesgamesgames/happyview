//! The clients HappyView seeds itself: hpy and the HappyView MCP. Both are
//! public native clients that can't be changed, and neither appears in
//! `GET /admin/api-clients`, its count in `GET /admin/stats/counts`, or the
//! `api_clients` limit.

mod common;

use axum::body::Body;
use axum::http::StatusCode;
use happyview::auth::{admin_scope, cli_client, mcp_client};
use serde_json::{Value, json};
use serial_test::serial;
use tower::ServiceExt;

async fn seed_both(app: &common::app::TestApp) {
    cli_client::seed(&app.state.db, app.state.db_backend)
        .await
        .unwrap();
    mcp_client::seed(&app.state.db, app.state.db_backend)
        .await
        .unwrap();
}

#[tokio::test]
#[serial]
async fn seeding_twice_restores_the_mcp_client() {
    common::require_db!();
    let app = common::app::TestApp::new().await;
    let db = &app.state.db;
    let backend = app.state.db_backend;

    mcp_client::seed(db, backend).await.unwrap();
    happyview::db::query(&happyview::db::adapt_sql(
        "UPDATE happyview_api_clients SET is_active = 0, scopes = 'atproto', created_by = 'did:plc:someone' WHERE id = ?",
        backend,
    ))
    .bind(mcp_client::CLIENT_ID)
    .execute(db)
    .await
    .unwrap();
    mcp_client::seed(db, backend).await.unwrap();

    let row: (String, String, String, String, i32, String) = happyview::db::query_as(
        &happyview::db::adapt_sql(
            "SELECT client_key, client_id_url, client_type, scopes, is_active, created_by FROM happyview_api_clients WHERE id = ?",
            backend,
        ),
    )
    .bind(mcp_client::CLIENT_ID)
    .fetch_one(db)
    .await
    .unwrap();
    assert_eq!(
        row,
        (
            mcp_client::CLIENT_KEY.to_string(),
            mcp_client::CLIENT_ID_URL.to_string(),
            "public".to_string(),
            format!("atproto include:{}", admin_scope::PERMISSION_SET),
            1,
            cli_client::BUILT_IN_CREATOR.to_string(),
        )
    );
}

#[tokio::test]
#[serial]
async fn the_mcp_client_cannot_be_edited_or_deleted() {
    common::require_db!();
    let app = common::app::TestApp::new().await;
    seed_both(&app).await;
    let path = format!("/admin/api-clients/{}", mcp_client::CLIENT_ID);

    let mut requests = vec![
        app.authed_request()
            .method("PUT")
            .uri(&path)
            .header("content-type", "application/json")
            .body(Body::from(json!({ "name": "renamed" }).to_string()))
            .unwrap(),
        app.authed_request()
            .method("DELETE")
            .uri(&path)
            .body(Body::empty())
            .unwrap(),
    ];
    for suffix in ["/auth-key", "/auth-key/rotate", "/secrets"] {
        requests.push(
            app.authed_request()
                .method("POST")
                .uri(format!("{path}{suffix}"))
                .header("content-type", "application/json")
                .body(Body::from(json!({ "label": "x" }).to_string()))
                .unwrap(),
        );
    }
    for req in requests {
        let label = format!("{} {}", req.method(), req.uri());
        let resp = app.router.clone().oneshot(req).await.unwrap();
        assert_eq!(resp.status(), StatusCode::CONFLICT, "{label}");
    }
}

#[tokio::test]
#[serial]
async fn built_in_clients_are_left_out_of_the_list_but_found_by_id() {
    common::require_db!();
    let app = common::app::TestApp::new().await;
    seed_both(&app).await;
    let (status, body) = app
        .post_json_status(
            "/admin/api-clients",
            json!({
                "name": "Reader",
                "client_id_url": "https://reader.example/client-metadata.json",
                "client_uri": "https://reader.example",
                "redirect_uris": ["https://reader.example/callback"],
                "client_type": "public",
            }),
        )
        .await;
    assert_eq!(status, 201, "{body}");

    for query in ["", "?q=hpy", "?q=mcp", "?client_type=public", "?limit=10"] {
        let listed = app.get_json(&format!("/admin/api-clients{query}")).await;
        let rows = listed
            .as_array()
            .or_else(|| listed["api_clients"].as_array())
            .unwrap_or_else(|| panic!("{query}: {listed}"));
        let ids: Vec<&str> = rows.iter().filter_map(|c| c["id"].as_str()).collect();
        assert!(
            !ids.contains(&cli_client::CLIENT_ID) && !ids.contains(&mcp_client::CLIENT_ID),
            "{query}: {ids:?}"
        );
        if query.is_empty() {
            assert_eq!(
                rows.iter().map(|c| &c["name"]).collect::<Vec<&Value>>(),
                [&json!("Reader")]
            );
        }
    }

    for (id, key) in [
        (cli_client::CLIENT_ID, cli_client::CLIENT_KEY),
        (mcp_client::CLIENT_ID, mcp_client::CLIENT_KEY),
    ] {
        let (status, body) = app
            .get_json_status(&format!("/admin/api-clients/{id}"))
            .await;
        assert_eq!(status, 200, "{id}: {body}");
        assert_eq!(body["client_key"], key);
    }

    let counts = app.get_json("/admin/stats/counts").await;
    assert_eq!(counts["api_clients"], 1, "{counts}");
}

#[tokio::test]
#[serial]
async fn built_in_clients_do_not_count_against_the_limit() {
    common::require_db!();
    let app = common::app::TestApp::new().await;
    seed_both(&app).await;
    let n = happyview::limits::api_clients_in_use(&app.state.db, app.state.db_backend)
        .await
        .unwrap();
    assert_eq!(n, 0);
}
