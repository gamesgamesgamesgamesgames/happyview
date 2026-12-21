//! Checks the built modules, not the source: that the `#[no_mangle]` items
//! `library_plugin!` and `auth_plugin!` emit survive into a cdylib as wasm
//! exports, and that no unused host import comes along with the SDK. Both are
//! only observable in the artefact, so this reads the SDK-based fixtures at
//! `tests/fixtures/sdk_http` and `tests/fixtures/sdk_auth`. A test cannot drive
//! the wasm build itself, so each skips when its fixture is absent; CI builds
//! them first.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use wasmparser::{ExternalKind, Parser, Payload};

/// Exactly what the host can call or address on a library plugin: `memory`
/// comes from the cdylib itself, the five functions from `library_plugin!`.
///
/// wasm-ld also exports `__data_end` and `__heap_base` as *globals* on every
/// cdylib, ours and the hand-rolled plugins alike. Those are layout constants,
/// not an entry point, so the assertion below covers functions and memories
/// exactly and separately requires that everything else be a global.
const EXPECTED_LIBRARY_EXPORTS: &[&str] = &[
    "alloc",
    "call",
    "dealloc",
    "get_api_surface",
    "memory",
    "plugin_info",
];

/// The `http` fixture uses four host functions (`host_http_request` and the
/// free `host_allowed_hosts`, `host_settings_get` and `host_hook_call`,
/// exercised through its own `allowed_hosts`, `settings` and `hook` exports). The SDK declares many more,
/// so this also shows the unused ones are dropped at link time; a plugin that
/// imported them all would need capabilities it never declared, and the
/// loader would refuse it.
const EXPECTED_LIBRARY_IMPORTS: &[&str] = &[
    "env::host_allowed_hosts",
    "env::host_hook_call",
    "env::host_http_request",
    "env::host_settings_get",
];

/// The host resolves an auth plugin by these four names plus `plugin_info`;
/// `auth_plugin!` emits every one of them.
const EXPECTED_AUTH_EXPORTS: &[&str] = &[
    "alloc",
    "dealloc",
    "get_authorize_url",
    "get_profile",
    "handle_callback",
    "memory",
    "plugin_info",
    "refresh_tokens",
];

/// The `auth` fixture reads a secret and makes one request, which is exactly
/// what its manifest declares `secrets:read` and `network:request:unrestricted`
/// for.
const EXPECTED_AUTH_IMPORTS: &[&str] = &["env::host_get_secret", "env::host_http_request"];

/// The `objects` fixture uses the object-model constructor/method plumbing
/// (no host import of its own) plus every record/table query import.
const EXPECTED_OBJECTS_EXPORTS: &[&str] = &[
    "alloc",
    "call",
    "dealloc",
    "get_api_surface",
    "memory",
    "plugin_info",
];

const EXPECTED_OBJECTS_IMPORTS: &[&str] = &[
    "env::host_backlinks_query",
    "env::host_records_count",
    "env::host_records_get",
    "env::host_records_query",
    "env::host_records_search",
    "env::host_table_query",
];

/// The `caller` fixture is a bare pass-through over every caller-acting and
/// local-index host import — nothing else.
const EXPECTED_CALLER_EXPORTS: &[&str] = &[
    "alloc",
    "call",
    "dealloc",
    "get_api_surface",
    "memory",
    "plugin_info",
];

const EXPECTED_CALLER_IMPORTS: &[&str] = &[
    "env::host_caller_create_record",
    "env::host_caller_delete_record",
    "env::host_caller_get_email",
    "env::host_caller_get_session",
    "env::host_caller_pds_procedure",
    "env::host_caller_put_record",
    "env::host_caller_space_create_record",
    "env::host_caller_space_delete_record",
    "env::host_caller_space_list_writers",
    "env::host_caller_space_put_record",
    "env::host_caller_upload_blob",
    "env::host_caller_xrpc_procedure",
    "env::host_caller_xrpc_query",
    "env::host_lexicon_get",
    "env::host_records_index_delete",
    "env::host_records_index_put",
];

