#![cfg(feature = "sqlite")]
use crate::ui;

#[test]
fn conditional_propagation_rejects_invalid_and_hidden_condition_columns() {
    let cases = ui::test_cases();
    cases.compile_fail("tests/ui/conditional_propagation/unknown_source_condition.rs");
    cases.compile_fail("tests/ui/conditional_propagation/source_condition_type_mismatch.rs");
    cases.compile_fail("tests/ui/conditional_propagation/source_condition_private.rs");
    cases.compile_fail("tests/ui/conditional_propagation/source_condition_subscribe_false.rs");
    cases.compile_fail("tests/ui/conditional_propagation/target_condition_private.rs");
    cases.compile_fail("tests/ui/conditional_propagation/target_condition_unknown.rs");
    cases.compile_fail("tests/ui/conditional_propagation/server_only_key_with_condition.rs");
}
