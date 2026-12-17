#!/usr/bin/env bash
set -euo pipefail

usage() {
  echo "usage: scripts/check-ai-provider-lanes.sh [test|check|clippy|doc] [provider-feature]" >&2
  echo "       scripts/check-ai-provider-lanes.sh --list" >&2
}

if [[ $# -gt 2 ]]; then
  usage
  exit 2
fi

mode=${1:-test}
selected=${2:-}
providers=(
  provider-openai
  provider-anthropic
  provider-xai
  provider-ollama
  provider-openai-compatible
  provider-chat-completions
  local-harness
  provider-codex-app-server
  provider-grok-acp
  provider-claude-code
  provider-antigravity-acp
)

# `--list` prints the provider lanes as a JSON array so a caller that fans the
# lanes across separate runners, each with its own `target/`, derives the set
# from this script instead of restating it.
if [[ "${mode}" == "--list" ]]; then
  if [[ $# -gt 1 ]]; then
    usage
    exit 2
  fi
  printf '['
  for index in "${!providers[@]}"; do
    if [[ "${index}" -gt 0 ]]; then
      printf ','
    fi
    printf '"%s"' "${providers[${index}]}"
  done
  printf ']\n'
  exit 0
fi

case "${mode}" in
  test|check|clippy|doc) ;;
  *)
    echo "provider-lanes: unsupported mode: ${mode}" >&2
    exit 2
    ;;
esac

if [[ -n "${selected}" ]]; then
  found=false
  for provider in "${providers[@]}"; do
    if [[ "${provider}" == "${selected}" ]]; then
      found=true
      providers=("${selected}")
      break
    fi
  done
  if [[ "${found}" != true ]]; then
    echo "provider-lanes: unsupported provider feature: ${selected}" >&2
    exit 2
  fi
fi

repository_root=$(git rev-parse --show-toplevel)
cd "${repository_root}"

run_tests() {
  local features=$1
  local format_arg=${2:-}
  if [[ $# -gt 2 ]]; then
    echo "provider-lanes: run_tests does not accept test filters (use run_lib_filtered_tests)" >&2
    exit 2
  fi
  if [[ "${GRAPHQL_ORM_AI_NEXTEST:-0}" == 1 ]]; then
    case "${format_arg}" in
      "")
        cargo nextest run -p graphql-orm-ai --no-default-features --features "${features}" --locked
        ;;
      --cargo-message-format=json)
        cargo nextest run -p graphql-orm-ai --no-default-features --features "${features}" --locked --cargo-message-format=json
        ;;
      *)
        echo "provider-lanes: unsupported run_tests option for nextest: ${format_arg}" >&2
        exit 2
        ;;
    esac
    cargo test -p graphql-orm-ai --no-default-features --features "${features}" --locked --doc
  else
    case "${format_arg}" in
      "")
        cargo test -p graphql-orm-ai --no-default-features --features "${features}" --locked
        ;;
      --message-format=json)
        cargo test -p graphql-orm-ai --no-default-features --features "${features}" --locked --message-format=json
        ;;
      *)
        echo "provider-lanes: unsupported run_tests option for cargo test: ${format_arg}" >&2
        exit 2
        ;;
    esac
  fi
}

run_lib_filtered_tests() {
  local features=$1
  local filter=$2
  local format_arg=${3:-}
  if [[ $# -gt 3 ]]; then
    echo "provider-lanes: run_lib_filtered_tests accepts at most one format option" >&2
    exit 2
  fi
  if [[ "${GRAPHQL_ORM_AI_NEXTEST:-0}" == 1 ]]; then
    case "${format_arg}" in
      "")
        cargo nextest run -p graphql-orm-ai --no-default-features --features "${features}" --locked --lib "${filter}"
        ;;
      --cargo-message-format=json)
        cargo nextest run -p graphql-orm-ai --no-default-features --features "${features}" --locked --lib --cargo-message-format=json "${filter}"
        ;;
      *)
        echo "provider-lanes: unsupported run_lib_filtered_tests option for nextest: ${format_arg}" >&2
        exit 2
        ;;
    esac
  else
    case "${format_arg}" in
      "")
        scripts/run-filtered-cargo-test.sh -p graphql-orm-ai --no-default-features --features "${features}" --locked --lib "${filter}"
        ;;
      --message-format=json)
        scripts/run-filtered-cargo-test.sh -p graphql-orm-ai --no-default-features --features "${features}" --locked --lib --message-format=json "${filter}"
        ;;
      *)
        echo "provider-lanes: unsupported run_lib_filtered_tests option for cargo test: ${format_arg}" >&2
        exit 2
        ;;
    esac
  fi
}

