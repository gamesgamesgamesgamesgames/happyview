//! The HappyView MCP server, as an API client every instance knows.
//!
//! Like hpy (`auth::cli_client`), it signs in as a public native atproto
//! OAuth client whose metadata is a static document hosted off-instance, so
//! no instance needs setting up before an admin can sign in with it.

use crate::db::{DatabaseBackend, adapt_sql, now_rfc3339};
use crate::error::AppError;

/// The row's id, fixed so a re-seed finds it.
pub const CLIENT_ID: &str = "builtin-happyview-mcp";

/// Not a secret: a public client's key never is.
pub const CLIENT_KEY: &str = "hvc_happyview_mcp";

pub const CLIENT_ID_URL: &str = "https://happyview.dev/oauth/mcp/client-metadata.json";

const CLIENT_URI: &str = "https://happyview.dev";

const NAME: &str = "HappyView MCP";

/// Loopback redirects; RFC 8252 lets the port vary.
const REDIRECT_URIS: &[&str] = &[
    "http://127.0.0.1/oauth/callback",
    "http://[::1]/oauth/callback",
];

const SCOPES: &str = "atproto include:dev.happyview.adminFull";

/// Writes the built-in row, restoring any field that has drifted. Runs at
/// every boot, so new and existing instances alike carry it.
pub async fn seed(db: &sqlx::AnyPool, backend: DatabaseBackend) -> Result<(), AppError> {
    let now = now_rfc3339();
    let redirect_uris = serde_json::to_string(REDIRECT_URIS).expect("static strings serialise");
    let sql = adapt_sql(
        "INSERT INTO happyview_api_clients (id, client_key, client_secret_hash, name, client_id_url, client_uri, redirect_uris, scopes, client_type, allowed_origins, is_active, created_by, created_at, updated_at) \
         VALUES (?, ?, '', ?, ?, ?, ?, ?, 'public', NULL, 1, ?, ?, ?) \
         ON CONFLICT (id) DO UPDATE SET client_key = excluded.client_key, client_secret_hash = '', name = excluded.name, \
         client_id_url = excluded.client_id_url, client_uri = excluded.client_uri, redirect_uris = excluded.redirect_uris, \
         scopes = excluded.scopes, client_type = 'public', allowed_origins = NULL, is_active = 1, created_by = excluded.created_by",
        backend,
    );
    crate::db::query(&sql)
        .bind(CLIENT_ID)
        .bind(CLIENT_KEY)
        .bind(NAME)
        .bind(CLIENT_ID_URL)
        .bind(CLIENT_URI)
        .bind(&redirect_uris)
        .bind(SCOPES)
        .bind(crate::auth::cli_client::BUILT_IN_CREATOR)
        .bind(&now)
        .bind(&now)
        .execute(db)
        .await
        .map_err(|e| {
            AppError::Internal(format!("failed to seed the HappyView MCP API client: {e}"))
        })?;
    Ok(())
}
