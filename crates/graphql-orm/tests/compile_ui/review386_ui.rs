#![cfg(feature = "sqlite")]
use crate::ui;

#[test]
fn unreadable_generated_keys_and_search_are_rejected() {
    let cases = ui::test_cases();
    cases.pass("tests/ui/review386/schema_entity_object.rs");
    cases.pass("tests/ui/review386/repository_private_keys.rs");
    cases.pass("tests/ui/review386/graphql_skip_readable_search.rs");
    cases.compile_fail("tests/ui/review386/owned_output_skips.rs");
    cases.compile_fail("tests/ui/review386/private_relation_key.rs");
    cases.compile_fail("tests/ui/review386/skipped_relation_key.rs");
    cases.compile_fail("tests/ui/review386/read_false_relation_key.rs");
    cases.compile_fail("tests/ui/review386/input_only_relation_key.rs");
    cases.compile_fail("tests/ui/review386/composite_relation_key.rs");
    cases.compile_fail("tests/ui/review386/self_target_key.rs");
    cases.compile_fail("tests/ui/review386/self_target_renamed.rs");
    cases.compile_fail("tests/ui/review386/self_target_casefold.rs");
    cases.compile_fail("tests/ui/review386/self_target_quoted.rs");
    cases.compile_fail("tests/ui/review386/self_target_unknown.rs");
    cases.compile_fail("tests/ui/review386/private_changed_key.rs");
    cases.compile_fail("tests/ui/review386/composite_changed_key.rs");
    cases.compile_fail("tests/ui/review386/read_false_changed_key.rs");
    cases.compile_fail("tests/ui/review386/input_only_changed_key.rs");
    cases.compile_fail("tests/ui/review386/input_only_relation_order.rs");
    cases.compile_fail("tests/ui/review386/input_only_search.rs");
    cases.compile_fail("tests/ui/review386/read_false_search.rs");
    cases.compile_fail("tests/ui/review386/graphql_skip_search.rs");
    cases.compile_fail("tests/ui/review386/graphql_skip_output_search.rs");
    cases.compile_fail("tests/ui/review386/graphql_visible_false_search.rs");
    cases.compile_fail("tests/ui/review386/graphql_visible_fn_search.rs");
    cases.compile_fail("tests/ui/review386/graphql_guard_search.rs");
    cases.compile_fail("tests/ui/review386/graphql_inaccessible_search.rs");
    cases.compile_fail("tests/ui/review386/graphql_schema_only_skip_output_search.rs");
    cases.compile_fail("tests/ui/review386/graphql_schema_only_visible_false_search.rs");
    cases.compile_fail("tests/ui/review386/graphql_schema_only_visible_fn_search.rs");
    cases.compile_fail("tests/ui/review386/graphql_schema_only_guard_search.rs");
    cases.compile_fail("tests/ui/review386/graphql_schema_only_inaccessible_search.rs");
    cases.compile_fail("tests/ui/review386/input_only_search_json.rs");
    cases.compile_fail("tests/ui/review386/read_false_search_json.rs");
    cases.compile_fail("tests/ui/review386/graphql_skip_search_json.rs");
    cases.compile_fail("tests/ui/review386/input_only_relation_search.rs");
    cases.compile_fail("tests/ui/review386/input_only_relation_filter.rs");
}
