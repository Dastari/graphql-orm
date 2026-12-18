#![cfg(all(feature = "sqlite", feature = "_mssql"))]

#[allow(dead_code)]
#[path = "support/ui.rs"]
mod ui;

#[test]
fn compose_schema_roots_ui_contracts() {
    let t = ui::test_cases();
    t.pass("tests/ui_composed/valid_composed_schema.rs");
    t.pass("tests/ui_composed/readonly_companion_changed.rs");
    t.compile_fail("tests/ui_composed/same_backend_twice.rs");
    t.compile_fail("tests/ui_composed/same_backend_one_unlabelled.rs");
    t.compile_fail("tests/ui_composed/same_backend_duplicate_source_label.rs");
    t.compile_fail("tests/ui_composed/duplicate_label.rs");
    t.compile_fail("tests/ui_composed/single_set.rs");
    t.compile_fail("tests/ui_composed/missing_backend.rs");
    t.compile_fail("tests/ui_composed/missing_schema_policy.rs");
    t.compile_fail("tests/ui_composed/missing_generated_mutations.rs");
    t.compile_fail("tests/ui_composed/missing_generated_subscriptions.rs");
    t.compile_fail("tests/ui_composed/readonly_generated_mutations_all.rs");
    t.compile_fail("tests/ui_composed/readonly_generated_changed.rs");
    t.compile_fail("tests/ui_composed/readonly_extra_mutation_types.rs");
    t.compile_fail("tests/ui_composed/readonly_described_subscription_types.rs");
    t.compile_fail("tests/ui_composed/entity_in_two_sets.rs");
    t.compile_fail("tests/ui_composed/entity_backend_mismatch.rs");
    t.compile_fail("tests/ui_composed/external_entity_in_managed_set.rs");
    t.compile_fail("tests/ui_composed/managed_entity_in_external_set.rs");
    t.compile_fail("tests/ui_composed/undeclared_policy_entity_in_mssql_set.rs");
    t.compile_fail("tests/ui_composed/undeclared_policy_entity_in_non_managed_sqlite_set.rs");
    t.compile_fail("tests/ui_composed/root_field_collision_generated.rs");
    t.compile_fail("tests/ui_composed/root_field_collision_handwritten.rs");
    t.compile_fail("tests/ui_composed/allowlist_unknown_entity.rs");
    t.compile_fail("tests/ui_composed/database_type_mismatch.rs");
    t.compile_fail("tests/ui_composed/readonly_set_backup_absent.rs");
    t.compile_fail("tests/ui_composed/readonly_set_schema_target_absent.rs");
    t.compile_fail("tests/ui_composed/external_writable_set_schema_target_absent.rs");
    t.compile_fail("tests/ui_composed/cross_set_relation.rs");
}
