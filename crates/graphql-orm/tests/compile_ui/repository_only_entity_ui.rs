#[cfg(any(feature = "sqlite", feature = "_mssql"))]
use crate::ui;

#[test]
fn repository_only_entities_enforce_the_non_graphql_boundary() {
    #[cfg(any(feature = "sqlite", feature = "_mssql"))]
    let cases = ui::test_cases();
    #[cfg(feature = "sqlite")]
    {
        cases.compile_fail("tests/ui/repository_only_not_graphql_types.rs");
        cases.compile_fail("tests/ui/repository_only_schema_roots.rs");
        cases.compile_fail("tests/ui/repository_only_graphql_operations.rs");
        cases.compile_fail("tests/ui/repository_only_graphql_relations.rs");
    }
    #[cfg(feature = "_mssql")]
    cases.compile_fail("tests/ui/repository_only_mssql_writes.rs");
}
