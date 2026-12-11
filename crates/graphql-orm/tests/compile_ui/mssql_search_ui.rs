#![cfg(feature = "_mssql")]

use crate::ui;

#[test]
fn mssql_rejects_search_declarations() {
    let cases = ui::test_cases();
    cases.compile_fail("tests/ui/mssql_search_entity.rs");
    cases.compile_fail("tests/ui/mssql_search_searchable.rs");
    cases.compile_fail("tests/ui/mssql_search_json.rs");
    cases.compile_fail("tests/ui/mssql_search_relation.rs");
    cases.compile_fail("tests/ui/mssql_search_allow_document.rs");
    cases.compile_fail("tests/ui/mssql_search_query_shapes.rs");
    cases.compile_fail("tests/ui/mssql_search_operation_authorization.rs");
}
