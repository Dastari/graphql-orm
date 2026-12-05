#!/usr/bin/env bash
set -euo pipefail

if (( $# > 1 )) || [[ $# == 1 && $1 != --nextest ]]; then
  echo "usage: $0 [--nextest]" >&2
  exit 2
fi
runner=${1:-}

# The selected tests own their loopback endpoints and use synthetic credentials.
# Keep proxy configuration from routing those requests outside the fixture.
unset HTTP_PROXY HTTPS_PROXY ALL_PROXY http_proxy https_proxy all_proxy
unset S3_TEST_ENDPOINT S3_TEST_BUCKET S3_TEST_REGION S3_TEST_ACCESS_KEY S3_TEST_SECRET_KEY S3_TEST_PATH_STYLE
export NO_PROXY=127.0.0.1,localhost
export no_proxy=127.0.0.1,localhost

result_dir=$(mktemp -d)
trap 'rm -rf -- "$result_dir"' EXIT

run_owned_test() {
  local test_name=$1
  shift
  if [[ "$runner" == --nextest ]]; then
    # An exact name within one binary can select at most one test.
    # An empty match fails, including if the test's ignore status changes.
    cargo nextest run -p graphql-orm-storage --locked --color never --no-default-features \
      --features s3 --test storage_s3 --no-tests fail -- "$test_name" --exact "$@"
    return
  fi
  local result_log="$result_dir/$test_name.log"
  cargo test -p graphql-orm-storage --locked --color never --no-default-features \
    --features s3 --test storage_s3 "$test_name" -- --exact "$@" \
    --color never --test-threads=1 2>&1 | tee "$result_log"
  # HTTPS emits child summaries too. Require the final parent summary, not an
  # earlier child pass, so an empty or incorrectly filtered target fails closed.
  if ! awk '/^test result:/ { final_result = $0 } END { exit !(final_result ~ /^test result: ok\. [1-9][0-9]* passed;/) }' "$result_log"; then
    echo "S3 security gate: storage_s3::$test_name did not execute passing parent tests" >&2
    exit 1
  fi
}

run_owned_test s3_integration::single_attempt_delete_does_not_replay_after_lost_response_and_replacement
run_owned_test s3_integration::s3_errors_are_classified_from_structured_metadata
run_owned_test s3_integration::conditional_put_is_one_attempt_after_a_lost_response
run_owned_test s3_integration::conditional_multipart_completion_is_one_attempt_after_a_lost_response
run_owned_test s3_integration::answered_conditional_put_failures_keep_their_classification
run_owned_test s3_integration::conditional_create_probe_refuses_a_provider_that_ignores_if_none_match
run_owned_test s3_integration::conditional_creates_require_a_verified_provider
run_owned_test s3_integration::copy_blob_percent_encodes_copy_source_header
run_owned_test s3_integration::s3_refuses_plaintext_http_without_explicit_opt_in
run_owned_test s3_integration::env_test_helper_opts_into_plaintext_http_for_http_endpoints
# Automatic multipart buffer budget and abort, on owned loopback servers.
run_owned_test s3_buffer_budget::default_budget_keeps_at_most_four_parts_in_flight
run_owned_test s3_buffer_budget::a_larger_budget_keeps_the_four_part_limit
run_owned_test s3_buffer_budget::a_16_mib_budget_keeps_two_parts_in_flight
run_owned_test s3_buffer_budget::a_zero_budget_sends_one_part_at_a_time
run_owned_test s3_buffer_budget::a_part_larger_than_the_budget_runs_alone
run_owned_test s3_buffer_budget::a_refused_part_aborts_the_upload
run_owned_test s3_buffer_budget::a_refused_conditional_completion_aborts_the_upload
run_owned_test s3_buffer_budget::a_cancelled_write_aborts_the_upload
run_owned_test s3_https_transport::owned_https_transport_fixture --ignored
# Resumable multipart conformance on a test-owned, digest-pinned S3 server.
run_owned_test s3_multipart::owned_s3_passes_the_multipart_conformance_suite --ignored
