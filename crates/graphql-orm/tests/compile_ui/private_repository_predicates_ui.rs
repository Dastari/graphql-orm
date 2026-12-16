#![cfg(feature = "sqlite")]
use crate::ui;

#[test]
fn private_repository_predicate_diagnostics() {
    let cases = ui::test_cases();
    cases.compile_fail("tests/ui/private_repository_predicates/private_public_filter.rs");
    cases.compile_fail("tests/ui/private_repository_predicates/private_public_order.rs");
    cases.compile_fail("tests/ui/private_repository_predicates/repo_filter_without_filterable.rs");
    cases.compile_fail(
        "tests/ui/private_repository_predicates/only_repo_order_empty_graphql_order.rs",
    );
}
