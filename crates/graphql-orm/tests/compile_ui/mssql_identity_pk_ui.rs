#[cfg(any(feature = "sqlite", feature = "_mssql"))]
use crate::ui;

#[cfg(feature = "sqlite")]
#[test]
fn non_mssql_backend_rejects_mssql_identity() {
    let cases = ui::test_cases();
    cases.compile_fail("tests/ui/mssql_identity_wrong_backend.rs");
}

#[cfg(feature = "_mssql")]
#[test]
fn mssql_rejects_invalid_identity_primary_key_declarations() {
    let cases = ui::test_cases();
    cases.compile_fail("tests/ui/mssql_identity_requires_external_writable.rs");
    cases.compile_fail("tests/ui/mssql_identity_rejects_external_read_only.rs");
    cases.compile_fail("tests/ui/mssql_identity_rejects_composite_pk.rs");
    cases.compile_fail("tests/ui/mssql_identity_rejects_non_integer_pk.rs");
    cases.compile_fail("tests/ui/mssql_identity_rejects_nullable_pk.rs");
    cases.compile_fail("tests/ui/mssql_identity_rejects_non_pk_field.rs");
    cases.compile_fail("tests/ui/mssql_identity_rejects_duplicate_auto_generated.rs");
    cases.compile_fail("tests/ui/mssql_identity_rejects_upsert.rs");
    cases.compile_fail("tests/ui/mssql_identity_rejects_nested_create.rs");
    cases.compile_fail("tests/ui/mssql_identity_rejects_default.rs");
    cases.compile_fail("tests/ui/mssql_identity_rejects_mismatched_mssql_type.rs");
    cases.compile_fail("tests/ui/mssql_identity_rejects_repository_mutations.rs");
    cases.compile_fail("tests/ui/mssql_identity_rejects_schema_only.rs");
    cases.compile_fail("tests/ui/mssql_identity_rejects_version.rs");
    cases.compile_fail("tests/ui/mssql_identity_rejects_unsigned_pk.rs");
    cases.compile_fail("tests/ui/mssql_identity_rejects_non_integer_annotation.rs");
    cases.compile_fail("tests/ui/mssql_identity_rejects_mutation_shapes_upsert.rs");
}
