#[cfg(feature = "_mssql")]
#[test]
fn ambiguous_temporal_string_requires_a_physical_type() {
    let cases = crate::ui::test_cases();
    cases.compile_fail("tests/ui/mssql_temporal_column_ambiguous.rs");
    cases.compile_fail("tests/ui/mssql_temporal_column_alias_ambiguous.rs");
}

#[cfg(feature = "_mssql")]
#[test]
fn declared_temporal_string_alias_compiles() {
    crate::ui::test_cases().pass("tests/ui/mssql_temporal_column_alias_declared.rs");
}

#[cfg(all(feature = "_mssql", feature = "chrono", feature = "time"))]
#[test]
fn a_chrono_type_name_cannot_exempt_a_different_resolved_type() {
    let cases = crate::ui::test_cases();
    cases.compile_fail("tests/ui/mssql_temporal_column_impostor.rs");
    cases.pass("tests/ui/mssql_temporal_column_chrono.rs");
}
