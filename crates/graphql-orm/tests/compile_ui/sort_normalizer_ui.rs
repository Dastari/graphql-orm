#![cfg(feature = "sqlite")]

#[test]
fn sort_normalizer_misuse_is_rejected_at_compile_time() {
    let cases = crate::ui::test_cases();
    cases.compile_fail("tests/ui/sort_normalizer/missing_sortable.rs");
    cases.compile_fail("tests/ui/sort_normalizer/order_false.rs");
    cases.compile_fail("tests/ui/sort_normalizer/private_field.rs");
    cases.compile_fail("tests/ui/sort_normalizer/primary_key.rs");
    cases.compile_fail("tests/ui/sort_normalizer/non_string_type.rs");
    cases.compile_fail("tests/ui/sort_normalizer/relation_field.rs");
    cases.compile_fail("tests/ui/sort_normalizer/skip_db_field.rs");
    cases.compile_fail("tests/ui/sort_normalizer/json_field.rs");
    cases.compile_fail("tests/ui/sort_normalizer/default_field.rs");
    cases.compile_fail("tests/ui/sort_normalizer/transform_read.rs");
    cases.compile_fail("tests/ui/sort_normalizer/shadow_collision.rs");
    cases.compile_fail("tests/ui/sort_normalizer/shadow_too_long.rs");
    cases.compile_fail("tests/ui/sort_normalizer/shadow_reserved_prefix.rs");
    cases.compile_fail("tests/ui/sort_normalizer/external_missing_sort_column.rs");
    cases.compile_fail("tests/ui/sort_normalizer/max_len_zero.rs");
    cases.compile_fail("tests/ui/sort_normalizer/max_len_overflow.rs");
    cases.compile_fail("tests/ui/sort_normalizer/set_null_fk.rs");
    cases.compile_fail("tests/ui/sort_normalizer/aliased_column.rs");
}
