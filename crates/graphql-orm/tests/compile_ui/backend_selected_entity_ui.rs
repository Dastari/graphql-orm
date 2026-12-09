#![cfg(feature = "sqlite")]

use crate::ui;

#[test]
fn rejects_invalid_and_duplicate_mssql_feature_arguments() {
    let cases = ui::test_cases();
    cases.compile_fail("tests/ui/backend_selected_empty_mssql_feature.rs");
    cases.compile_fail("tests/ui/backend_selected_duplicate_mssql_feature.rs");
}
