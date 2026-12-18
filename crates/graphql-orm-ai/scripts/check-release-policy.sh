#!/usr/bin/env bash
set -euo pipefail

if [[ $# -ne 1 ]]; then
  echo "usage: scripts/check-release-policy.sh <base-revision>" >&2
  exit 2
fi

base_ref=$1
script_dir=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd)
crate_dir=$(cd -- "${script_dir}/.." && pwd)
repository_root=$(git -C "${crate_dir}" rev-parse --show-toplevel)
crate_prefix=${crate_dir#"${repository_root}/"}

git -C "${repository_root}" cat-file -e "${base_ref}^{commit}" 2>/dev/null || {
  echo "release-policy: base revision does not exist: ${base_ref}" >&2
  exit 2
}
base=$(git -C "${repository_root}" merge-base "${base_ref}" HEAD)

if ! git -C "${repository_root}" cat-file -e \
  "${base}:${crate_prefix}/Cargo.toml" 2>/dev/null; then
  echo "release-policy: package is new relative to the base revision"
  exit 0
fi

changed=$(git -C "${repository_root}" diff --name-only \
  --relative="${crate_prefix}" "${base}"...HEAD -- "${crate_prefix}")

if [[ -z "${changed}" ]]; then
  echo "release-policy: no committed changes"
  exit 0
fi

has_change() {
  grep -Fxq "$1" <<<"${changed}"
}

public_changed=false
if grep -Eq '^(src/.*\.rs|Cargo\.toml)$' <<<"${changed}"; then
  public_changed=true
fi

if [[ "${public_changed}" == true ]]; then
  has_change README.md || {
    echo "release-policy: public/runtime changes require README.md" >&2
    exit 1
  }
  has_change CHANGELOG.md || {
    echo "release-policy: public/runtime changes require CHANGELOG.md" >&2
    exit 1
  }
  has_change MIGRATION.md || {
    echo "release-policy: public/runtime changes require MIGRATION.md" >&2
    exit 1
  }

  current_version=$(awk -F ' *= *' '/^version = / {gsub(/"/, "", $2); print $2; exit}' "${crate_dir}/Cargo.toml")
  baseline_version=$(git -C "${repository_root}" show \
    "${base}:${crate_prefix}/Cargo.toml" |
    awk -F ' *= *' '/^version = / {gsub(/"/, "", $2); print $2; exit}')
  if [[ -z "${current_version}" || -z "${baseline_version}" ]]; then
    echo "release-policy: could not read current/baseline package version" >&2
    exit 1
  fi
  if [[ "${current_version}" == "${baseline_version}" ]]; then
    echo "release-policy: public/runtime changes require a SemVer version change" >&2
    exit 1
  fi
  highest=$(printf '%s\n%s\n' "${baseline_version}" "${current_version}" | sort -V | tail -n 1)
  if [[ "${highest}" != "${current_version}" ]]; then
    echo "release-policy: package version must not move backwards" >&2
    exit 1
  fi
fi

extract_schema_version() {
  local matches count value
  matches=$(sed -n 's/^[[:space:]]*pub const AI_SCHEMA_MODULE_VERSION: &str = "\([^"]*\)";[[:space:]]*$/\1/p')
  if [[ -z "${matches}" ]]; then
    return 1
  fi
  count=$(printf '%s\n' "${matches}" | wc -l)
  if [[ "${count}" -ne 1 ]]; then
    return 1
  fi
  value=${matches}
  if [[ -z "${value}" ]]; then
    return 1
  fi
  printf '%s\n' "${value}"
  return 0
}

read_worktree_schema_version() {
  local candidate value
  for candidate in \
    "${crate_dir}/src/persistence/schema_module.rs" \
    "${crate_dir}/src/persistence.rs"; do
    if [[ -f "${candidate}" ]]; then
      if value=$(extract_schema_version <"${candidate}"); then
        printf '%s\n' "${value}"
        return 0
      fi
    fi
  done
  return 0
}

read_baseline_schema_version() {
  local rel_path value
  for rel_path in \
    "src/persistence/schema_module.rs" \
    "src/persistence.rs"; do
    if [[ "$(git -C "${repository_root}" cat-file -t \
      "${base}:${crate_prefix}/${rel_path}" 2>/dev/null || true)" == "blob" ]]; then
      if value=$(git -C "${repository_root}" show \
        "${base}:${crate_prefix}/${rel_path}" | extract_schema_version); then
        printf '%s\n' "${value}"
        return 0
      fi
    fi
  done
  return 0
}

if grep -Eq '^src/persistence(\.rs|/.+\.rs)$' <<<"${changed}"; then
  has_change MIGRATION.md || {
    echo "release-policy: persistence changes require MIGRATION.md" >&2
    exit 1
  }
  current_schema=$(read_worktree_schema_version)
  if [[ -z "${current_schema}" ]]; then
    echo "release-policy: current AI_SCHEMA_MODULE_VERSION unreadable" >&2
    exit 1
  fi
  baseline_schema=$(read_baseline_schema_version)
  if [[ -z "${baseline_schema}" ]]; then
    echo "release-policy: baseline AI_SCHEMA_MODULE_VERSION unreadable" >&2
    exit 1
  fi
  # Standalone companion declarations affect generated write hooks only.
  # Keep the version gate for any other line, including a mixed diff.
  companion='^[[:space:]]*changed_companions = \[crate::projections::Ai(Session|Run|Message|Attachment|Approval)Summary\],$'
  if [[ "${current_schema}" == "${baseline_schema}" ]] &&
    ! git -C "${repository_root}" diff --quiet -I "${companion}" "${base}" HEAD -- \
      "${crate_prefix}/src/persistence.rs" "${crate_prefix}/src/persistence"; then
    echo "release-policy: persistence changes require a new schema-module version" >&2
    exit 1
  fi
fi

echo "release-policy: readme, changelog, migration, crate-version, and schema-version checks passed"