/// The `atproto` fixture is a bare pass-through over every atproto/attestation
/// host import — nothing else.
const EXPECTED_ATPROTO_EXPORTS: &[&str] = &[
    "alloc",
    "call",
    "dealloc",
    "get_api_surface",
    "memory",
    "plugin_info",
];

const EXPECTED_ATPROTO_IMPORTS: &[&str] = &[
    "env::host_atproto_blob_download",
    "env::host_atproto_resolve_did_doc",
    "env::host_atproto_resolve_service",
    "env::host_attest_sign",
    "env::host_attest_verify",
    "env::host_labels_get",
];

/// The `linked_repos` fixture is a bare pass-through over every linked-repo
/// and jobs host import — nothing else.
const EXPECTED_LINKED_REPOS_EXPORTS: &[&str] = &[
    "alloc",
    "call",
    "dealloc",
    "get_api_surface",
    "memory",
    "plugin_info",
];

const EXPECTED_LINKED_REPOS_IMPORTS: &[&str] = &[
    "env::host_jobs_create",
    "env::host_jobs_get",
    "env::host_jobs_get_any",
    "env::host_jobs_list_any",
    "env::host_linked_repo_call",
    "env::host_linked_repo_create_record",
    "env::host_linked_repo_delete_record",
    "env::host_linked_repo_put_record",
    "env::host_linked_repo_upload_blob",
    "env::host_linked_repos_list",
];

/// The `spaces` fixture is a bare pass-through over every spaces host
/// import — nothing else.
const EXPECTED_SPACES_EXPORTS: &[&str] = &[
    "alloc",
    "call",
    "dealloc",
    "get_api_surface",
    "memory",
    "plugin_info",
];

const EXPECTED_SPACES_IMPORTS: &[&str] = &[
    "env::host_spaces_access",
    "env::host_spaces_accept_invite",
    "env::host_spaces_add_member",
    "env::host_spaces_create",
    "env::host_spaces_create_invite",
    "env::host_spaces_delete",
    "env::host_spaces_delete_record",
    "env::host_spaces_info",
    "env::host_spaces_members",
    "env::host_spaces_put_record",
    "env::host_spaces_query",
    "env::host_spaces_remove_member",
    "env::host_spaces_set_member",
    "env::host_spaces_update",
    "env::host_spaces_write_record",
];

/// Exactly what the host calls on an interpreter plugin. `interpreter_plugin!`
/// emits these names, and the `interpreter_echo` fixture declares the same set
/// by hand; the macro's own expansion is checked against no artefact here,
/// because the only module it builds is the interpreter plugin itself, which
/// ships from the plugins repo.
const EXPECTED_INTERPRETER_EXPORTS: &[&str] = &[
    "alloc",
    "dealloc",
    "execute",
    "get_declarations",
    "memory",
    "plugin_info",
    "validate",
];

/// The `interpreter_echo` fixture reaches every import an interpreter may use:
/// the four library imports, the seven the `script:host` capability covers and
/// the five the `script:test` capability covers.
const EXPECTED_INTERPRETER_IMPORTS: &[&str] = &[
    "env::host_call_library",
    "env::host_call_library_start",
    "env::host_call_library_wait_any",
    "env::host_cache_invalidate",
    "env::host_cache_refresh",
    "env::host_get_api_surface",
    "env::host_job_progress",
    "env::host_job_should_stop",
    "env::host_job_wait",
    "env::host_module_resolve",
    "env::host_script_log",
    "env::host_test_calls",
    "env::host_test_mock",
    "env::host_test_pds_writes",
    "env::host_test_report",
    "env::host_test_trigger",
];

fn fixture_path(name: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join(format!(
        "../../tests/fixtures/{name}/target/wasm32-unknown-unknown/release/{name}.wasm"
    ))
}

