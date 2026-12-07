#![cfg(feature = "sqlite")]

use crate::ui;

#[test]
fn legacy_noop_attribute_forms_are_rejected() {
    let cases = ui::test_cases();
    cases.compile_fail("tests/ui/legacy_noop_entity_unknown_option.rs");
    cases.compile_fail("tests/ui/legacy_noop_entity_graphql_orm_unknown.rs");
    cases.compile_fail("tests/ui/legacy_noop_standalone_index.rs");
    cases.compile_fail("tests/ui/legacy_noop_field_graphql_orm_unknown.rs");
    cases.compile_fail("tests/ui/legacy_noop_field_db_column_malformed.rs");
    cases.compile_fail("tests/ui/legacy_noop_field_filterable_name_value.rs");
    cases.compile_fail("tests/ui/legacy_noop_field_marker_args.rs");
}