prune_test_executables() {
  local artifacts=$1
  python3 - "${artifacts}" <<'PYTHON'
import json
from pathlib import Path
import sys

executables = set()
for line in Path(sys.argv[1]).read_text().splitlines():
    try:
        artifact = json.loads(line)
    except json.JSONDecodeError:
        continue  # Test harness output is not Cargo JSON.
    if not isinstance(artifact, dict):
        continue
    if (artifact.get("reason") == "compiler-artifact"
            and artifact.get("profile", {}).get("test")
            and artifact.get("executable")):
        path = Path(artifact["executable"])
        if path.parent.name == "deps" and path.parent.parent.name == "debug":
            executables.add(path)
for path in executables:
    path.unlink(missing_ok=True)
print(f"provider-lanes: pruned {len(executables)} completed test executable(s)")
PYTHON
}

for provider in "${providers[@]}"; do
  lane_started=${SECONDS}
  features="sqlite,${provider}"
  echo "provider-lanes: ${mode} ${provider}"
  case "${mode}" in
    test)
      # The ordinary AI library and its large unit-test harness can otherwise
      # compile together and exhaust a hosted runner. Build the harness first;
      # retain normal build parallelism for the remaining, smaller targets.
      CARGO_BUILD_JOBS=1 cargo test -p graphql-orm-ai --no-default-features \
        --features "${features}" --locked --lib --no-run
      if [[ "${GRAPHQL_ORM_AI_PRUNE_TEST_EXECUTABLES:-0}" == 1 ]]; then
        # Cargo identifies the exact executables for this lane, including fresh
        # cached artifacts. Prune only after all tests/doc-tests have succeeded;
        # retain dependency libraries, build scripts and other packages' tests.
        artifacts=$(mktemp)
        trap 'rm -f "${artifacts}"' EXIT
        if [[ "${GRAPHQL_ORM_AI_NEXTEST:-0}" == 1 ]]; then
          run_tests "${features}" --cargo-message-format=json | tee "${artifacts}"
        else
          run_tests "${features}" --message-format=json | tee "${artifacts}"
        fi
        prune_test_executables "${artifacts}"
        rm -f "${artifacts}"
        trap - EXIT
      else
        run_tests "${features}"
      fi
      ;;
    check)
      cargo check -p graphql-orm-ai --all-targets --no-default-features \
        --features "${features}" --locked
      ;;
    clippy)
      cargo clippy -p graphql-orm-ai --all-targets --no-default-features \
        --features "${features}" --locked -- -D warnings
      ;;
    doc)
      RUSTDOCFLAGS="-D warnings -D missing_docs" \
        cargo doc -p graphql-orm-ai --no-default-features \
          --features "${features}" --no-deps --locked
      ;;
  esac
  echo "provider-lanes: ${mode} ${provider} passed in $((SECONDS - lane_started))s"

  if [[ "${provider}" == "provider-codex-app-server" ]]; then
    media_started=${SECONDS}
    media_features="sqlite,${provider},tool-media-image"
    echo "provider-lanes: ${mode} ${provider}+tool-media-image"
    case "${mode}" in
      test)
        CARGO_BUILD_JOBS=1 cargo test -p graphql-orm-ai --no-default-features \
          --features "${media_features}" --locked --lib --no-run
        if [[ "${GRAPHQL_ORM_AI_PRUNE_TEST_EXECUTABLES:-0}" == 1 ]]; then
          artifacts=$(mktemp)
          trap 'rm -f "${artifacts}"' EXIT
          if [[ "${GRAPHQL_ORM_AI_NEXTEST:-0}" == 1 ]]; then
            run_lib_filtered_tests "${media_features}" tool_media --cargo-message-format=json | tee "${artifacts}"
          else
            run_lib_filtered_tests "${media_features}" tool_media --message-format=json | tee "${artifacts}"
          fi
          prune_test_executables "${artifacts}"
          rm -f "${artifacts}"
          trap - EXIT
        else
          run_lib_filtered_tests "${media_features}" tool_media
        fi
        ;;
      check)
        cargo check -p graphql-orm-ai --all-targets --no-default-features \
          --features "${media_features}" --locked
        ;;
      clippy)
        cargo clippy -p graphql-orm-ai --all-targets --no-default-features \
          --features "${media_features}" --locked -- -D warnings
        ;;
      doc)
        RUSTDOCFLAGS="-D warnings -D missing_docs" \
          cargo doc -p graphql-orm-ai --no-default-features \
            --features "${media_features}" --no-deps --locked
        ;;
    esac
    echo "provider-lanes: ${mode} ${provider}+tool-media-image passed in $((SECONDS - media_started))s"
  fi

  if [[ "${provider}" == "provider-claude-code" ]]; then
    coexist_started=${SECONDS}
    coexist_features="sqlite,provider-codex-app-server,provider-grok-acp,provider-claude-code"
    echo "provider-lanes: ${mode} ${provider}+coexistence"
    case "${mode}" in
      test)
        CARGO_BUILD_JOBS=1 cargo test -p graphql-orm-ai --no-default-features \
          --features "${coexist_features}" --locked --lib --no-run
        if [[ "${GRAPHQL_ORM_AI_PRUNE_TEST_EXECUTABLES:-0}" == 1 ]]; then
          artifacts=$(mktemp)
          trap 'rm -f "${artifacts}"' EXIT
          if [[ "${GRAPHQL_ORM_AI_NEXTEST:-0}" == 1 ]]; then
            run_lib_filtered_tests "${coexist_features}" adapter_identity --cargo-message-format=json | tee "${artifacts}"
          else
            run_lib_filtered_tests "${coexist_features}" adapter_identity --message-format=json | tee "${artifacts}"
          fi
          prune_test_executables "${artifacts}"
          rm -f "${artifacts}"
          trap - EXIT
        else
          run_lib_filtered_tests "${coexist_features}" adapter_identity
        fi
        ;;
      check)
        cargo check -p graphql-orm-ai --all-targets --no-default-features \
          --features "${coexist_features}" --locked
        ;;
      clippy)
        cargo clippy -p graphql-orm-ai --all-targets --no-default-features \
          --features "${coexist_features}" --locked -- -D warnings
        ;;
      doc)
        RUSTDOCFLAGS="-D warnings -D missing_docs" \
          cargo doc -p graphql-orm-ai --no-default-features \
            --features "${coexist_features}" --no-deps --locked
        ;;
    esac
    echo "provider-lanes: ${mode} ${provider}+coexistence passed in $((SECONDS - coexist_started))s"
  fi

  if [[ "${provider}" == "provider-antigravity-acp" ]]; then
    coexist_started=${SECONDS}
    coexist_features="sqlite,provider-codex-app-server,provider-grok-acp,provider-claude-code,provider-antigravity-acp"
    echo "provider-lanes: ${mode} ${provider}+coexistence"
    case "${mode}" in
      test)
        CARGO_BUILD_JOBS=1 cargo test -p graphql-orm-ai --no-default-features \
          --features "${coexist_features}" --locked --lib --no-run
        if [[ "${GRAPHQL_ORM_AI_PRUNE_TEST_EXECUTABLES:-0}" == 1 ]]; then
          artifacts=$(mktemp)
          trap 'rm -f "${artifacts}"' EXIT
          if [[ "${GRAPHQL_ORM_AI_NEXTEST:-0}" == 1 ]]; then
            run_lib_filtered_tests "${coexist_features}" adapter_identity --cargo-message-format=json | tee "${artifacts}"
          else
            run_lib_filtered_tests "${coexist_features}" adapter_identity --message-format=json | tee "${artifacts}"
          fi
          prune_test_executables "${artifacts}"
          rm -f "${artifacts}"
          trap - EXIT
        else
          run_lib_filtered_tests "${coexist_features}" adapter_identity
        fi
        ;;
      check)
        cargo check -p graphql-orm-ai --all-targets --no-default-features \
          --features "${coexist_features}" --locked
        ;;
      clippy)
        cargo clippy -p graphql-orm-ai --all-targets --no-default-features \
          --features "${coexist_features}" --locked -- -D warnings
        ;;
      doc)
        RUSTDOCFLAGS="-D warnings -D missing_docs" \
          cargo doc -p graphql-orm-ai --no-default-features \
            --features "${coexist_features}" --no-deps --locked
        ;;
    esac
    echo "provider-lanes: ${mode} ${provider}+coexistence passed in $((SECONDS - coexist_started))s"
  fi
done

echo "provider-lanes: ${mode} passed for ${#providers[@]} explicit lane(s)"
