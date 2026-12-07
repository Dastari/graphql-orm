#![cfg(feature = "sqlite")]
use crate::ui;

#[test]
fn a_public_append_only_entity_can_use_a_private_key() {
    let cases = ui::test_cases();
    cases.pass("tests/ui/write_pipeline/append_only_private_key.rs");
}

#[test]
fn standalone_create_helpers_do_not_leak_into_prelude_glob_imports() {
    let cases = ui::test_cases();
    cases.pass("tests/ui/write_pipeline/create_prelude_glob_exports.rs");
}

#[test]
fn generated_write_authority_cannot_be_forged() {
    let cases = ui::test_cases();
    cases.compile_fail("tests/ui/write_pipeline/forged_authority.rs");
}

#[test]
fn a_generated_create_does_not_return_hook_authority() {
    let cases = ui::test_cases();
    cases.compile_fail("tests/ui/write_pipeline/create_authority_escape.rs");
}

#[test]
fn a_generated_upsert_does_not_return_hook_authority() {
    let cases = ui::test_cases();
    cases.compile_fail("tests/ui/write_pipeline/upsert_authority_escape.rs");
}

#[test]
fn a_generated_nested_create_does_not_return_hook_authority() {
    let cases = ui::test_cases();
    cases.compile_fail("tests/ui/write_pipeline/nested_create_authority_escape.rs");
}

#[test]
fn nested_create_contexts_cannot_be_constructed_externally() {
    let cases = ui::test_cases();
    cases.compile_fail("tests/ui/write_pipeline/nested_create_forged_context.rs");
}

#[test]
fn an_upsert_lookup_cannot_be_supplied_by_the_host() {
    let cases = ui::test_cases();
    cases.compile_fail("tests/ui/write_pipeline/foreign_upsert_lookup.rs");
}

#[test]
fn private_fetch_helper_rejects_free_form_lock_strings() {
    let cases = ui::test_cases();
    cases.compile_fail("tests/ui/write_pipeline/private_fetch_rejects_raw_lock_string.rs");
}

#[test]
fn private_auth_bulk_helpers_are_not_exported() {
    let cases = ui::test_cases();
    cases.compile_fail("tests/ui/write_pipeline/private_auth_bulk_helpers_not_public.rs");
}

#[test]
fn generated_write_hook_dispatcher_is_private() {
    let cases = ui::test_cases();
    cases.compile_fail("tests/ui/write_pipeline/hook_dispatcher_is_private.rs");
}

#[test]
fn sensitive_field_rejects_unsupported_serde_rename_form() {
    let cases = ui::test_cases();
    cases.compile_fail("tests/ui/write_pipeline/sensitive_serde_unsupported_rename.rs");
}

/// Runs in the combined SQLite and PostgreSQL lane.
#[cfg(feature = "postgres")]
#[test]
fn a_request_admitted_for_one_backend_is_not_admitted_on_another() {
    let cases = ui::test_cases();
    cases.compile_fail("tests/ui/write_pipeline/backend_mismatch.rs");
}
