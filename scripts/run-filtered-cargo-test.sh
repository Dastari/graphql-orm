#!/usr/bin/env bash
set -euo pipefail

# Run `cargo test "$@"` and fail if the run passes zero tests.
# Plain `cargo test` exits 0 when a test-name filter matches nothing; workflows
# must use this wrapper (or `cargo nextest run`, which fails on zero tests) for
# every filtered test invocation.

if (( $# == 0 )); then
  echo "usage: $0 <cargo test args...>" >&2
  exit 2
fi

log=$(mktemp)
trap 'rm -f -- "$log"' EXIT

CARGO_TERM_COLOR=never cargo test "$@" 2>&1 | tee "$log"

if ! awk '
  {
    line = $0
    gsub(/\033\[[0-9;]*[A-Za-z]/, "", line)
    gsub(/\033\([A-Za-z0-9]/, "", line)
    if (line ~ /^test result: ok\. [1-9][0-9]* passed;/) {
      found = 1
    }
  }
  END { exit !found }
' "$log"; then
  echo "filtered cargo test: matched zero passing tests (cargo test $*)" >&2
  exit 1
fi
