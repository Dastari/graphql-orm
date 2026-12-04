#![cfg(feature = "sqlite")]
use crate::ui;

#[test]
fn internal_relation_keys_are_explicit_and_fail_closed() {
    let cases = ui::test_cases();
    cases.pass("tests/ui/internal_keys/pass.rs");
    cases.compile_fail("tests/ui/internal_keys/bool_key.rs");
    cases.compile_fail("tests/ui/internal_keys/default_emit_fk.rs");
    cases.compile_fail("tests/ui/internal_keys/duplicate.rs");
    cases.compile_fail("tests/ui/internal_keys/duplicate_with_server_only.rs");
    cases.compile_fail("tests/ui/internal_keys/explicit_emit_fk.rs");
    cases.compile_fail("tests/ui/internal_keys/float_key.rs");
    cases.compile_fail("tests/ui/internal_keys/hand_written_target.rs");
    cases.compile_fail("tests/ui/internal_keys/invalid_side.rs");
    cases.compile_fail("tests/ui/internal_keys/json_source.rs");
    cases.compile_fail("tests/ui/internal_keys/missing_side.rs");
    cases.compile_fail("tests/ui/internal_keys/nested_create.rs");
    cases.compile_fail("tests/ui/internal_keys/order_aggregate.rs");
    cases.compile_fail("tests/ui/internal_keys/propagate_change.rs");
    cases.compile_fail("tests/ui/internal_keys/readable_source.rs");
    cases.compile_fail("tests/ui/internal_keys/readable_target.rs");
    cases.compile_fail("tests/ui/internal_keys/related_filter.rs");
    cases.compile_fail("tests/ui/internal_keys/reserved_alias.rs");
    cases.compile_fail("tests/ui/internal_keys/search_relation.rs");
    cases.compile_fail("tests/ui/internal_keys/self_target_readable.rs");
    cases.compile_fail("tests/ui/internal_keys/skip_db_source.rs");
    cases.compile_fail("tests/ui/internal_keys/source_public_alias.rs");
    cases.compile_fail("tests/ui/internal_keys/target_primary_key.rs");
    cases.compile_fail("tests/ui/internal_keys/target_public_alias.rs");
    cases.compile_fail("tests/ui/internal_keys/target_schema_entity_without_skip.rs");
    cases.compile_fail("tests/ui/internal_keys/transform_read_source.rs");
    cases.compile_fail("tests/ui/internal_keys/unknown_pair.rs");
    cases.compile_fail("tests/ui/internal_keys/unknown_target_column.rs");
    cases.compile_fail("tests/ui/internal_keys/unreadable_source_for_target_side.rs");
}
