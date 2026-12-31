mod api_client_secrets;
pub(crate) mod api_clients;
mod api_keys;
pub(crate) mod auth;
mod database;
mod dead_letters;
pub mod default_plugins;
pub mod default_templates;
mod domains;
mod editor;
mod encryption;
mod events;
mod feature_flags;
mod identity;
pub(crate) mod identity_setup;
mod job_schedules;
mod jobs;
mod labelers;
mod lexicon_publishing;
mod lexicons;
mod linked_repos;
pub mod list_caches;
mod list_params;
mod metrics;
pub(crate) mod network_lexicons;
pub(crate) mod permissions;
mod platform;
mod plugins;
mod project;
mod project_edits;
mod proxy_config;
mod records;
mod script_variables;
mod scripts;
mod service_entries;
mod service_identity;
pub mod settings;
pub(crate) mod space_access;
mod space_handoff;
pub(crate) mod space_identity;
mod spaces;
pub mod spaces_migration;
mod stats;
mod storage;
mod telemetry;
mod templates;
pub(crate) mod types;
mod update_status;
mod users;
mod verification_methods;
mod xrpc_caches;

use axum::Router;
use axum::routing::{delete, get, patch, post, put};

use crate::AppState;

/// Re-exported for [`crate::jobs::native::delete_collection`], which guards on
/// it as well: the admin handlers refuse a request for a collection a shared
/// store serves, and the job refuses one that was already queued.
pub(crate) use lexicons::records_not_locally_deletable;

