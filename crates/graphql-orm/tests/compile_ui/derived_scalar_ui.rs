#![cfg(feature = "sqlite")]

#[test]
fn derived_scalar_misuse_is_rejected_at_compile_time() {
    let cases = crate::ui::test_cases();
    cases.compile_fail("tests/ui/derived_scalar/writable.rs");
    cases.compile_fail("tests/ui/derived_scalar/subscribed.rs");
    cases.compile_fail("tests/ui/derived_scalar/non_portable.rs");
    cases.compile_fail("tests/ui/derived_scalar/private_source.rs");
    cases.compile_fail("tests/ui/derived_scalar/invalid_date_literal.rs");
}
