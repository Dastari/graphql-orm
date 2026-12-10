#![cfg(any(
    all(feature = "sqlite", not(any(feature = "postgres", feature = "_mssql"))),
    all(feature = "postgres", not(any(feature = "sqlite", feature = "_mssql"))),
    all(feature = "_mssql", not(any(feature = "sqlite", feature = "postgres"))),
))]
use crate::ui;

#[cfg(all(feature = "sqlite", not(any(feature = "postgres", feature = "_mssql"))))]
#[test]
fn host_timestamps_accept_public_and_string_fields_but_keep_schema_and_input_checks() {
    let cases = ui::test_cases();
    cases.pass("tests/ui/host_timestamp_supported.rs");
    cases.compile_fail("tests/ui/host_timestamp_unsupported.rs");
    cases.compile_fail("tests/ui/host_timestamp_required_create.rs");
}

#[test]
fn chrono_fields_require_explicit_orm_support() {
    let cases = ui::test_cases();
    let fixture = "tests/ui/chrono_host_field.rs";
    if cfg!(feature = "chrono") {
        cases.pass(fixture);
    } else {
        cases.compile_fail(fixture);
    }
}
