//! Every timestamp the admin API returns is an RFC 3339 instant with a zone
//! (HAP-587). Stored values aren't all in that form: a SQLite
//! `datetime('now')` default has no zone, and a Postgres column converted from
//! `TIMESTAMPTZ` holds `2026-12-01 15:37:20.123456+00`. A browser reads a
//! zoneless time as local time, so "updated" showed hours off "created".

mod common;

use axum::body::Body;
use axum::http::Method;
use http_body_util::BodyExt;
use serde_json::{Value, json};
use serial_test::serial;
use tower::ServiceExt;

use common::app::TestApp;

async fn send(app: &TestApp, method: Method, uri: &str, body: Option<Value>) -> (u16, Value) {
    let mut req = app.authed_request().method(method).uri(uri);
    let body = match body {
        Some(body) => {
            req = req.header("content-type", "application/json");
            Body::from(serde_json::to_vec(&body).unwrap())
        }
        None => Body::empty(),
    };
    let resp = app
        .router
        .clone()
        .oneshot(req.body(body).unwrap())
        .await
        .unwrap();
    let status = resp.status().as_u16();
    let bytes = resp.into_body().collect().await.unwrap().to_bytes();
    (
        status,
        serde_json::from_slice(&bytes).unwrap_or(Value::Null),
    )
}

/// Every string under a key ending in `_at`, with its path. Record and event
/// bodies are someone else's data, so they're left out.
fn timestamps(value: &Value, path: &str, out: &mut Vec<(String, String)>) {
    match value {
        Value::Object(map) => {
            for (key, v) in map {
                if matches!(key.as_str(), "record" | "detail" | "lexicon_json" | "value") {
                    continue;
                }
                let here = format!("{path}.{key}");
                match v {
                    Value::String(s) if key.ends_with("_at") => out.push((here, s.clone())),
                    _ => timestamps(v, &here, out),
                }
            }
        }
        Value::Array(items) => {
            for (i, v) in items.iter().enumerate() {
                timestamps(v, &format!("{path}[{i}]"), out);
            }
        }
        _ => {}
    }
}

fn is_rfc3339_utc(s: &str) -> bool {
    s.as_bytes().get(10) == Some(&b'T')
        && s.ends_with('Z')
        && chrono::DateTime::parse_from_rfc3339(s).is_ok()
}

/// Stored timestamps in each database's other formats come back from the
/// admin listings as RFC 3339 in UTC.
#[tokio::test]
#[serial]
async fn admin_listings_return_every_timestamp_with_a_zone() {
    common::require_db!();
    let app = TestApp::new().await;

    // Something in each listing.
    let (status, _) = send(
        &app,
        Method::POST,
        "/admin/api-keys",
        Some(json!({ "name": "ts", "permissions": ["lexicons:read"] })),
    )
    .await;
    assert_eq!(status, 201);
    let (status, _) = send(
        &app,
        Method::POST,
        "/admin/api-clients",
        Some(json!({
            "name": "ts",
            "client_id_url": "https://ts.example.com/oauth-client-metadata.json",
            "client_uri": "https://ts.example.com",
            "redirect_uris": ["https://ts.example.com/callback"],
        })),
    )
    .await;
    assert_eq!(status, 201);
    // Saved without an updated_at, which SQLite fills with datetime('now').
    let (status, _) = send(
        &app,
        Method::POST,
        "/admin/script-variables",
        Some(json!({ "key": "TS_VAR", "value": "v" })),
    )
    .await;
    assert!(status < 300, "{status}");
    let (status, _) = send(
        &app,
        Method::POST,
        "/admin/lexicons",
        Some(json!({ "lexicon_json": common::fixtures::list_games_query_lexicon() })),
    )
    .await;
    assert!(status < 300, "{status}");
    happyview::db::query(&happyview::db::adapt_sql(
        "INSERT INTO happyview_jobs (id, job_type, status, input, created_by, created_at) \
         VALUES ('ts-job', 'test.ts', 'pending', '{}', 'did:plc:ts', ?)",
        app.state.db_backend,
    ))
    .bind(happyview::db::now_rfc3339())
    .execute(&app.state.db)
    .await
    .unwrap();

    // Each of the two other stored forms in turn, in every column.
    let mut checked = 0;
    for stored in ["2026-12-01 15:37:20", "2026-12-01 15:37:20.123456+00"] {
        for (table, columns) in [
            ("happyview_users", &["created_at"][..]),
            ("happyview_api_keys", &["created_at", "last_used_at"]),
            ("happyview_api_clients", &["created_at", "updated_at"]),
            ("happyview_script_variables", &["created_at", "updated_at"]),
            ("happyview_lexicons", &["created_at", "updated_at"]),
            ("happyview_jobs", &["created_at", "started_at"]),
        ] {
            for column in columns {
                // Optional columns too, so a set Option is checked.
                let sql = happyview::db::adapt_sql(
                    &format!("UPDATE {table} SET {column} = ?"),
                    app.state.db_backend,
                );
                happyview::db::query(&sql)
                    .bind(stored)
                    .execute(&app.state.db)
                    .await
                    .unwrap();
            }
        }

        for uri in [
            "/admin/users",
            "/admin/api-keys",
            "/admin/api-clients",
            "/admin/script-variables",
            "/admin/lexicons",
            "/admin/jobs",
        ] {
            let (status, body) = send(&app, Method::GET, uri, None).await;
            assert_eq!(status, 200, "{uri}: {body}");
            let mut found = Vec::new();
            timestamps(&body, uri, &mut found);
            assert!(!found.is_empty(), "{uri} returned no timestamps: {body}");
            for (path, value) in found {
                assert!(
                    is_rfc3339_utc(&value),
                    "{path} is {value:?} (stored {stored:?}), not RFC 3339 in UTC"
                );
                checked += 1;
            }
        }
    }
    // Per form: users 1, API keys 2, API clients 2, variables 2, lexicons
    // 2, jobs 2.
    assert!(checked >= 22, "only {checked} timestamps checked");
}
