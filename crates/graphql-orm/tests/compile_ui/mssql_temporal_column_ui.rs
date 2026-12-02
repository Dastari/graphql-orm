#[cfg(feature = "mssql")]
#[test]
fn ambiguous_temporal_string_requires_a_physical_type() {
    crate::ui::test_cases().compile_fail("tests/ui/mssql_temporal_column_ambiguous.rs");
}
