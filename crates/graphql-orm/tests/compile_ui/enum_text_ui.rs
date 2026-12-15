#![cfg(feature = "sqlite")]

#[test]
fn enum_text_misuse_is_rejected_at_compile_time() {
    let cases = crate::ui::test_cases();
    cases.compile_fail("tests/ui/enum_text/conflicting_options.rs");
    cases.compile_fail("tests/ui/enum_text/not_an_enum.rs");
    cases.compile_fail("tests/ui/enum_text/relation_key.rs");
}
