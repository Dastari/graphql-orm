#![cfg(feature = "sqlite")]
use crate::ui;

#[test]
fn only_explicit_private_pairs_can_propagate() {
    let cases = ui::test_cases();
    cases.pass("tests/ui/hidden_source_keys/pass.rs");
    cases.compile_fail("tests/ui/hidden_source_keys/alias.rs");
    cases.compile_fail("tests/ui/hidden_source_keys/boolean.rs");
    cases.compile_fail("tests/ui/hidden_source_keys/crossed.rs");
    cases.compile_fail("tests/ui/hidden_source_keys/default.rs");
    cases.compile_fail("tests/ui/hidden_source_keys/duplicate.rs");
    cases.compile_fail("tests/ui/hidden_source_keys/filter.rs");
    cases.compile_fail("tests/ui/hidden_source_keys/fk.rs");
    cases.compile_fail("tests/ui/hidden_source_keys/input.rs");
    cases.compile_fail("tests/ui/hidden_source_keys/mixed.rs");
    cases.compile_fail("tests/ui/hidden_source_keys/no_up.rs");
    cases.compile_fail("tests/ui/hidden_source_keys/public_filter.rs");
    cases.compile_fail("tests/ui/hidden_source_keys/readable.rs");
    cases.compile_fail("tests/ui/hidden_source_keys/repository.rs");
    cases.compile_fail("tests/ui/hidden_source_keys/skip_false.rs");
    cases.compile_fail("tests/ui/hidden_source_keys/target_alias.rs");
    cases.compile_fail("tests/ui/hidden_source_keys/unsafe_name.rs");
    cases.compile_fail("tests/ui/hidden_source_keys/unsubscribable.rs");
    cases.compile_fail("tests/ui/hidden_source_keys/implicit_source_key.rs");
    cases.compile_fail("tests/ui/hidden_source_keys/composite_target_key.rs");
    cases.compile_fail("tests/ui/hidden_source_keys/source_discriminator.rs");
    cases.compile_fail("tests/ui/hidden_source_keys/wrong_type.rs");
}
