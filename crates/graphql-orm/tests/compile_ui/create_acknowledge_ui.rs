#![cfg(feature = "sqlite")]
use crate::ui;

#[test]
fn create_acknowledge_requires_a_generated_create() {
    // #1618: only an entity whose generated GraphQL create is available may
    // let its create hook acknowledge a replay without writing.
    let cases = ui::test_cases();
    cases.compile_fail("tests/ui/create_acknowledge/*.rs");
}