/// The function/memory exports and the host imports of a built module, or
/// `None` when it has not been built.
fn module_interface(path: &Path) -> Option<(BTreeSet<String>, BTreeSet<String>)> {
    let Ok(bytes) = std::fs::read(path) else {
        return None;
    };

    let mut exports = BTreeSet::new();
    let mut imports = BTreeSet::new();
    for payload in Parser::new(0).parse_all(&bytes) {
        match payload.expect("fixture should be a valid wasm module") {
            Payload::ExportSection(reader) => {
                for export in reader {
                    let export = export.expect("valid export");
                    match export.kind {
                        ExternalKind::Func | ExternalKind::Memory => {
                            exports.insert(export.name.to_string());
                        }
                        ExternalKind::Global => {}
                        kind => panic!("unexpected export kind {kind:?} for {}", export.name),
                    }
                }
            }
            Payload::ImportSection(reader) => {
                for import in reader {
                    let import = import.expect("valid import");
                    imports.insert(format!("{}::{}", import.module, import.name));
                }
            }
            _ => {}
        }
    }
    Some((exports, imports))
}

fn check_fixture(name: &str, expected_exports: &[&str], expected_imports: &[&str]) {
    let path = fixture_path(name);
    let Some((exports, imports)) = module_interface(&path) else {
        let what = format!(
            "{} not built. Run `cargo build --manifest-path tests/fixtures/{name}/Cargo.toml --target wasm32-unknown-unknown --release` first.",
            path.display()
        );
        // The same rule as happyview's `test_support::unavailable`, which
        // this crate cannot depend on: a missing fixture fails unless
        // HAPPYVIEW_ALLOW_SKIPS=1.
        if std::env::var("HAPPYVIEW_ALLOW_SKIPS").as_deref() == Ok("1") {
            eprintln!("skipped: {what}");
            return;
        }
        panic!("{what}\n\nOr set HAPPYVIEW_ALLOW_SKIPS=1 to skip it.");
    };

    let expected: BTreeSet<String> = expected_exports.iter().map(|s| s.to_string()).collect();
    assert_eq!(
        exports, expected,
        "{name} export set drifted; the host resolves these by name"
    );

    let expected: BTreeSet<String> = expected_imports.iter().map(|s| s.to_string()).collect();
    assert_eq!(
        imports, expected,
        "{name} import set drifted; an unused SDK host import leaked into the module"
    );
}

#[test]
fn the_http_fixture_exports_the_library_abi_and_imports_only_what_it_uses() {
    check_fixture(
        "sdk_http",
        EXPECTED_LIBRARY_EXPORTS,
        EXPECTED_LIBRARY_IMPORTS,
    );
}

#[test]
fn the_auth_fixture_exports_the_auth_abi_and_imports_only_what_it_uses() {
    check_fixture("sdk_auth", EXPECTED_AUTH_EXPORTS, EXPECTED_AUTH_IMPORTS);
}

#[test]
fn the_objects_fixture_exports_the_library_abi_and_imports_only_what_it_uses() {
    check_fixture(
        "sdk_objects",
        EXPECTED_OBJECTS_EXPORTS,
        EXPECTED_OBJECTS_IMPORTS,
    );
}

#[test]
fn the_caller_fixture_exports_the_library_abi_and_imports_only_what_it_uses() {
    check_fixture(
        "sdk_caller",
        EXPECTED_CALLER_EXPORTS,
        EXPECTED_CALLER_IMPORTS,
    );
}

#[test]
fn the_atproto_fixture_exports_the_library_abi_and_imports_only_what_it_uses() {
    check_fixture(
        "sdk_atproto",
        EXPECTED_ATPROTO_EXPORTS,
        EXPECTED_ATPROTO_IMPORTS,
    );
}

#[test]
fn the_linked_repos_fixture_exports_the_library_abi_and_imports_only_what_it_uses() {
    check_fixture(
        "sdk_linked_repos",
        EXPECTED_LINKED_REPOS_EXPORTS,
        EXPECTED_LINKED_REPOS_IMPORTS,
    );
}

#[test]
fn the_spaces_fixture_exports_the_library_abi_and_imports_only_what_it_uses() {
    check_fixture(
        "sdk_spaces",
        EXPECTED_SPACES_EXPORTS,
        EXPECTED_SPACES_IMPORTS,
    );
}

#[test]
fn the_interpreter_echo_fixture_exports_the_interpreter_abi_and_reaches_every_script_import() {
    check_fixture(
        "interpreter_echo",
        EXPECTED_INTERPRETER_EXPORTS,
        EXPECTED_INTERPRETER_IMPORTS,
    );
}
