//! The dashboard, as an API client every instance that serves it knows.
//!
//! The dashboard signs in in the browser as a public atproto OAuth client
//! whose metadata the instance writes (`dashboard::client_metadata`), and
//! reaches the admin API with the same grant hpy asks for.

use crate::config::Config;
use crate::db::{DatabaseBackend, adapt_sql, now_rfc3339};
use crate::error::AppError;

/// The row's id, fixed so a re-seed finds it.
pub const CLIENT_ID: &str = "builtin-dashboard";

/// Not a secret: a public client's key never is. Published in
/// `/dashboard/dashboard.json`.
pub const CLIENT_KEY: &str = "hvc_dashboard";

const NAME: &str = "HappyView dashboard";

pub const SCOPES: &str = "atproto include:dev.happyview.adminFull";

/// Writes the built-in row for this instance's public URL, restoring any
/// field that has drifted. Runs at every boot, so a changed `PUBLIC_URL` or
/// `BASE_PATH` follows. A headless instance keeps the row, inactive.
pub async fn seed(
    db: &sqlx::AnyPool,
    backend: DatabaseBackend,
    config: &Config,
) -> Result<(), AppError> {
    let now = now_rfc3339();
    let public_url = config.effective_public_url();
    let redirect_uris = serde_json::to_string(&[crate::dashboard::redirect_uri(config)])
        .expect("strings serialise");
    let allowed_origins = serde_json::to_string(&[origin(&public_url)]).expect("strings serialise");
    let active = i32::from(crate::dashboard::serves_own(config));
    let sql = adapt_sql(
        "INSERT INTO happyview_api_clients (id, client_key, client_secret_hash, name, client_id_url, client_uri, redirect_uris, scopes, client_type, allowed_origins, is_active, created_by, created_at, updated_at) \
         VALUES (?, ?, '', ?, ?, ?, ?, ?, 'public', ?, ?, 'happyview', ?, ?) \
         ON CONFLICT (id) DO UPDATE SET client_key = excluded.client_key, client_secret_hash = '', name = excluded.name, \
         client_id_url = excluded.client_id_url, client_uri = excluded.client_uri, redirect_uris = excluded.redirect_uris, \
         scopes = excluded.scopes, client_type = 'public', allowed_origins = excluded.allowed_origins, is_active = excluded.is_active",
        backend,
    );
    crate::db::query(&sql)
        .bind(CLIENT_ID)
        .bind(CLIENT_KEY)
        .bind(NAME)
        .bind(crate::dashboard::client_id(config))
        .bind(public_url.trim_end_matches('/'))
        .bind(&redirect_uris)
        .bind(SCOPES)
        .bind(&allowed_origins)
        .bind(active)
        .bind(&now)
        .bind(&now)
        .execute(db)
        .await
        .map_err(|e| {
            AppError::Internal(format!("failed to seed the dashboard's API client: {e}"))
        })?;
    Ok(())
}

/// `scheme://host[:port]`, which is what a browser sends as `Origin`.
fn origin(url: &str) -> String {
    match url::Url::parse(url) {
        Ok(parsed) => parsed.origin().ascii_serialization(),
        Err(_) => url.trim_end_matches('/').to_string(),
    }
}

/// The admin API's refusal for an attempt to change either built-in row,
/// which the next boot would restore anyway.
pub fn refuse_change(id: &str) -> Result<(), AppError> {
    crate::auth::cli_client::refuse_change(id)?;
    if id == CLIENT_ID {
        return Err(AppError::Conflict(
            "the dashboard's client is built in and cannot be changed or removed".into(),
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_origin_drops_the_path() {
        assert_eq!(origin("https://hv.example/hv"), "https://hv.example");
        assert_eq!(origin("http://127.0.0.1:3000"), "http://127.0.0.1:3000");
    }

    #[test]
    fn both_built_in_clients_are_refused() {
        assert!(refuse_change(CLIENT_ID).is_err());
        assert!(refuse_change(crate::auth::cli_client::CLIENT_ID).is_err());
        assert!(refuse_change("someone-else").is_ok());
    }
}
