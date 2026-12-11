#![cfg(feature = "sqlite")]
use crate::ui;

/// A `search_relation` field list must name persisted fields of the target.
#[test]
fn search_relation_rejects_unknown_target_fields() {
    let cases = ui::test_cases();
    cases.compile_fail("tests/ui/search_relation_unknown_field.rs");
}

#[test]
fn search_relation_rejects_private_target_fields() {
    let cases = ui::test_cases();
    cases.compile_fail("tests/ui/search_relation_private_field.rs");
}

#[test]
fn search_relation_rejects_externally_owned_hidden_target_fields() {
    let cases = ui::test_cases();
    cases.compile_fail("tests/ui/search_relation_hidden_target_field.rs");
}

#[test]
fn search_relation_accepts_explicit_target_opt_in() {
    let cases = ui::test_cases();
    cases.pass("tests/ui/search_relation_allow_search_document.rs");
}

#[test]
fn search_relation_rejects_unexposed_relations() {
    let cases = ui::test_cases();
    cases.compile_fail("tests/ui/search_relation_unexposed_relation.rs");
}

#[test]
fn search_relation_rejects_hidden_or_guarded_relations() {
    let cases = ui::test_cases();
    cases.compile_fail("tests/ui/search_relation_guarded_relation.rs");
}

#[test]
fn search_relation_accepts_exposed_relations() {
    let cases = ui::test_cases();
    cases.pass("tests/ui/search_relation_exposed_relation.rs");
}