pub fn admin_routes(state: AppState) -> Router<AppState> {
    // The record source's routes, each behind the admin auth layer. Its
    // router carries its own state, so it joins this one as a stateless one.
    // A source that never started has none. While ingest is paused, they
    // only read.
    let mut source_routes = state.source.admin_routes();
    if source_routes.has_routes() {
        if state.config.ingest.is_paused() {
            source_routes =
                source_routes.route_layer(axum::middleware::from_fn(refuse_while_paused));
        }
        source_routes = source_routes.route_layer(axum::middleware::from_fn_with_state(
            state.clone(),
            auth::require_admin_caller,
        ));
    }
    let source_routes = source_routes.with_state(());
    let audited_read =
        axum::middleware::from_fn_with_state(state.clone(), crate::csrf::audited_read);
    Router::new()
        .merge(source_routes)
        .route(
            "/lexicons",
            post(lexicons::upload_lexicon).get(lexicons::list_lexicons),
        )
        .route(
            "/lexicons/{id}/services",
            get(service_entries::lexicon_services),
        )
        .route(
            "/lexicons/{id}",
            get(lexicons::get_lexicon).delete(lexicons::delete_lexicon),
        )
        .route(
            "/lexicons/{id}/record-count",
            get(lexicons::lexicon_record_count),
        )
        .route("/lexicon-publishing", get(lexicon_publishing::overview))
        .route("/lexicon-publishing/dns", get(lexicon_publishing::dns))
        .route(
            "/lexicon-publishing/dns/{nsid}",
            get(lexicon_publishing::dns_for_lexicon),
        )
        .route(
            "/lexicon-publishing/rules",
            post(lexicon_publishing::create_rule),
        )
        .route(
            "/lexicon-publishing/rules/{id}",
            patch(lexicon_publishing::update_rule).delete(lexicon_publishing::delete_rule),
        )
        .route(
            "/lexicon-publishing/publish",
            post(lexicon_publishing::publish),
        )
        .route(
            "/lexicon-publishing/unpublish",
            post(lexicon_publishing::unpublish),
        )
        .route(
            "/project",
            put(project::put_project).get(project::get_project).layer(
                axum::extract::DefaultBodyLimit::max(
                    crate::project::deploy::bundle::MAX_COMPRESSED_BYTES,
                ),
            ),
        )
        .route("/project/bundles/{sha256}", get(project::get_bundle))
        .route("/stats", get(stats::stats))
        .route("/stats/counts", get(stats::counts))
        .route("/ingest", get(stats::ingest))
        .route(
            "/spaces/migration-status",
            get(spaces_migration::migration_status),
        )
        .route("/spaces", get(spaces::list_spaces))
        .route("/spaces/inspector", get(space_access::inspector_status))
        .route("/spaces/retired-policies", get(spaces::retired_policies))
        .route(
            "/spaces/access-grants",
            get(space_access::list_grants).post(space_access::create_grant),
        )
        .route(
            "/spaces/access-grants/{id}",
            delete(space_access::revoke_grant),
        )
        .route(
            "/spaces/access-grants/{id}/reads",
            get(space_access::grant_reads),
        )
        .route("/spaces/{id}", get(spaces::get_space))
        .route("/spaces/{id}/access", get(spaces::covering_grant))
        .route("/spaces/{id}/convert", post(spaces::convert_space))
        .route(
            "/spaces/identity-settings/{key}",
            axum::routing::put(space_identity::put_setting),
        )
        .route("/spaces/{id}/identity", get(space_identity::get_identity))
        .route(
            "/spaces/{id}/identity/rotation-keys",
            post(space_identity::add_rotation_key),
        )
        .route(
            "/spaces/{id}/identity/operations",
            post(space_identity::submit_operation),
        )
        .route(
            "/spaces/{id}/identity/export-rotation-key",
            post(space_identity::export_rotation_key),
        )
        .route(
            "/spaces/{id}/handoff",
            get(space_handoff::status).post(space_handoff::start),
        )
        .route(
            "/spaces/{id}/handoff/{handoff}/cancel",
            post(space_handoff::cancel),
        )
        .route("/spaces/{id}/undelegate", post(space_handoff::undelegate))
        .route("/spaces/{id}/move/cancel", post(space_handoff::cancel_move))
        .route("/spaces/{id}/move/finish", post(space_handoff::finish_move))
        .route(
            "/spaces/{id}/move/release",
            post(space_handoff::release_move),
        )
        .route(
            "/spaces/{id}/move/abandon",
            post(space_handoff::abandon_move),
        )
        // Each of these records the read it serves, so a cookie only counts
        // on a request from the dashboard itself; see `csrf::audited_read`.
        .route(
            "/spaces/{id}/records",
            get(spaces::list_space_records).layer(audited_read.clone()),
        )
        .route(
            "/spaces/{id}/blob",
            get(spaces::get_space_blob).layer(audited_read.clone()),
        )
        .route("/accounts/{did}/spaces", get(spaces::list_account_spaces))
        .route(
            "/accounts/{did}/access",
            get(spaces::account_covering_grant),
        )
        .route(
            "/accounts/{did}/space-records",
            get(spaces::list_account_space_records).layer(audited_read),
        )
        .route("/jobs", get(jobs::list_jobs))
        .route("/jobs/{id}", get(jobs::get_job))
        .route("/jobs/{id}/cancel", post(jobs::cancel_job))
        .route("/jobs/{id}/pause", post(jobs::pause_job))
        .route("/jobs/{id}/resume", post(jobs::resume_job))
        .route("/jobs/{id}/retry", post(jobs::retry_job))
        .route("/jobs/{id}/logs", get(jobs::list_job_logs))
        .route("/job-schedules", get(job_schedules::list_schedules))
        .route(
            "/job-schedules/{id}",
            get(job_schedules::get_schedule)
                .put(job_schedules::put_schedule)
                .delete(job_schedules::delete_schedule),
        )
        .route(
            "/job-schedules/{id}/pause",
            post(job_schedules::pause_schedule),
        )
        .route(
            "/job-schedules/{id}/resume",
            post(job_schedules::resume_schedule),
        )
        .route("/xrpc-caches", get(xrpc_caches::list_caches))
        .route(
            "/xrpc-caches/{nsid}",
            get(xrpc_caches::get_cache)
                .put(xrpc_caches::put_cache)
                .delete(xrpc_caches::delete_cache),
        )
        .route(
            "/xrpc-caches/{nsid}/refresh",
            post(xrpc_caches::refresh_cache),
        )
        .route(
            "/xrpc-caches/{nsid}/invalidate",
            post(xrpc_caches::invalidate_cache),
        )
        .route(
            "/linked-repos",
            get(linked_repos::list_linked_repos).post(linked_repos::create_linked_repo),
        )
        .route(
            "/linked-repos/{id}",
            delete(linked_repos::delete_linked_repo),
        )
        .route(
            "/linked-repos/{id}/authorize",
            post(linked_repos::authorize_linked_repo),
        )
        .route(
            "/linked-repos/{id}/invite",
            post(linked_repos::invite_linked_repo),
        )
        .route(
            "/linked-repos/{id}/invites",
            get(linked_repos::list_linked_repo_invites),
        )
        .route(
            "/linked-repos/{id}/invites/{invite_id}",
            delete(linked_repos::revoke_linked_repo_invite),
        )
        .route("/events", get(events::list_events))
        .route("/metrics/scripts", get(metrics::scripts))
        .route("/metrics/scripts/{trigger}", get(metrics::script))
        .route("/metrics/ingest", get(metrics::ingest))
        .route("/metrics/delivered", get(metrics::delivered))
        .route("/metrics/xrpc", get(metrics::xrpc))
        .route("/metrics/live", get(metrics::live))
        .route("/events/count", get(events::count_events))
        .route("/events/purge", post(events::purge_events))
        .route("/identity/resolve", get(identity::resolve_identity))
        .route("/users", post(users::create_user).get(users::list_users))
        .route("/users/transfer-super", post(users::transfer_super))
        .route("/platform/super-user", put(platform::set_super_user))
        .route(
            "/users/{id}",
            get(users::get_user).delete(users::delete_user),
        )
        .route("/users/{id}/permissions", patch(users::update_permissions))
        .route(
            "/api-keys",
            post(api_keys::create_api_key).get(api_keys::list_api_keys),
        )
        .route("/api-keys/{id}", delete(api_keys::revoke_api_key))
        .route(
            "/records",
            get(records::list_records).delete(records::delete_record),
        )
        .route("/records/collections", get(records::list_collections))
        .route(
            "/records/collection/reconcile",
            post(records::reconcile_collection),
        )
        .route(
            "/records/collection",
            delete(records::delete_collection_records),
        )
        .route("/database/status", get(database::status))
        .route(
            "/encryption/rotation",
            get(encryption::rotation_status).post(encryption::start_reseal),
        )
        .route(
            "/database/vacuum/schedule",
            post(database::schedule_vacuum).delete(database::cancel_vacuum),
        )
        .route("/storage/retrain", post(storage::retrain))
        .route(
            "/network-lexicons",
            post(network_lexicons::add).get(network_lexicons::list),
        )
        .route(
            "/network-lexicons/resolve/{nsid}",
            get(network_lexicons::resolve),
        )
        .route("/network-lexicons/{nsid}", delete(network_lexicons::remove))
        .route(
            "/network-lexicons/{nsid}/pending",
            post(network_lexicons::decide_pending),
        )
        .route(
            "/script-variables",
            post(script_variables::upsert).get(script_variables::list),
        )
        .route("/script-variables/{key}", delete(script_variables::delete))
        .route("/editor/declarations", get(editor::declarations))
        .route("/scripts", get(scripts::list).post(scripts::upsert))
        .route("/scripts/languages", get(scripts::languages))
        .route("/scripts/modules", get(scripts::modules))
        .route("/scripts/derelict-hooks", get(scripts::derelict_hooks))
        .route(
            "/scripts/{id}",
            get(scripts::get)
                .patch(scripts::patch)
                .delete(scripts::delete),
        )
        .route("/scripts/{id}/codemod", post(scripts::codemod_apply))
        .route("/labelers", post(labelers::add).get(labelers::list))
        .route(
            "/labelers/{did}",
            patch(labelers::update).delete(labelers::delete),
        )
        .route("/feature-flags", get(feature_flags::list))
        .route("/feature-flags/{name}", put(feature_flags::set))
        .route("/settings", get(settings::list))
        .route("/settings/db-info", get(settings::db_info))
        .route("/settings/caller-budgets", get(settings::caller_budgets))
        .route(
            "/settings/logo",
            put(settings::upload_logo).delete(settings::delete_logo),
        )
        .route(
            "/settings/xrpc-proxy",
            get(proxy_config::get).put(proxy_config::put),
        )
        .route(
            "/settings/telemetry",
            get(telemetry::get).put(telemetry::update),
        )
        .route("/settings/telemetry/dismiss", post(telemetry::dismiss))
        .route("/settings/telemetry/preview", get(telemetry::preview))
        .route("/settings/telemetry/send", post(telemetry::send))
        .route(
            "/settings/{key}",
            put(settings::upsert).delete(settings::delete),
        )
        .route("/update-status", get(update_status::get))
        .route("/plugins", post(plugins::add).get(plugins::list))
        .route("/plugins/preview", post(plugins::preview))
        .route("/templates", post(templates::install).get(templates::list))
        .route("/templates/preview", post(templates::preview))
        .route("/templates/{id}", delete(templates::remove))
        .route("/plugins/official", get(plugins::list_official))
        .route("/plugins/{id}", delete(plugins::remove))
        .route("/plugins/{id}/reload", post(plugins::reload))
        .route(
            "/plugins/{id}/dropped-lexicons",
            post(plugins::release_dropped),
        )
        .route("/plugins/{id}/check-update", post(plugins::check_update))
        .route(
            "/plugins/{id}/secrets",
            get(plugins::get_secrets).put(plugins::update_secrets),
        )
        .route(
            "/plugins/{id}/allowed-hosts",
            get(plugins::get_allowed_hosts).put(plugins::update_allowed_hosts),
        )
        .route(
            "/plugins/{id}/settings",
            get(plugins::get_settings).put(plugins::update_settings),
        )
        .route(
            "/api-clients",
            post(api_clients::create_api_client).get(api_clients::list_api_clients),
        )
        .route(
            "/api-clients/{id}",
            get(api_clients::get_api_client)
                .put(api_clients::update_api_client)
                .delete(api_clients::delete_api_client),
        )
        .route(
            "/api-clients/{id}/secrets",
            get(api_client_secrets::list).post(api_client_secrets::create),
        )
        .route(
            "/api-clients/{id}/secrets/{secret_id}",
            delete(api_client_secrets::revoke),
        )
        .route(
            "/api-clients/{id}/auth-key",
            post(api_clients::provision_auth_key).get(api_clients::get_auth_key),
        )
        .route(
            "/api-clients/{id}/auth-key/recheck",
            post(api_clients::recheck_auth_key),
        )
        .route(
            "/api-clients/{id}/auth-key/rotate",
            post(api_clients::rotate_auth_key),
        )
        .route(
            "/api-clients/{id}/auth-keys",
            get(api_clients::list_auth_keys).delete(api_clients::revoke_all_auth_keys),
        )
        .route(
            "/api-clients/{id}/auth-key/{kid}",
            delete(api_clients::revoke_auth_key),
        )
        .route(
            "/oauth/instance-key/rotate",
            post(api_clients::rotate_instance_key),
        )
        .route("/oauth/instance-key", get(api_clients::list_instance_keys))
        .route(
            "/oauth/instance-key/{kid}",
            delete(api_clients::revoke_instance_key),
        )
        .route("/domains", post(domains::create).get(domains::list))
        .route("/domains/{id}", delete(domains::delete))
        .route("/domains/{id}/primary", post(domains::set_primary))
        .route("/dead-letters", get(dead_letters::list))
        .route("/dead-letters/count", get(dead_letters::count))
        .route(
            "/dead-letters/bulk/dismiss",
            post(dead_letters::bulk_dismiss),
        )
        .route("/dead-letters/bulk/retry", post(dead_letters::bulk_retry))
        .route(
            "/dead-letters/bulk/reindex",
            post(dead_letters::bulk_reindex),
        )
        .route("/dead-letters/{id}", get(dead_letters::detail))
        .route("/dead-letters/{id}/dismiss", post(dead_letters::dismiss))
        .route("/dead-letters/{id}/retry", post(dead_letters::retry))
        .route("/dead-letters/{id}/reindex", post(dead_letters::reindex))
        .route("/me", get(users::me))
        .route("/permissions", get(users::list_permissions))
        .route(
            "/service-identity",
            get(service_identity::get).put(service_identity::update),
        )
        .route("/service-identity/setup", get(identity_setup::status))
        .route("/service-identity/mode", put(identity_setup::change_mode))
        .route(
            "/service-identity/setup/did-web/check",
            post(identity_setup::check_host),
        )
        .route(
            "/service-identity/setup/plc/register",
            post(identity_setup::plc_register),
        )
        .route(
            "/service-identity/setup/plc/request",
            post(crate::setup::plc_request),
        )
        .route(
            "/service-identity/setup/plc/submit",
            post(crate::setup::plc_submit),
        )
        .route(
            "/service-identity/setup/plc/check",
            post(crate::setup::plc_check),
        )
        .route(
            "/service-identity/setup/complete",
            post(crate::setup::complete),
        )
        .route(
            "/service-identity/setup/rotation-key",
            get(crate::setup::export_rotation_key),
        )
        .route(
            "/service-identity/setup/did-document",
            get(identity_setup::did_document),
        )
        .route(
            "/service-identity/setup/attach/start",
            post(identity_setup::attach_start),
        )
        .route(
            "/service-identity/setup/attach/confirm",
            post(identity_setup::attach_confirm),
        )
        .route(
            "/service-entries",
            get(service_entries::list).post(service_entries::create),
        )
        .route("/service-entries/sync-plc", post(service_entries::sync_plc))
        .route(
            "/service-entries/sync-plc/request",
            post(service_entries::sync_plc_request),
        )
        .route(
            "/service-entries/sync-plc/submit",
            post(service_entries::sync_plc_submit),
        )
        .route(
            "/service-entries/{id}",
            put(service_entries::update).delete(service_entries::delete),
        )
        .route(
            "/service-entries/{id}/xrpcs",
            get(service_entries::list_xrpcs)
                .post(service_entries::add_xrpcs)
                .delete(service_entries::remove_xrpcs),
        )
        .route(
            "/verification-methods",
            get(verification_methods::list).post(verification_methods::create),
        )
        .route(
            "/verification-methods/{fragment_id}",
            delete(verification_methods::delete),
        )
        // Outermost, so every route above, the record source's included, sees
        // a management ticket only once it has been verified.
        .layer(axum::middleware::from_fn_with_state(
            state.clone(),
            crate::auth::ticket::gate,
        ))
}

/// The record source's routes while ingest is paused: reads answer, and
/// anything that would start or change a backfill is refused.
async fn refuse_while_paused(
    request: axum::extract::Request,
    next: axum::middleware::Next,
) -> axum::response::Response {
    use axum::response::IntoResponse;
    if request.method() == axum::http::Method::GET || request.method() == axum::http::Method::HEAD {
        return next.run(request).await;
    }
    crate::error::AppError::Conflict("ingest is paused (INGEST_PAUSED)".into()).into_response()
}
