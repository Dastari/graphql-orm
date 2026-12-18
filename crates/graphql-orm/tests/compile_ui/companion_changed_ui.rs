#![cfg(feature = "sqlite")]

use crate::ui;

#[test]
fn rejects_invalid_companion_changed_declarations() {
    let t = ui::test_cases();
    t.compile_fail("tests/ui/companion_changed_source_writable.rs");
    t.compile_fail("tests/ui/companion_changed_source_subscriptions_disabled.rs");
    t.compile_fail("tests/ui/companion_changed_source_key_only_deletes.rs");
    t.compile_fail("tests/ui/companion_changed_table_mismatch.rs");
    t.compile_fail("tests/ui/companion_changed_pk_mismatch.rs");
    t.compile_fail("tests/ui/companion_changed_pk_type.rs");
    t.compile_fail("tests/ui/companion_changed_pk_arity.rs");
}
