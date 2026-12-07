#![cfg(feature = "sqlite")]
//! Macro-time validation for extended `transient_input` (`create`, `update`,
//! `delete`, `upsert`) and `delete_expected_version = "required"` (#1171).

use crate::ui;

#[test]
fn transient_input_and_delete_expected_version_are_validated() {
    let cases = ui::test_cases();
    cases.pass("tests/ui/transient_input_delete_version/pass_combined.rs");
    cases.compile_fail("tests/ui/transient_input_delete_version/transient_on_invalid.rs");
    cases.compile_fail("tests/ui/transient_input_delete_version/transient_validation.rs");
    cases.compile_fail(
        "tests/ui/transient_input_delete_version/delete_expected_version_validation.rs",
    );
}
