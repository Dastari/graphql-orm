#![cfg(feature = "sqlite")]

#[test]
fn generated_query_families_compile_with_shadowed_prelude_names() {
    crate::ui::test_cases().pass("tests/ui/query_hygiene.rs");
}

#[test]
fn standalone_create_derives_compile_with_shadowed_adapter_names() {
    crate::ui::test_cases().pass("tests/ui/write_pipeline/create_hygiene.rs");
}

#[test]
fn generated_upsert_derives_compile_with_shadowed_adapter_names() {
    crate::ui::test_cases().pass("tests/ui/write_pipeline/upsert_hygiene.rs");
}

#[test]
fn generated_nested_create_derives_compile_with_shadowed_adapter_names() {
    crate::ui::test_cases().pass("tests/ui/write_pipeline/nested_create_hygiene.rs");
}

#[test]
fn generated_dependent_delete_derives_compile_with_shadowed_names() {
    crate::ui::test_cases().pass("tests/ui/write_pipeline/dependent_delete_hygiene.rs");
}

#[test]
fn generated_delete_outcome_does_not_shadow_the_entity() {
    crate::ui::test_cases().pass("tests/ui/delete_outcome_name.rs");
}

#[test]
fn malformed_keyset_diagnostic_points_to_the_keyset_literal() {
    crate::ui::test_cases().compile_fail("tests/ui/keyset_order_diagnostic_span.rs");
}

#[test]
fn invalid_plural_diagnostic_points_to_the_plural_literal() {
    crate::ui::test_cases().compile_fail("tests/ui/plural_name_diagnostic.rs");
}

#[test]
fn order_expression_collision_diagnostics_point_to_the_name_literal() {
    crate::ui::test_cases().compile_fail("tests/ui/order_expression_name_diagnostic.rs");
}

#[test]
fn plural_overrides_keep_existing_generated_names_and_metadata() {
    crate::ui::test_cases().pass("tests/ui/plural_name_compatibility.rs");
}

#[test]
fn unknown_backend_diagnostics_point_to_the_backend_literal() {
    crate::ui::test_cases().compile_fail("tests/ui/backend_name_diagnostic.rs");
}

#[cfg(not(feature = "postgres"))]
#[test]
fn disabled_backend_diagnostic_points_to_the_backend_literal() {
    crate::ui::test_cases().compile_fail("tests/ui/backend_disabled_diagnostic.rs");
}

#[test]
fn full_entity_derives_compile_with_shadowed_prelude_names() {
    crate::ui::test_cases().pass("tests/ui/macro_hygiene_shadowed.rs");
}

#[test]
fn full_entity_derives_compile_with_shadowed_string_and_prelude_macros() {
    crate::ui::test_cases().pass("tests/ui/macro_hygiene_shadowed_prelude_macros.rs");
}

#[test]
fn malformed_declarations_point_to_the_offending_literals() {
    let cases = crate::ui::test_cases();
    cases.compile_fail("tests/ui/macro_hygiene_table_span.rs");
    cases.compile_fail("tests/ui/macro_hygiene_bad_column.rs");
    cases.compile_fail("tests/ui/macro_hygiene_bad_relation_target.rs");
    cases.compile_fail("tests/ui/macro_hygiene_bad_spatial_option.rs");
    cases.compile_fail("tests/ui/macro_hygiene_bad_default_sort.rs");
}
