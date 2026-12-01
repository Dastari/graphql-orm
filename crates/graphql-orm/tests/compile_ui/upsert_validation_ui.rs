use crate::ui;

#[test]
fn invalid_upsert_configurations_are_rejected() {
    let t = ui::test_cases();
    t.compile_fail("tests/ui/upsert_non_unique_target.rs");
    t.compile_fail("tests/ui/upsert_unknown_target.rs");
    t.compile_fail("tests/ui/upsert_nonpersisted_target.rs");
    t.pass("tests/ui/upsert_composite_target_alias.rs");
    t.pass("tests/ui/upsert_hidden_graphql_target.rs");
}
