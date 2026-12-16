#![cfg(feature = "sqlite")]

use crate::ui;

#[test]
fn composite_key_write_helpers_are_not_generated() {
    // The absent-helper probe lives in the library's `generated_api_absence_probes`
    // compile_fail doctests, which are independent of rustc diagnostic prose. Only
    // macro-owned diagnostics (stable text) are snapshot-checked here.
    let t = ui::test_cases();
    t.compile_fail("tests/ui/composite_mutation_nullable_key.rs");
    t.compile_fail("tests/ui/composite_mutation_generated_key.rs");
    t.compile_fail("tests/ui/append_only_composite_*.rs");
    t.pass("tests/ui/composite_mutations_sqlx_free.rs");
}

#[test]
fn composite_key_graphql_writes_refuse_unsupported_shapes() {
    // #1617: composite-key entities opt into create, update and delete only,
    // each addressed by the complete key, on a writable entity.
    let t = ui::test_cases();
    t.compile_fail("tests/ui/composite_mutation_shapes_*.rs");
}
