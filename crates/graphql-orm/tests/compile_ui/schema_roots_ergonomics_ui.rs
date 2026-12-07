#![cfg(feature = "sqlite")]

use crate::ui;

#[test]
fn schema_roots_ergonomics_invalid_configurations_are_rejected() {
    let t = ui::test_cases();
    t.compile_fail("tests/ui/schema_roots/*.rs");
}
