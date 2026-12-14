#!/usr/bin/env python3
"""Check the CI and release supply-chain rules for workflows and test images.

The rules are:

- Every remote action is pinned to a full 40-character commit SHA and carries a
  version comment. A local action must be one of the reviewed actions under
  `.github/actions`, whose steps follow the same rules as a lane's.
- Every `dtolnay/rust-toolchain` step selects a reviewed numeric toolchain:
  either the reviewed release-branch commit for the workspace baseline, or an
  explicit numeric `toolchain:` input. Floating `stable`, `beta` and `nightly`
  selections are rejected.
- A job that holds any write permission (contents, OIDC tokens, attestations,
  ...) runs no third-party build. It uses only the first-party checkout,
  artifact download and attestation actions, runs no compiler, interpreter,
  package manager or repository script, and consumes its assets from a
  read-only job whose output digest it verifies before use.
- Workflow-level permissions are read-only.
- A job may call only a reusable workflow in this repository. It passes an
  explicit read-only token and no secrets, and a release lane passes the release
  commit and selects the release mode.
- The called workflow has no other trigger and sets no concurrency, secrets or
  environment. Each job first checks out the commit it is given, and only that
  repository. No step can be skipped or tolerated, no command can hide a
  failure, and an expression can only switch between two literals for CI. Lanes
  and release jobs set only reviewed environment variables.
- The release `guard` keeps the protected `release` environment, and its steps
  equal a reviewed literal. Every other release job needs it and runs for exactly
  one validation profile.
- The publishers verify the bundle with the exact reviewed steps before they
  attest, tag or publish it.
- Each profile's validator needs `guard` and every job of its profile that does
  not publish. That set comes from the workflow, so a new lane cannot be left
  out. Inline release lanes follow the same step rules as shared lanes.
- Bundle jobs keep only reviewed job keys and equal their reviewed step lists.
- Scoped release validation pins the commands of `replay-scoped-integrity` and
  `replay-scoped-positive` and the reviewed steps of `replay-scoped-validate`.
- Every workflow job runs on a reviewed GitHub-hosted runner label (no
  `self-hosted` or custom runner labels).
- `ci.yml` keeps an unfiltered `pull_request` trigger and sets neither
  `BASH_ENV` nor a default shell.
- Every filtered `cargo test` invocation in workflows and called scripts uses
  the reviewed `scripts/run-filtered-cargo-test.sh` wrapper (or `cargo nextest
  run` without weakening options such as `--no-tests`, `--no-run`, `--list`,
  `--partition`, or config overrides), so a filter matching zero tests always
  fails. `.config/nextest.toml` may not set `default-filter` or weaken
  `no-tests`.
- Workflow-called shell scripts must enable `set -euo pipefail` (without
  disabling `errexit` or `pipefail` via `set`, `builtin set`, or `shopt`), must
  not write `GITHUB_ENV` or `GITHUB_PATH`, must not run indirect shells (`eval`,
  `sh`/`bash`/`dash` `-c`, heredoc, here-string, or piped stdin), must not
  suppress test command or test-wrapper failure (`||`, `!`, `if`, `&`, or a
  `trap` that exits `0`), and may set only reviewed Cargo/environment variables.
  Self-checking test runners are digest-pinned.
- Each lane that has no counterpart in the qualified release runs its named
  commands. CI runs this check and its tests.
- Container images used by tests and local compose files are pinned by digest,
  and compose files publish ports on IPv4 loopback only, without fixed
  default passwords.
- Literal Docker/Podman run image arguments in scanned test sources must also
  carry a digest when untagged (otherwise they pull latest). This static check
  does not cover names/tags assembled from separate values, dynamic images, or
  files outside the scanned test/support directories. It is not a Rust parser.

A bare runner Python has no YAML library, so `workflow_yaml.py` reads the one
strict spelling these files use. A file in any other spelling fails the check.
That strictness also keeps the indentation-based helpers below exact. The checks
run on any checkout passed with `--root`.

For the lanes of the qualified release, `check-replay-release-positive.py` pins
the commands.
"""

import argparse
import hashlib
import re
import shlex
import sys
import tomllib
from pathlib import Path

import reviewed_release_steps
import workflow_yaml

# The release-branch commit of dtolnay/rust-toolchain whose default toolchain is
# the reviewed workspace compiler baseline (docs/operations/release/process.md).
REVIEWED_TOOLCHAIN_REFS = {
    "cf201f30d2291af293e25b32e435b13c42d51aaf": "1.97.1",
}
NUMERIC_TOOLCHAIN = re.compile(r"\d+\.\d+\.\d+")
MATRIX_TOOLCHAIN = "${{ matrix.toolchain }}"
PROVIDER_MATRIX = "${{ fromJSON(needs.ai-provider-matrix.outputs.providers) }}"
PINNED_ACTION = re.compile(r"[A-Za-z0-9_.-]+/[A-Za-z0-9_./-]+@[0-9a-f]{40}")
IMAGE_DIGEST = re.compile(r"@sha256:[0-9a-f]{64}$")
LOCAL_WORKFLOW = re.compile(r"\./\.github/workflows/[A-Za-z0-9_-]+\.ya?ml")
# The one step a shared lane may run for CI only: it installs test tools.
CI_ONLY_STEP = "./.github/actions/ci-rust-test-tools"
# Where a reviewed change to a pinned workflow part needs its matching edit.
THIS_SCRIPT = "scripts/check-workflow-supply-chain.py"
REVIEWED_STEPS = "scripts/reviewed_release_steps.py"
OWNED_POSTGRES_ACTION = "./.github/actions/owned-postgres-complete"
# The reviewed local actions. The two that only prepare a runner need shell that a
# lane may not use, so the SHA-256 of their script is pinned instead.
LOCAL_ACTIONS = {
    CI_ONLY_STEP: "72d83e217fd5cf5c4fdb3168d6d8c4b445c2cf7626047014271c8812dac422e7",
    "./.github/actions/reclaim-runner-disk": "9342d4ac4fda04a0ea51931fa329c2ba19b26573248d4aa7f01bae4edecfbd2b",
    OWNED_POSTGRES_ACTION: None,
}

# The only computed value in a shared lane: one literal for CI, one for a release.
CI_SWITCH = re.compile(r"\$\{\{ inputs\.ci && '([^']*)' \|\| '([^']*)' \}\}")
EXPRESSION = re.compile(r"\$\{\{.*?\}\}", re.S)
# Allowed keys. Anything else, such as `if`, `environment` or `concurrency` on a
# lane job, needs a reviewed change here.
LANE_WORKFLOW_KEYS = {"name", "on", "permissions", "env", "jobs"}
LANE_JOB_KEYS = {"runs-on", "timeout-minutes", "permissions", "env", "steps"}
CALLER_KEYS = {"name", "if", "needs", "permissions", "uses", "with"}
CI_WORKFLOW_KEYS = {"name", "on", "concurrency", "env", "permissions", "jobs"}
WORKSPACE_INTEGRITY_KEYS = {"name", "if", "runs-on", "timeout-minutes", "permissions", "steps"}
RELEASE_WORKFLOW_KEYS = {"name", "on", "permissions", "concurrency", "env", "jobs"}
RELEASE_LANE_KEYS = LANE_JOB_KEYS | {"name", "if", "needs", "strategy", "outputs"}
GUARD_KEYS = {"name", "runs-on", "timeout-minutes", "environment", "permissions", "steps"}
STEP_KEYS = {"id", "name", "uses", "with", "env", "run"}
CHECKOUT_INPUTS = {"persist-credentials", "ref", "fetch-depth"}
# Every non-calling workflow job must run on a reviewed GitHub-hosted runner.
REVIEWED_RUNNERS = {"ubuntu-latest", "ubuntu-24.04", "ubuntu-22.04"}
# Reviewed wrapper that fails when a filtered `cargo test` runs zero passing tests.
FILTERED_TEST_SCRIPT = "scripts/run-filtered-cargo-test.sh"
FILTERED_TEST_SCRIPT_SHA256 = "7a3c21940cc621f0b1c18a70aa5d16397a02b6b42f8ce9e5180a4d4d9e262598"
# Positive allowlists for `cargo` invocations in workflows, actions and called scripts.
# Bare `cargo test` may only be unfiltered and use reviewed options; any test filter,
# `--ignored`, `--skip`, or unreviewed option must use FILTERED_TEST_SCRIPT or nextest.
REVIEWED_CARGO_SUBCOMMANDS = {
    "build", "check", "clippy", "cyclonedx", "doc", "fmt", "metadata",
    "nextest", "run", "semver-checks", "test", "tree",
}
CARGO_TEST_ALLOWED_FLAGS = {"--locked", "--no-default-features", "--lib", "--doc", "--all-targets", "--no-run"}
CARGO_TEST_ALLOWED_VALUE_OPTS = {
    "-p", "--package", "--features", "--manifest-path", "--target-dir", "--test", "--message-format",
}
LIBTEST_ALLOWED_FLAGS = {"--include-ignored", "--nocapture"}
LIBTEST_ALLOWED_VALUE_OPTS = {"--test-threads"}
NEXTEST_ALLOWED_FLAGS = {
    "--locked", "--frozen", "--offline", "--no-default-features",
    "--workspace", "--lib", "--bins", "--tests", "--examples", "--benches",
    "--all-targets", "--release", "-r",
    "--no-fail-fast", "--fail-fast", "--no-capture", "--nocapture",
    "--ignore-default-filter", "--hide-progress-bar",
    "-v", "--verbose", "-q", "--quiet", "--cargo-verbose", "--cargo-quiet",
}
NEXTEST_ALLOWED_VALUE_OPTS = {
    "-p", "--package", "--exclude", "--features", "--manifest-path", "--target-dir", "--target",
    "--test", "--bin", "--example", "--bench",
    "--profile", "--cargo-profile", "--run-ignored", "--test-threads", "-j", "--jobs",
    "--retries", "--max-fail", "-E", "--filterset",
    "--cargo-message-format", "--no-tests",
    "--color", "--status-level", "--final-status-level",
    "--failure-output", "--success-output", "--show-progress",
}
NEXTEST_WEAKENING_OPTS = {
    "--no-run", "--list", "--partition",
    "--config-file", "--tool-config-file", "--user-config-file",
}
NEXTEST_ALLOWED_VAR_ARGS = {("scripts/check-ai-provider-lanes.sh", "${filter}")}
SHELL_INTERPRETERS = {"sh", "bash", "dash", "ash", "ksh", "zsh"}
NEXTEST_AFTER_DD_FLAGS = {
    "--ignored", "--include-ignored", "--exact", "--nocapture",
    "--show-output", "--quiet", "-q",
}
NEXTEST_AFTER_DD_VALUE_OPTS = {"--skip", "--test-threads", "--color", "--format"}
NEXTEST_AFTER_DD_WEAKENING_OPTS = {"--list"}
# Workflow-called scripts that already verify a nonzero passing-test count themselves.
# Each entry pins its SHA-256 digest and required check patterns.
SELF_CHECKING_TEST_SCRIPTS = {
    "scripts/run-owned-s3-security-tests.sh": (
        "2657ad7eb38ccca176f0b8e73683a0d23ce080058090d38cf73cf0bd625bf5eb",
        ("^test result: ok\\. [1-9][0-9]* passed;", "--no-tests fail"),
    ),
    "scripts/run-security-test-targets.sh": (
        "5c4f3ba2eb567ca1778234abc0b2e1716165d27be5994527781103f2783a6998",
        ("^test result: ok\\. [1-9][0-9]* passed;",),
    ),
}
# Reviewed extra arguments that check-ai-provider-lanes.sh may pass to `run_tests`.
AI_RUN_TESTS_ALLOWED_EXTRA = {"--message-format=json", "--cargo-message-format=json"}
# Reviewed Cargo variables that workflow-called scripts may set.
SCRIPT_CARGO_ENV = {
    "CARGO_BUILD_JOBS", "CARGO_INCREMENTAL",
    "CARGO_PROFILE_DEV_DEBUG", "CARGO_PROFILE_TEST_DEBUG",
    "CARGO_TERM_COLOR", "CARGO_TARGET_DIR",
}
# Shell, loader, and compiler override variables forbidden in workflow-called scripts.
SCRIPT_DISALLOWED_ENV = {
    "BASH_ENV", "ENV", "SHELLOPTS", "BASHOPTS", "PATH",
    "GITHUB_ENV", "GITHUB_PATH",
    "LD_PRELOAD", "LD_LIBRARY_PATH", "DYLD_INSERT_LIBRARIES",
    "PYTHONPATH", "PYTHONSTARTUP",
    "RUSTC", "RUSTC_WRAPPER", "RUSTC_WORKSPACE_WRAPPER", "RUSTUP_TOOLCHAIN",
}
SCRIPT_RUSTFLAGS_ALLOWED = {"crates/graphql-orm-router/fuzz/run.sh"}
SHELL_SEPARATORS = {";", ";;", "&", "&&", "|", "||", "(", ")", "{", "}", "then", "do", "else", "elif"}
# The variables a lane may set. Others, such as BASH_ENV or PATH, can replace or
# skip the commands that follow.
LANE_ENV = {
    "CARGO_BUILD_JOBS", "CARGO_INCREMENTAL", "CARGO_PROFILE_DEV_DEBUG", "CARGO_PROFILE_TEST_DEBUG",
    "GRAPHQL_ORM_AI_CASE", "GRAPHQL_ORM_ARGUMENT_CASE", "GRAPHQL_ORM_FIELD_CASE", "GRAPHQL_ORM_RESOLVER_CASE",
    "GRAPHQL_ORM_TEST_MSSQL_PULL", "INSTALL_NEXTEST", "PROVIDER", "REPLAY_TOOLCHAIN", "RUSTDOCFLAGS",
}
# The variables ci.yml may set. Anything else (such as BASH_ENV, SHELLOPTS, PATH,
# LD_PRELOAD, PYTHONPATH or NEXTEST_NO_TESTS) is rejected.
CI_ENV = LANE_ENV | {
    "BASE_SHA", "GH_TOKEN", "GRAPHQL_ORM_AI_NEXTEST", "GRAPHQL_ORM_AI_PRUNE_TEST_EXECUTABLES",
    "PR_NUMBER", "REPOSITORY",
}
OTHER_WORKFLOW_ENV = CI_ENV | {"SMB_TEST_PULL_POLICY"}
INLINE_WORKFLOW_ENV = CI_ENV | {"PR_BODY", "SOURCE_DATE_EPOCH"}
# Other rustdoc flags can skip the doctests.
DENIED_LINTS = re.compile(r"-D\s*[a-z_:]+(?:\s+-D\s*[a-z_:]+)*")
# A lane may unset only the linker choice that CI's test tools make. Unsetting another
# variable, such as a naming choice, would change what the next command tests.
UNSETTABLE = {"CARGO_TARGET_X86_64_UNKNOWN_LINUX_GNU_LINKER", "CARGO_TARGET_X86_64_UNKNOWN_LINUX_GNU_RUSTFLAGS"}
# The guard, validators, bundle jobs and publishers also pass these to their steps.
RELEASE_STEP_ENV = LANE_ENV | {
    "ARTIFACT_DIGEST", "ARTIFACT_ID", "BUNDLE_DIR", "EXPECTED_CHECKSUMS_SHA256", "GH_TOKEN",
    "GIT_CONFIG_COUNT", "GIT_CONFIG_KEY_0", "GIT_CONFIG_VALUE_0", "INCLUDE_ROUTER", "LANE_RESULTS",
    "PRERELEASE", "RELEASE_APPROVAL", "RELEASE_ID", "ROUTER_APPROVAL", "TARGET_REF", "VALIDATION_PROFILE",
}

# Each release profile's job condition and the job that requires its lanes.
RELEASE_VALIDATORS = {
    "inputs.validation_profile == 'full'": "validate",
    "inputs.validation_profile == 'replay-scoped-positive-v1'": "replay-scoped-validate",
}
# Each publisher's bundle job and the directory it verifies.
PUBLISHERS = {
    "release": ("release-bundle", "release-dist"),
    "release-scoped": ("release-scoped-bundle", "target/scoped-dist"),
}
PUBLISHER_KEYS = {"name", "if", "needs", "permissions", "runs-on", "timeout-minutes", "steps"}
BUNDLE_KEYS = PUBLISHER_KEYS | {"outputs"}
BUNDLE_OUTPUTS = {
    "artifact-id": "${{ steps.bundle.outputs.artifact-id }}",
    "artifact-digest": "${{ steps.bundle.outputs.artifact-digest }}",
    "checksums-sha256": "${{ steps.checksums.outputs.sha256 }}",
}
BUNDLES = {
    "release-bundle": "RELEASE_BUNDLE_STEPS",
    "release-scoped-bundle": "SCOPED_BUNDLE_STEPS",
}
SCOPED_LANE_COMMANDS = {
    "replay-scoped-integrity": [
        "python3 scripts/run-replay-release-positive.py metadata --output target/release-evidence/replay-scoped-integrity",
    ],
    "replay-scoped-positive": [
        'python3 scripts/run-replay-release-positive.py "${REPLAY_TOOLCHAIN}"'
        ' --output "target/release-evidence/replay-scoped-${REPLAY_TOOLCHAIN}"',
    ],
}
# The bundle job builds the router only when the release asks for it.
ROUTER_ONLY = "inputs.include_router_artifact"

# The only actions a job holding write permissions may run.
PUBLISHER_ACTIONS = {
    "actions/checkout",
    "actions/download-artifact",
    "actions/attest-build-provenance",
}
# Build tools, interpreters and package managers, any of which can run code
# from a dependency, a cache or the checked-out tree.
BUILD_TOOLS = re.compile(
    r"(?<![\w./-])(cargo|rustc|rustup|python3?|pip3?|pipx|npm|npx|node|yarn|pnpm"
    r"|make|cmake|docker|bash|sh|source)(?![\w-])"
)
REPOSITORY_SCRIPT = re.compile(r"(?<![\w-])(\./)?(scripts|\.github)/")

# What each lane without a counterpart in the qualified release must run, as whole
# lines of its scripts. check-replay-release-positive.py pins the other lanes.
LANE_COMMANDS = {
    "owned-postgres-complete": [
        "scripts/run-owned-database-lanes.sh postgres",
        "scripts/run-owned-database-lanes.sh postgres-legacy",
    ],
    "dependency-audit": [
        "python3 scripts/install-reviewed-cargo-tool.py cargo-audit",
        "python3 scripts/check-dependency-audit.py",
    ],
    "schema-export": ["scripts/check-schema-export.sh"],
    "ai-harnesses": [
        "cargo test -p graphql-orm-ai-harnesses --locked",
        "cargo test -p graphql-orm-ai-harnesses --locked --features local-transcript-scan",
        "cargo test -p graphql-orm-ai-harnesses --locked --test graphql_control_plane",
    ],
    "ai-mssql-parity": ["scripts/run-owned-database-lanes.sh ai-mssql"],
    "ai-provider-tls": ["scripts/check-ai-provider-tls.sh all"],
    "orm-case-features": [
        "cargo test -p graphql-orm --locked --no-default-features --features sqlite --test write_assurance_contracts"
        " --test empty_filter_semantics --test keyed_changed_subscriptions --test node_ids --test grouped_aggregates"
        " --test subscription_path_order --test composite_subscription_scopes --test operation_catalog_sdl_conformance"
        " --test sqlite_input_disclosure --test client_facing_metadata",
        "scripts/run-filtered-cargo-test.sh -p graphql-orm --locked --no-default-features --features sqlite"
        " --test compile_ui record_version_ui",
    ],
    "orm-sqlite-features": [
        "cargo test -p graphql-orm --locked --features chrono,time --test temporal_bind_compatibility",
        "scripts/run-filtered-cargo-test.sh -p graphql-orm --locked --features chrono,time"
        " --test sqlite_sql_and_metadata_contracts temporal_engine_compatibility::",
        "scripts/run-filtered-cargo-test.sh -p graphql-orm --locked --features chrono,time"
        " --test compile_ui chrono_fields_require_explicit_orm_support",
        "cargo test -p graphql-orm --locked --features sqlite,spatial --test filter_spatial_and_redaction_contracts"
        " --test sqlite_sql_and_metadata_contracts --test sqlite_query_inputs --test sqlite_schema_contracts"
        " --test sqlite_missing_database",
        "scripts/run-filtered-cargo-test.sh -p graphql-orm --locked --features sqlite,spatial"
        " --test compile_ui spatial_field_ui::",
        "cargo test -p graphql-orm --locked --no-default-features --features sqlite,change-journal"
        " --test ordinary_write_pipeline --test dependent_delete_repro --test backup_roundtrip"
        " --test generated_error_sanitization",
        "cargo test -p graphql-orm --locked --features router-protocol --test keyed_changed_subscriptions"
        " --test subscription_path_order --test empty_filter_semantics --test composite_subscription_scopes"
        " --test node_id_version_relations --test link_relation_patterns --test operation_catalog_sdl_conformance"
        " --test sqlite_input_disclosure --test client_facing_metadata",
        "scripts/run-filtered-cargo-test.sh -p graphql-orm --locked --no-default-features --features sqlite,owned-planning-replay"
        " --lib replay_positive",
    ],
    "orm-backend-contracts": [
        "for backend in postgres mssql; do\n"
        'cargo test -p graphql-orm --locked --no-default-features --features "$backend" --test runtime_record_contracts'
        " --test runtime_default_sort",
        "scripts/run-filtered-cargo-test.sh -p graphql-orm --locked --no-default-features --features mssql"
        " --test compile_ui default_sort_ui::",
        "scripts/run-filtered-cargo-test.sh -p graphql-orm --locked --no-default-features --features mssql"
        " --test compile_ui mssql_search_ui::",
        "scripts/run-filtered-cargo-test.sh -p graphql-orm --locked --no-default-features --features mssql"
        " --test compile_ui mssql_temporal_column_ui::",
        "scripts/run-filtered-cargo-test.sh -p graphql-orm --locked --no-default-features --features mssql,chrono,time"
        " --test compile_ui mssql_temporal_column_ui::a_chrono_type_name_cannot_exempt_a_different_resolved_type",
        "for backend in postgres mssql; do\n"
        'cargo test -p graphql-orm --locked --no-default-features --features "$backend,router-protocol"'
        " --test composite_subscription_scopes",
        "cargo test -p graphql-orm --locked --no-default-features --features postgres --test zero_public_write_inputs_backends --test root_object_contracts",
        "cargo test -p graphql-orm --locked --no-default-features --features postgres --test mutation_hook_public_errors"
        " --test write_scope_contracts --test ordered_sort --test internal_relation_keys --test principal_bound_upserts"
        " --test server_only_relation_keys -- --include-ignored --test-threads=1",
        "scripts/run-owned-database-lanes.sh postgres-client-tls",
        "cargo test -p graphql-orm --locked --no-default-features --features mssql --lib"
        " --test complete_group_pages_unsupported",
        "scripts/run-filtered-cargo-test.sh -p graphql-orm --locked --no-default-features --features postgres,chrono --lib chrono",
        "scripts/run-filtered-cargo-test.sh -p graphql-orm --locked --no-default-features --features mssql,chrono --lib chrono",
        "cargo test -p graphql-orm --locked --no-default-features --features mssql-rustls --lib",
        "for backend in mssql mssql-rustls; do\n"
        'cargo test -p graphql-orm --locked --no-default-features --features "$backend" --test mssql_federation_contracts'
        " --test runtime_record_contracts --test runtime_schema_ir --test composite_primary_keys"
        " --test zero_public_write_inputs_backends --test root_object_contracts --test mssql_owned_connections"
        " --test mssql_owned_queries"
        " --test mssql_owned_writes",
        "cargo test -p graphql-orm --locked --no-default-features --features sqlite,mssql,router-protocol"
        " --test composed_root_sets_contracts --test ui_composed",
    ],
    "standalone-fixtures": [
        "bash scripts/check-backup-backend-fixture.sh",
        "cargo test --manifest-path crates/graphql-orm/tests/fixtures/ai-backup-preflight/Cargo.toml"
        " --target-dir target/fixtures --locked",
        "cargo clippy --manifest-path crates/graphql-orm/tests/fixtures/ai-backup-preflight/Cargo.toml"
        " --target-dir target/fixtures --locked --all-targets -- -D warnings",
        "cargo test --manifest-path skills/verify/Cargo.toml --target-dir target/fixtures --locked",
    ],
}
# The naming that a lane's command must build with. Without it, the command repeats
# the default suite.
LANE_NAMING = {
    "orm-case-features": ("snake_case", "--test write_assurance_contracts"),
    "orm-sqlite-features": ("PascalCase", "--test keyed_changed_subscriptions"),
    "ai-harnesses": ("PascalCase", "--test graphql_control_plane"),
}
NAMING_ENV = ["GRAPHQL_ORM_RESOLVER_CASE", "GRAPHQL_ORM_ARGUMENT_CASE", "GRAPHQL_ORM_FIELD_CASE"]
# Both workflows run this check and its tests in workspace-integrity.
SELF_CHECKS = [
    "python3 scripts/check-workflow-supply-chain.py",
    "python3 scripts/test-workflow-supply-chain.py",
]
SCHEMA_EXPORT_MACROS_TESTS = [
    "cargo test -p graphql-orm-macros --locked\n",
    "cargo test -p graphql-orm-macros --locked --features schema-export-only\n",
]
AI_PARITY_REQUIRED_COMMANDS = [
    'cargo test -p graphql-orm-ai --locked --no-default-features'
    ' --features "${backend},provider-openai" --test schema_module -- --test-threads=1',
    'cargo test -p graphql-orm-ai --locked --no-default-features'
    ' --features "${backend},provider-openai" --test durable_parity -- --test-threads=1',
    'scripts/run-filtered-cargo-test.sh -p graphql-orm-ai --locked --no-default-features'
    ' --features "${backend},provider-openai" --lib backup_identity::tests:: -- --test-threads=1',
    'scripts/run-filtered-cargo-test.sh -p graphql-orm-ai --locked --no-default-features'
    ' --features "${backend},provider-openai" --lib database_parity_ -- --ignored --test-threads=1',
]

# Test fixtures that start containers from a default image reference.
IMAGE_DEFAULTS = {
    "crates/graphql-orm-storage/tests/samba/run.sh": re.compile(
        r"^IMAGE=\$\{SMB_TEST_IMAGE:-([^}]+)\}$", re.M
    ),
}


# Exact reviewed non-image test data (policy IDs, blob keys, sockets, failure
# codes, and one intentional negative Samba-runner fixture). No prefix/path-wide
# exemption: a new image-shaped literal in these files must still be reviewed.
NON_IMAGE_TEST_LITERALS = {'crates/graphql-orm-ai/src/orm_restore/tests/schema_compatibility.rs': ['workspace:restore'],
 'crates/graphql-orm-ai/src/provider_calls/tests/continuation_tests.rs': ['host:preview'],
 'crates/graphql-orm-ai/src/provider_calls/tests/static_offering_media_tests.rs': ['data:image'],
 'crates/graphql-orm-ai/src/provider_calls/tests/tool_media_tests.rs': ['data:image', 'v2:unknown'],
 'crates/graphql-orm-ai/tests/agql_session_bound_delegation.rs': ['sha256:reviewed-document'],
 'crates/graphql-orm-ai/tests/configuration_graphql.rs': ['ai:configure', 'pricing:test-v1'],
 'crates/graphql-orm-ai/tests/durable_parity/main.rs': ['ai:chat'],
 'crates/graphql-orm-ai/tests/orm_attachments.rs': ['sha256:reviewed-document'],
 'crates/graphql-orm-ai/tests/orm_run_cancellation.rs': ['sha256:reviewed-document'],
 'crates/graphql-orm-ai/tests/orm_run_disposition.rs': ['automatic_continuation_plan_failed:conflict',
                                                        'continuation_plan_failed:conflict',
                                                        'initial_plan_failed:invalid_configuration',
                                                        'supervised_continuation_plan_failed:budget_denied',
                                                        'supervised_initial_plan_failed:Budget',
                                                        'supervised_initial_plan_failed:budget_denied',
                                                        'supervised_initial_plan_failed:egress_denied',
                                                        'supervised_initial_plan_phase_invalid:conflict'],
 'crates/graphql-orm-ai/tests/orm_session_triage.rs': ['ai:chat'],
 'crates/graphql-orm-ai/tests/orm_sessions.rs': ['sha256:reviewed-document'],
 'crates/graphql-orm-ai/tests/principal_projection.rs': ['host:a',
                                                         'host:admin-clients',
                                                         'host:b',
                                                         'host:other-clients'],
 'crates/graphql-orm-ai/tests/runtime_contracts.rs': ['records:read', 'stale:scope'],
 'crates/graphql-orm-ai/tests/session_graphql.rs': ['ai:chat'],
 'crates/graphql-orm-router-protocol/tests/protocol.rs': ['sha256:UPPERCASE'],
 'crates/graphql-orm-router/tests/binary_smoke.rs': ['127.0.0.1:0'],
 'crates/graphql-orm-router/tests/outbound_proxy_environment.rs': ['127.0.0.1:0'],
 'crates/graphql-orm-storage/tests/storage_local/local_blob.rs': ['a:b', 'bucket:x', 'dir/c:d'],
 'crates/graphql-orm-storage/tests/storage_s3/s3_https_transport.rs': ['rsa:2048'],
 'crates/graphql-orm-storage/tests/storage_s3/s3_integration.rs': ['127.0.0.1:0'],
 'crates/graphql-orm-storage/tests/samba/test_run.py': ['dperson/samba:latest'],
 'crates/graphql-orm-storage/tests/storage_smb/smb_integration.rs': ['contract/a:b'],
 'crates/graphql-orm/tests/sqlite_append_only/append_only_create_authorization.rs': ['field:optional',
                                                                  'hook:After',
                                                                  'hook:Before',
                                                                  'read:entity',
                                                                  'read:row'],
 'crates/graphql-orm/tests/read_authority_and_partition_contracts/authorization_partitions.rs': ['bin:ff'],
 'crates/graphql-orm/tests/complete_group_pages.rs': ['alpha:r1',
                                                      'alpha:r2',
                                                      'beta:r1',
                                                      'tenant-alpha:revision-1'],
 'crates/graphql-orm/tests/contract_gaps.rs': ['create:created-by-transform', 'create:repo-managed'],
 'crates/graphql-orm/tests/fixtures/federation-end-to-end/federation-e2e/tests/catalog_descriptor.rs': ['slug:String'],
 'crates/graphql-orm/tests/read_authority_and_partition_contracts/referenced_field_read_authority.rs': ['deny:l_beta', 'deny:l_gamma'],
 'crates/graphql-orm/tests/fixtures/repository-aggregate-consumer/examples/complete_events.rs': ['verified-tenant-a:public-revision-1'],
 'crates/graphql-orm/tests/fixtures/repository-aggregate-consumer/examples/policy_projections.rs': ['verified-tenant-alpha:public-revision-1'],
 'crates/graphql-orm/tests/generated_error_sanitization.rs': ['graphql-orm-public:INTERNAL_ERROR'],
 'crates/graphql-orm/tests/mssql_owned_connections/mssql_transport.rs': ['127.0.0.1:0'],
 'crates/graphql-orm/tests/portable_group_pages.rs': ['alpha:r2', 'verified-alpha:policy-r1'],
 'crates/graphql-orm/tests/postgres_rls_coverage.rs': ['bin:ab01ff'],
 'crates/graphql-orm/tests/sqlite_query_contracts/query_shape_selection.rs': ['legacy:old'],
 'crates/graphql-orm/tests/row_policy_and_input_transform.rs': ['create:actor-a', 'update:actor-a'],
 'crates/graphql-orm/tests/filter_spatial_and_redaction_contracts/spatial_sqlite.rs': ['row-secret:database-password'],
 'crates/graphql-orm/tests/support/owned_mssql.rs': ['rsa:2048']}
# Fixture descriptor digests and Cargo's dep: feature syntax are also data.
NON_IMAGE_TEST_LITERALS.update(
{'crates/graphql-orm-router-protocol/tests/fixtures/generated_descriptor.json': ['sha256:0e9c92c674f7135bc3b43be7a6fdb0f33e41a5edb10902511ce30fe4443165e9',
                                                                                 'sha256:98375039a27d0e8917f0804234da943b7d6ccba028a84d9aef4080a784b25c0d',
                                                                                 'sha256:9b0ea0e669ba8144b8ef6ce53e795d33164014812d9f655efd2625ddf258fe25'],
 'crates/graphql-orm-router-protocol/tests/fixtures/handwritten_descriptor.json': ['sha256:1831af3828c65f488ac675f7c359572d27862608c7f1d7f4a695b85c43912e5d',
                                                                                   'sha256:31f3b764a0f68aff7097e1ace35f45e2bcf6d676ffb491f0f0c3c6f38f5db1e4',
                                                                                   'sha256:91a597d6cb0309e6f0ba3a34f0542474ab38ad8cfb3538171162afa12304936d'],
 'crates/graphql-orm/tests/fixtures/graphql-features/Cargo.toml': ['dep:agql-auth',
                                                                   'dep:graphql-orm',
                                                                   'dep:graphql-orm-ai',
                                                                   'dep:graphql-orm-ai-tool-profiles',
                                                                   'dep:graphql-orm-router',
                                                                   'dep:tempfile'],
 # Storage keys with the SMB stream separator, refused by key validation.
 'crates/graphql-orm-storage/tests/storage_core/blob.rs': ['a:b', 'dir/file:stream'],
 # A portable-key property regression: `:` is refused on SMB and Windows.
 'crates/graphql-orm-storage/tests/storage_core/key_properties.rs': ['a:b']}
)
TEST_IMAGE = re.compile('(?:(?:[a-z0-9]+(?:[._-][a-z0-9]+)*)(?::[0-9]+)?/)*[a-z0-9]+(?:[._-][a-z0-9]+)*:[A-Za-z0-9_][A-Za-z0-9_.-]*(?:@sha256:[a-f0-9]{64})?')


def test_source_files(root):
    for file in (root / 'crates').rglob('*'):
        if file.suffix in {'.rs', '.sh', '.py', '.toml', '.yaml', '.yml', '.json', '.js', '.ts'} and any(
                part in {'tests', 'support', 'test_support', 'test-support'} for part in file.parts):
            yield file


class Failures:
    def __init__(self):
        self.messages = []

    def __call__(self, path, message):
        self.messages.append(f"{path}: {message}")


def strip_comments(text):
    return "\n".join(line for line in text.splitlines() if not line.lstrip().startswith("#"))


def indent(line):
    return len(line) - len(line.lstrip(" "))


def block(lines, start):
    """Lines of the YAML node that starts at `start`, including that line."""
    base = indent(lines[start])
    end = start + 1
    while end < len(lines):
        line = lines[end]
        if line.strip() and indent(line) <= base:
            break
        end += 1
    return lines[start:end]


def jobs(text):
    """Map each job name to its body text."""
    if "\njobs:\n" not in text:
        return {}
    body = text[text.index("\njobs:\n") + len("\njobs:\n"):]
    matches = list(re.finditer(r"(?m)^  ([A-Za-z0-9_-]+):\n", body))
    return {
        match[1]: body[match.start():matches[i + 1].start() if i + 1 < len(matches) else len(body)]
        for i, match in enumerate(matches)
    }


def steps(job_text):
    """Each step of a job (or composite action) as text."""
    lines = job_text.splitlines()
    found = []
    for i, line in enumerate(lines):
        if line.strip() == "steps:":
            step_indent = None
            for j in range(i + 1, len(lines)):
                current = lines[j]
                if not current.strip():
                    continue
                if indent(current) <= indent(line):
                    break
                if current.lstrip().startswith("- ") and (step_indent is None or indent(current) == step_indent):
                    step_indent = indent(current)
                    found.append("\n".join(block(lines, j)))
    return found


def step_field(step, name):
    match = re.search(rf"(?m)^\s*(?:- )?{re.escape(name)}:[ \t]*(.*)$", step)
    return match[1].strip() if match else None


def uses_lines(text):
    return re.findall(r"(?m)^\s*(?:- )?uses:[ \t]*(\S+)[ \t]*(.*)$", text)


def run_scripts(job_text):
    """The shell text of every `run:` step, in single-line or block form."""
    scripts = []
    for step in steps(job_text):
        lines = step.splitlines()
        for i, line in enumerate(lines):
            match = re.match(r"^(\s*)(?:- )?run:[ \t]*(.*)$", line)
            if not match:
                continue
            value = match[2].strip()
            if value[:1] in {"|", ">"}:
                body = []
                for following in lines[i + 1:]:
                    if following.strip() and indent(following) <= indent(line):
                        break
                    body.append(following)
                scripts.append("\n".join(body))
            else:
                scripts.append(value)
    return scripts


def writes(scopes):
    """Whether a `permissions` value grants any write access."""
    values = scopes.values() if isinstance(scopes, dict) else [scopes]
    return any(value in {"write", "write-all"} for value in values)


def needs(job):
    value = job.get("needs") or []
    return value if isinstance(value, list) else [value]


def triggers(workflow):
    value = workflow.get("on") or []
    if isinstance(value, dict):
        return value
    return {name: None for name in ([value] if isinstance(value, str) else value)}


def strings(node, path=()):
    """Every (path, scalar) pair below a parsed node."""
    if isinstance(node, dict):
        for key, value in node.items():
            yield from strings(value, (*path, key))
    elif isinstance(node, list):
        for index, value in enumerate(node):
            yield from strings(value, (*path, index))
    elif node is not None:
        yield path, node


def action_name(step):
    """The action a step uses, without its version. GitHub ignores case in it."""
    return step.get("uses", "").split("@", 1)[0].lower()


def is_checkout(step):
    return action_name(step) == "actions/checkout"


def script_lines(step):
    """The lines a step runs, without comments and indentation."""
    return "\n".join(line for line in shell_lines(step.get("run") or "") or [] if line)


def called_workflow(job_text):
    """The reusable workflow a job calls, or None when it has its own steps."""
    match = re.search(r"(?m)^    uses:[ \t]*(\S+)", job_text)
    return match[1] if match else None


def effective_job(root, job_text):
    """The job as it runs: a call is replaced by the called jobs' bodies, with
    the caller's inputs substituted and the steps its inputs switch off removed.

    Returns None when the called workflow cannot be read.
    """
    target = called_workflow(job_text)
    if target is None:
        return job_text
    if not LOCAL_WORKFLOW.fullmatch(target) or not (root / target).is_file():
        return None
    lines = job_text.splitlines()
    given = next((block(lines, i)[1:] for i, line in enumerate(lines) if line == "    with:"), [])
    values = {key.strip(): value.strip() for key, _, value in (line.partition(":") for line in given)}
    called = "".join(body.split("\n", 1)[1] for body in jobs((root / target).read_text()).values())
    for step in steps(called):
        if step_field(step, "if") != "inputs.ci":
            continue
        kept = step.replace("- if: inputs.ci\n        ", "- ", 1) + "\n" if values.get("ci") == "true" else ""
        called = called.replace(step + "\n", kept, 1)
    called = re.sub(r"\$\{\{ inputs\.ci && '([^']*)' \|\| '([^']*)' \}\}",
                    lambda m: m[1] if values.get("ci") == "true" else m[2], called)
    called = re.sub(r"\$\{\{ inputs\.ref \}\}", lambda _: values.get("ref", ""), called)
    # The called job cannot raise the caller's token, so keep the caller's scopes.
    granted = next(("".join(line + "\n" for line in block(lines, i))
                    for i, line in enumerate(lines) if line == "    permissions:"), "")
    header = "".join(line + "\n" for line in lines if re.match(r"(  \S|    (if|name|needs):|      - )", line)) + granted
    return header + called


def check_action_pins(path, text, fail):
    for target, comment in uses_lines(text):
        if target.startswith("./"):
            continue
        if target.startswith("docker://"):
            if not IMAGE_DIGEST.search(target):
                fail(path, f"container action is not pinned by digest: {target}")
            continue
        if not PINNED_ACTION.fullmatch(target):
            fail(path, f"action is not pinned to a full commit SHA: {target}")
        elif not re.fullmatch(r"# \S.*", comment.strip()):
            fail(path, f"pinned action has no version comment: {target}")


def steps_by_job(document):
    """Each job's steps, or a composite action's, as parsed mappings."""
    if "runs" in document:
        return {"(action)": document["runs"].get("steps") or []}
    return {name: job.get("steps") or [] for name, job in document["jobs"].items()}


def matrix_toolchains(job):
    """Every value `matrix.toolchain` can take, or None if a job hides some."""
    matrix = (job.get("strategy") or {}).get("matrix") or {}
    if not isinstance(matrix, dict) or not isinstance(matrix.get("include") or [], list):
        return None
    values = []
    for entry in [matrix, *(matrix.get("include") or [])]:
        if not isinstance(entry, dict):
            return None
        # GitHub ignores case in input and context names.
        for value in (value for key, value in entry.items() if key.lower() == "toolchain"):
            values += value if isinstance(value, list) else [value or ""]
    return values


def check_toolchains(path, document, fail):
    for job_name, job_steps in steps_by_job(document).items():
        for step in job_steps:
            if action_name(step) != "dtolnay/rust-toolchain":
                continue
            ref = step["uses"].partition("@")[2]
            given = [value or "" for key, value in (step.get("with") or {}).items() if key.lower() == "toolchain"]
            if not given and ref not in REVIEWED_TOOLCHAIN_REFS:
                fail(path, f"{job_name}: rust-toolchain ref {ref} selects no reviewed toolchain")
            for toolchain in given:
                if toolchain == MATRIX_TOOLCHAIN:
                    values = matrix_toolchains(document.get("jobs", {}).get(job_name, {}))
                    if not values or not all(NUMERIC_TOOLCHAIN.fullmatch(value) for value in values):
                        fail(path, f"{job_name}: matrix toolchain values are not numeric releases")
                elif not NUMERIC_TOOLCHAIN.fullmatch(toolchain):
                    fail(path, f"{job_name}: rust-toolchain selects floating toolchain {toolchain}")


def check_steps_use_reviewed_names(path, document, fail):
    """Every step: lower-case input names, and no unreviewed local action."""
    for job_name, job_steps in steps_by_job(document).items():
        for step in job_steps:
            target = step.get("uses", "")
            if target.startswith("./") and target not in LOCAL_ACTIONS:
                fail(path, f"{job_name}: uses an unreviewed local action: {target}; reviewed ones are in"
                     f" LOCAL_ACTIONS in {THIS_SCRIPT}")
            # GitHub ignores case, so `Ref` would override the checked `ref`.
            for key in step.get("with") or {}:
                if key != key.lower():
                    fail(path, f"{job_name}: input name must be lower-case: {key}")


def digest_builders(job, jobs_by_name):
    """The jobs that build what `job` publishes, named by the outputs it reads."""
    named = {name for _, text in strings(job) for name in re.findall(r"\bneeds\.([A-Za-z0-9_-]+)\.outputs\.", text)}
    return [name for name in needs(job) if name in named and "outputs" in jobs_by_name.get(name, {})]


def check_publishers(path, text, document, fail):
    if "permissions" not in document or writes(document["permissions"]):
        fail(path, "workflow-level permissions must be explicit and read-only")
    all_jobs = document["jobs"]
    for job in all_jobs.values():
        for step in job.get("steps") or []:
            if is_checkout(step) and (step.get("with") or {}).get("persist-credentials") != "false":
                fail(path, "checkout must disable persisted credentials")
    texts = jobs(text)
    for name, job in all_jobs.items():
        # GitHub allows no timeout on a calling job; the called job has its own.
        if "uses" not in job and not re.fullmatch(r"[1-9][0-9]*", job.get("timeout-minutes") or ""):
            fail(path, f"{name}: job must have a positive timeout")
        if not writes(job.get("permissions")):
            continue
        code = strip_comments(texts[name])
        if 'test "${package_tags}" = "${expected_tags}"' not in code:
            fail(path, "publisher must bind tags to workspace manifests")
        for target, _ in uses_lines(code):
            action = target.split("@", 1)[0]
            if action not in PUBLISHER_ACTIONS:
                fail(path, f"{name}: job with write permissions uses {target}")
        for script in run_scripts(code):
            tool = BUILD_TOOLS.search(script)
            if tool:
                fail(path, f"{name}: job with write permissions runs {tool[1]}")
            if REPOSITORY_SCRIPT.search(script):
                fail(path, f"{name}: job with write permissions runs a repository script")
        # A build job uploads the bundle and reports its identity as outputs.
        builders = [builder for builder in digest_builders(job, all_jobs)
                    if "actions/upload-artifact@" in texts[builder]]
        if not builders:
            fail(path, f"{name}: job with write permissions consumes no digest from a build job")
        for builder in builders:
            if writes(all_jobs[builder].get("permissions")):
                fail(path, f"{name}: build job {builder} holds write permissions")
        if "sha256sum --check --strict" not in code:
            fail(path, f"{name}: job with write permissions does not verify asset checksums")


def shell_lines(script):
    """The commands of a script as bash reads them, or None if that is unclear.

    Bash drops a backslash-newline, but not at the end of a comment, where the
    next line is a command of its own.
    """
    found, continued = [], None
    for line in script.split("\n"):
        if continued is None and line.lstrip(" ").startswith("#"):
            continue
        line = (continued or "") + line
        continued = None
        if line.endswith("\\\\"):
            return None
        if line.endswith("\\"):
            continued = line[:-1]
        else:
            found.append(line.strip(" "))
    return None if continued is not None else found


def command_problem(script):
    """Why a verification script could pass after a failed command, or None.

    Steps run under `bash -e`, which ignores a failure inside `||`, `&&`, a
    condition, a pipeline or a substitution. Lanes need none of those, so only
    plain commands, `for` loops and a checked assignment are accepted. Quoting and
    expansions that `shlex` does not read as bash does are rejected too.
    """
    lines = shell_lines(script)
    if lines is None:
        return "unclear line continuation"
    for line in lines:
        if (not line or line in {"done", "set -euo pipefail"}
                or re.fullmatch(r"for [a-z_]+ in( [A-Za-z0-9_,-]+)+; do", line)
                or re.fullmatch(r"[a-z_]+=\$\([A-Za-z0-9_./ -]+\)", line)):
            continue
        # `$'..'` has its own escapes, and an open `${` or `$[` continues over lines.
        if re.search(r"\$['{\[]", re.sub(r"\$\{[A-Za-z_][A-Za-z0-9_]*\}", "", line)):
            return line
        command = re.sub(r' >> "\$\{GITHUB_OUTPUT\}"$', "", line)
        try:
            lexer = shlex.shlex(command, posix=True, punctuation_chars=True)
            lexer.whitespace_split = True
            # shlex would start a comment inside a word. Bash does not.
            lexer.commenters = ""
            words = list(lexer)
        except ValueError:
            return line
        # A comment after a command would hide a continuation.
        if any(word.startswith("#") for word in words):
            return line
        while words and (variable := re.match(r"([A-Z][A-Z0-9_]*)=", words[0])):
            value = words.pop(0).partition("=")[2]
            if variable[1] not in LANE_ENV or variable[1] == "RUSTDOCFLAGS" and not DENIED_LINTS.fullmatch(value):
                return line
        if "`" in line or "$(" in line or any(word and not word.strip("();<>|&") for word in words):
            return line
        program = words.pop(0) if words else ""
        if program in {"bash", "python3"}:
            program = words[0] if words else ""
        elif program in {"cargo", "echo"}:
            continue
        # `printf -v` would set a variable, so the format must be plain text.
        elif program == "printf" and re.match(r"printf '[^'-][^']*'( |$)", line):
            continue
        elif program == "unset" and set(words) <= UNSETTABLE:
            continue
        if not re.fullmatch(r"scripts/[A-Za-z0-9_./-]+", program):
            return line
    return None


def variables(node):
    env = node.get("env")
    return env if isinstance(env, dict) else {}


def check_env(path, owner, node, allowed, fail):
    """A workflow, job or step sets only reviewed variables."""
    constant = ("LANE_ENV" if allowed is LANE_ENV
                else "CI_ENV" if allowed is CI_ENV
                else "OTHER_WORKFLOW_ENV" if allowed is OTHER_WORKFLOW_ENV
                else "RELEASE_STEP_ENV")
    if isinstance(node.get("env"), str):
        fail(path, f"{owner}: env must list its variables")
    for name in sorted(variables(node).keys() - allowed):
        fail(path, f"{owner}: may not set the variable {name}; reviewed names are in {constant} in {THIS_SCRIPT}")
    flags = variables(node).get("RUSTDOCFLAGS", "-D warnings")
    if not DENIED_LINTS.fullmatch(flags or ""):
        fail(path, f"{owner}: RUSTDOCFLAGS may only deny lints: {flags}")


def check_steps(path, name, job_steps, fail, conditions=(), setup_script=None):
    """Rules for steps whose success the release relies on.

    `setup_script` is the digest of the one script that only prepares the runner.
    """
    for step in job_steps:
        target = step.get("uses", "")
        check_env(path, name, step, LANE_ENV, fail)
        for key in sorted(step.keys() - STEP_KEYS):
            if key == "continue-on-error":
                fail(path, f"{name}: must not tolerate a failed step")
            elif key == "if":
                # Reports may upload after a failure, which still fails the job.
                if (step["if"], target) not in conditions and not (
                        step["if"] == "always()" and target.startswith("actions/upload-artifact@")):
                    fail(path, f"{name}: verification step may be skipped: if: {step['if']}")
            elif (key, step[key]) != ("shell", "bash"):
                fail(path, f"{name}: verification step may not set {key}")
        script = step.get("run") or ""
        if setup_script and script:
            digest = hashlib.sha256(script.encode()).hexdigest()
            if digest != setup_script:
                fail(path, f"{name}: setup script differs from the reviewed one; after review, set its digest"
                     f" in LOCAL_ACTIONS in {THIS_SCRIPT} to {digest}")
            continue
        for group in (1, 2):
            expanded = CI_SWITCH.sub(lambda match: match[group], script)
            # Matrix values are checked as plain text; other values are unknown.
            expanded = re.sub(r"\$\{\{ matrix\.[a-z]+ \}\}", "expression", expanded)
            if EXPRESSION.search(expanded):
                fail(path, f"{name}: verification command uses an unreviewed expression")
                break
            if problem := command_problem(expanded):
                fail(path, f"{name}: verification command may hide a failure: {problem}")
                break


def check_checkout(path, name, job_steps, ref, fail):
    """The job verifies exactly the given commit of this repository."""
    if not job_steps or not is_checkout(job_steps[0]):
        fail(path, f"{name}: must first check out the commit it is given")
    for step in filter(is_checkout, job_steps):
        given = step.get("with") or {}
        if given.get("ref") != ref:
            fail(path, f"{name}: must check out the commit it is given")
        for key in sorted(given.keys() - CHECKOUT_INPUTS):
            fail(path, f"{name}: checkout may not set {key}")


def check_keys(path, owner, node, allowed, fail):
    for key in sorted(node.keys() - allowed):
        fail(path, f"{owner} may not set {key}")


def check_local_actions(documents, fail):
    """The reviewed local actions follow the step rules of the lanes that use them."""
    for action, setup_script in LOCAL_ACTIONS.items():
        path = action.removeprefix("./") + "/action.yml"
        definition = (documents.get(path) or {}).get("runs")
        if definition is None:
            fail(path, "reviewed local action is missing")
            continue
        if definition.get("using") != "composite":
            fail(path, "local action must be composite")
        check_keys(path, "local action", definition, {"using", "steps"}, fail)
        check_steps(path, "local action", definition.get("steps") or [], fail, setup_script=setup_script)


def check_workflow_calls(path, document, documents, fail):
    release = path.endswith("/release.yml")
    for name, job in document["jobs"].items():
        target = job.get("uses")
        if target is None:
            continue
        lane = documents.get(target.removeprefix("./"))
        if not LOCAL_WORKFLOW.fullmatch(target):
            fail(path, f"{name}: calls a workflow outside this repository: {target}")
        elif lane is None:
            fail(path, f"{name}: calls a missing workflow: {target}")
        elif not is_shared_lane(lane):
            fail(path, f"{name}: calls a workflow without a workflow_call trigger: {target}")
        scopes = job.get("permissions")
        if not isinstance(scopes, dict) or any(value not in {"read", "none"} for value in scopes.values()):
            fail(path, f"{name}: calling job must pass an explicit read-only token")
        if "secrets" in job:
            fail(path, f"{name}: calling job must not pass secrets")
        check_keys(path, f"{name}: calling job", job, CALLER_KEYS | {"secrets"}, fail)
        given = job.get("with") or {}
        if release and given.get("ref") != "${{ inputs.target_ref }}":
            fail(path, f"{name}: release lane does not pass the release commit")
        for key in given:
            if key != key.lower():
                fail(path, f"{name}: input name must be lower-case: {key}")
        inputs = ((triggers(lane or {}).get("workflow_call") or {}).get("inputs") or {}).keys()
        if release and ("ci" in inputs or "ci" in given) and given.get("ci") != "false":
            fail(path, f"{name}: release lane must select the release mode with ci: false")


def is_shared_lane(document):
    return "workflow_call" in triggers(document)


def check_shared_lane(path, document, fail):
    """Rules for a reusable workflow, whose result its callers trust."""
    check_keys(path, "shared lane", document, LANE_WORKFLOW_KEYS, fail)
    if list(triggers(document)) != ["workflow_call"]:
        fail(path, "shared lane must have workflow_call as its only trigger")
    call = triggers(document)["workflow_call"] or {}
    if "secrets" in call:
        fail(path, "shared lane must not declare secrets")
    if not {"ref"} <= (call.get("inputs") or {}).keys() <= {"ref", "ci"}:
        fail(path, "shared lane must take the inputs ref and, optionally, ci")
    check_env(path, "shared lane", document, LANE_ENV, fail)
    for name, job in document["jobs"].items():
        if "uses" in job:
            fail(path, f"{name}: shared lane must not call another workflow")
            continue
        check_env(path, name, job, LANE_ENV, fail)
        if writes(job.get("permissions")):
            fail(path, f"{name}: shared lane must not hold write permissions")
        # A lane that can skip itself could report success without verifying.
        if "if" in job:
            fail(path, f"{name}: shared lane job must not be conditional")
        check_keys(path, f"{name}: shared lane job", job, LANE_JOB_KEYS | {"if"}, fail)
        job_steps = job.get("steps") or []
        check_checkout(path, name, job_steps, "${{ inputs.ref }}", fail)
        check_steps(path, name, job_steps, fail, conditions={("inputs.ci", CI_ONLY_STEP)})
    for location, text in strings(document):
        if location[-2:] == ("with", "ref") and text == "${{ inputs.ref }}":
            continue
        for expression in EXPRESSION.findall(text):
            if not CI_SWITCH.fullmatch(expression):
                fail(path, f"shared lane may only switch literals on inputs.ci: {expression}")


def without_versions(job_steps):
    """Steps without action versions, which check_action_pins covers."""
    return [{**step, "uses": step["uses"].split("@", 1)[0]} if "uses" in step else step for step in job_steps]


def reviewed_steps(text):
    return workflow_yaml.parse("steps:\n" + text)["steps"]


def check_publisher_steps(path, name, job, fail):
    """The publisher verifies the bundle exactly as reviewed before it uses it."""
    check_keys(path, f"{name}: publisher", job, PUBLISHER_KEYS, fail)
    job_steps = job.get("steps") or []
    for step in job_steps:
        check_keys(path, f"{name}: step", step, STEP_KEYS, fail)
    check_checkout(path, name, job_steps, "${{ inputs.target_ref }}", fail)
    if name not in PUBLISHERS:
        fail(path, f"{name}: job with write permissions has no reviewed steps")
        return
    builder, directory = PUBLISHERS[name]
    reviewed = reviewed_steps(reviewed_release_steps.PUBLISHER_STEPS
                              .replace("BUILDER", builder).replace("BUNDLE_PATH", directory))
    last = 1 + len(reviewed)
    if (without_versions(job_steps[1:last]) != reviewed
            or [step.get("name") for step in job_steps[last:]] != reviewed_release_steps.PUBLISHER_FINAL_STEPS):
        fail(path, f"{name}: steps differ from the reviewed bundle verification, PUBLISHER_STEPS in {REVIEWED_STEPS}")


def check_bundle_steps(path, name, job, fail):
    """The read-only bundle job keeps only reviewed keys, permissions, outputs and steps."""
    check_keys(path, f"{name}: bundle", job, BUNDLE_KEYS, fail)
    if job.get("permissions") != {"contents": "read"}:
        fail(path, f"{name}: bundle job permissions must be contents: read only")
    if job.get("outputs") != BUNDLE_OUTPUTS:
        fail(path, f"{name}: bundle outputs differ from the reviewed artifact identity outputs")
    job_steps = job.get("steps") or []
    for step in job_steps:
        allowed = STEP_KEYS | ({"if"} if step.get("if") == ROUTER_ONLY else set())
        check_keys(path, f"{name}: step", step, allowed, fail)
    check_checkout(path, name, job_steps, "${{ inputs.target_ref }}", fail)
    if job_steps and (job_steps[0].get("with") or {}).get("fetch-depth") != "0":
        fail(path, f"{name}: bundle checkout must set fetch-depth: 0")
    if name not in BUNDLES:
        fail(path, f"{name}: bundle job has no reviewed steps")
        return
    reviewed = reviewed_steps(getattr(reviewed_release_steps, BUNDLES[name]))
    if without_versions(job_steps[1:]) != reviewed:
        fail(path, f"{name}: steps differ from the reviewed bundle steps, {BUNDLES[name]} in {REVIEWED_STEPS}")


def check_runners(path, document, fail):
    """Every non-calling workflow job must run on a reviewed GitHub-hosted runner."""
    for name, job in document["jobs"].items():
        if "uses" in job:
            continue
        runner = job.get("runs-on")
        if not isinstance(runner, str) or runner not in REVIEWED_RUNNERS:
            fail(path, f"{name}: runs-on must select a reviewed GitHub-hosted runner"
                 f" (REVIEWED_RUNNERS in {THIS_SCRIPT}): {runner}")


def check_ci_workflow(path, document, fail):
    """CI keeps its exact triggers, reviewed env allowlist, and no default shell overrides."""
    check_keys(path, "CI workflow", document, CI_WORKFLOW_KEYS, fail)
    on = triggers(document)
    if (set(on) != {"pull_request", "push", "schedule"}
            or on.get("pull_request") is not None
            or on.get("push") != {"branches": ["main"]}):
        fail(path, "ci.yml must keep exact pull_request, push (main) and schedule triggers")
    check_env(path, "CI workflow", document, CI_ENV, fail)
    for name, job in document["jobs"].items():
        if "defaults" in job:
            fail(path, f"{name}: job may not set defaults")
        check_env(path, name, job, CI_ENV, fail)
        for step in job.get("steps") or []:
            check_env(path, name, step, CI_ENV, fail)
            if "shell" in step and step["shell"] != "bash":
                fail(path, f"{name}: step may not override shell: {step['shell']}")


def heredoc_delimiter(line):
    """Return the heredoc delimiter opened by an unquoted `<<` token, or None."""
    if not line.strip() or line.lstrip(" ").startswith("#"):
        return None
    # Strip arithmetic expansions (`$((...))` and `((...))`) so bit shifts like `1<<2`
    # are not mistaken for heredocs.
    cleaned = re.sub(r"\$?\(\([^)]*\)\)", "__ARITH__", line)
    try:
        lexer = shlex.shlex(cleaned, posix=True, punctuation_chars=True)
        lexer.whitespace_split = True
        lexer.commenters = "#"
        tokens = list(lexer)
    except ValueError:
        return None
    for i, token in enumerate(tokens):
        if token == "<<" and i + 1 < len(tokens):
            if tokens[i + 1] == "-" and i + 2 < len(tokens):
                return tokens[i + 2]
            if tokens[i + 1].startswith("-") and len(tokens[i + 1]) > 1:
                return tokens[i + 1][1:]
            return tokens[i + 1]
    return None


def script_without_heredocs(script):
    lines, delimiter = [], None
    for line in script.split("\n"):
        if delimiter is not None:
            if line.strip(" \t") == delimiter:
                delimiter = None
            continue
        lines.append(line)
        delimiter = heredoc_delimiter(line)
    return "\n".join(lines)


def join_shell_lines(script):
    found, continued = [], None
    for line in script_without_heredocs(script).split("\n"):
        if continued is None and line.lstrip(" ").startswith("#"):
            continue
        line = (continued or "") + line
        continued = None
        if line.endswith("\\") and not line.endswith("\\\\"):
            continued = line[:-1]
        else:
            found.append(line.strip(" "))
    if continued is not None:
        found.append(continued.strip(" "))
    return found


def strip_command_substitutions(line):
    """Return (line_without_substitutions, [inner_command, ...]).

    Extracts both unquoted and double-quoted `$(...)` and backtick substitutions
    while skipping single-quoted literals and arithmetic `$((...))`.
    """
    out, substs = [], []
    i, n, in_double = 0, len(line), False
    while i < n:
        ch = line[i]
        if ch == "\\" and i + 1 < n:
            out.append(line[i:i + 2])
            i += 2
            continue
        if not in_double and ch == "'":
            end = line.find("'", i + 1)
            if end == -1:
                out.append(line[i:])
                break
            out.append(line[i:end + 1])
            i = end + 1
            continue
        if ch == '"':
            in_double = not in_double
            out.append(ch)
            i += 1
            continue
        if not in_double and ch == "#" and (i == 0 or line[i - 1] in " \t;|&()"):
            break
        if ch == "$" and i + 1 < n and line[i + 1] == "(":
            if i + 2 < n and line[i + 2] == "(":
                depth, j = 2, i + 3
                while j < n and depth > 0:
                    if line[j] == "(":
                        depth += 1
                    elif line[j] == ")":
                        depth -= 1
                    j += 1
                out.append(line[i:j])
                i = j
                continue
            depth, j, q = 1, i + 2, None
            while j < n and depth > 0:
                c = line[j]
                if q == "'":
                    if c == "'":
                        q = None
                elif q == '"':
                    if c == "\\" and j + 1 < n:
                        j += 1
                    elif c == '"':
                        q = None
                else:
                    if c == "\\" and j + 1 < n:
                        j += 1
                    elif c in {"'", '"'}:
                        q = c
                    elif c == "(":
                        depth += 1
                    elif c == ")":
                        depth -= 1
                j += 1
            if depth == 0:
                substs.append(line[i + 2:j - 1])
                out.append("__SUBST__")
                i = j
                continue
        if ch == "`":
            j = i + 1
            while j < n:
                if line[j] == "\\" and j + 1 < n:
                    j += 2
                    continue
                if line[j] == "`":
                    break
                j += 1
            if j < n and line[j] == "`":
                substs.append(line[i + 1:j])
                out.append("__SUBST__")
                i = j + 1
                continue
        out.append(ch)
        i += 1
    return "".join(out), substs


def tokenize_shell_stream(script):
    """Return (tokens_with_newlines, [inner_subst_script, ...])."""
    tokens, substs = [], []
    for line in join_shell_lines(script):
        if not line:
            continue
        outer, line_substs = strip_command_substitutions(line)
        substs.extend(line_substs)
        try:
            lexer = shlex.shlex(outer, posix=True, punctuation_chars=True)
            lexer.whitespace_split = True
            lexer.commenters = ""
            line_tokens = list(lexer)
        except ValueError:
            line_tokens = outer.split()
        if line_tokens:
            tokens.extend(line_tokens)
            tokens.append("\n")
    return tokens, substs


def shell_commands_with_pipe(script):
    """Yield (words, piped_in) for each simple command in script and its substitutions."""
    tokens, substs = tokenize_shell_stream(script)
    separators = SHELL_SEPARATORS | {"\n", "if", "!", "while", "until", "fi", "done", "esac"}
    current = []
    piped_in = False
    case_depth = 0
    awaiting_case_in = False
    in_case_pattern = False
    for token in tokens:
        if token == "case" and not current:
            case_depth += 1
            awaiting_case_in = True
            continue
        if token == "in" and awaiting_case_in and current:
            current = []
            awaiting_case_in = False
            in_case_pattern = True
            continue
        if token == "esac":
            case_depth = max(0, case_depth - 1)
            awaiting_case_in = False
            in_case_pattern = False
            current = []
            piped_in = False
            continue
        if in_case_pattern:
            if token == ")":
                in_case_pattern = False
                current = []
                piped_in = False
            continue
        if token == ";;" and case_depth > 0:
            if current:
                yield current, piped_in
                current = []
            piped_in = False
            in_case_pattern = True
            continue
        if token in separators:
            if current:
                yield current, piped_in
                current = []
            piped_in = (token == "|")
        else:
            current.append(token)
    if current:
        yield current, piped_in
    for inner in substs:
        yield from shell_commands_with_pipe(inner)


def shell_subcommands(script):
    return [words for words, _ in shell_commands_with_pipe(script)]


def is_indirect_shell(words, piped_in=False):
    if not words:
        return False
    base = words[0].rsplit("/", 1)[-1]
    if base == "eval":
        return True
    if base not in SHELL_INTERPRETERS:
        return False
    if piped_in:
        return True
    args = words[1:]
    if any(tok in {"<<", "<<<", "<"} for tok in args):
        return True
    i = 0
    has_script_arg = False
    while i < len(args):
        tok = args[i]
        if tok in {"--version", "--help"}:
            return False
        if tok == "--":
            has_script_arg = i + 1 < len(args)
            break
        if tok in {"-o", "+o", "-O", "+O", "--rcfile", "--init-file"}:
            i += 2
            continue
        if tok.startswith("-") or tok.startswith("+"):
            if tok.startswith("-") and re.fullmatch(r"-[A-Za-z]*[cs][A-Za-z]*", tok):
                return True
            i += 1
            continue
        has_script_arg = True
        break
    return not has_script_arg


def is_cargo_token(token):
    base = token.rsplit("/", 1)[-1]
    return base == "cargo"


def is_cargo_nextest_binary(token):
    return token.rsplit("/", 1)[-1] == "cargo-nextest"


def is_dynamic_cargo_test(rest):
    if len(rest) < 2 or not ("__SUBST__" in rest[0] or "$" in rest[0]):
        return False
    i = 1
    while i < len(rest):
        tok = rest[i]
        if tok.startswith("+"):
            i += 1
            continue
        if tok in {"-C", "--config", "-Z", "--color", "--explain", "--manifest-path", "--target-dir"}:
            i += 2
            continue
        if tok.startswith("-"):
            i += 1
            continue
        return tok in {"test", "nextest", "t"}
    return False


def check_cargo_command(path, owner, rest, fail):
    """Positive check for every `cargo` command in workflows, actions and called scripts."""
    prefix = f"{owner}: " if owner else ""
    rendered = " ".join(rest)
    if len(rest) < 2 or rest[1] not in REVIEWED_CARGO_SUBCOMMANDS:
        fail(path, f"{prefix}cargo command must use a reviewed subcommand"
             f" (REVIEWED_CARGO_SUBCOMMANDS in {THIS_SCRIPT}): {rendered}")
        return
    sub = rest[1]
    if sub == "test":
        args = rest[2:]
        after_dd = False
        i = 0
        while i < len(args):
            token = args[i]
            if not after_dd and token == "--":
                after_dd = True
                i += 1
                continue
            if not after_dd:
                if token in CARGO_TEST_ALLOWED_FLAGS:
                    i += 1
                    continue
                if token in CARGO_TEST_ALLOWED_VALUE_OPTS and i + 1 < len(args):
                    i += 2
                    continue
                if "=" in token and token.partition("=")[0] in CARGO_TEST_ALLOWED_VALUE_OPTS:
                    i += 1
                    continue
                fail(path, f"{prefix}filtered or unreviewed cargo test must use {FILTERED_TEST_SCRIPT}"
                     f" or cargo nextest run (CARGO_TEST_ALLOWED_FLAGS / CARGO_TEST_ALLOWED_VALUE_OPTS"
                     f" in {THIS_SCRIPT}): {rendered}")
                return
            if token in LIBTEST_ALLOWED_FLAGS:
                i += 1
                continue
            if token in LIBTEST_ALLOWED_VALUE_OPTS and i + 1 < len(args):
                i += 2
                continue
            if "=" in token and token.partition("=")[0] in LIBTEST_ALLOWED_VALUE_OPTS:
                i += 1
                continue
            fail(path, f"{prefix}filtered or unreviewed cargo test must use {FILTERED_TEST_SCRIPT}"
                 f" or cargo nextest run (LIBTEST_ALLOWED_FLAGS / LIBTEST_ALLOWED_VALUE_OPTS"
                 f" in {THIS_SCRIPT}): {rendered}")
            return
    elif sub == "nextest":
        if len(rest) < 3 or rest[2] != "run":
            fail(path, f"{prefix}cargo nextest must invoke `run` directly: {rendered}")
            return
        args = rest[3:]
        after_dd = False
        i = 0
        while i < len(args):
            token = args[i]
            if not after_dd and token == "--":
                after_dd = True
                i += 1
                continue
            if not after_dd:
                if token == "--no-tests":
                    value = args[i + 1] if i + 1 < len(args) else ""
                    if value != "fail":
                        fail(path, f"{prefix}cargo nextest run must not weaken --no-tests: {rendered}")
                        return
                    i += 2
                    continue
                if token.startswith("--no-tests="):
                    if token.partition("=")[2] != "fail":
                        fail(path, f"{prefix}cargo nextest run must not weaken --no-tests: {rendered}")
                        return
                    i += 1
                    continue
                opt_name = token.partition("=")[0]
                if opt_name in NEXTEST_WEAKENING_OPTS:
                    fail(path, f"{prefix}cargo nextest run must not use weakening option {opt_name}: {rendered}")
                    return
                if token in NEXTEST_ALLOWED_FLAGS or re.fullmatch(r"-j\d+", token):
                    i += 1
                    continue
                if token in NEXTEST_ALLOWED_VALUE_OPTS and i + 1 < len(args):
                    i += 2
                    continue
                if "=" in token and opt_name in NEXTEST_ALLOWED_VALUE_OPTS:
                    i += 1
                    continue
                if ("$" in token or "__SUBST__" in token) and (path, token) not in NEXTEST_ALLOWED_VAR_ARGS:
                    fail(path, f"{prefix}cargo nextest run must not forward unchecked parameter"
                         f" {token}: {rendered}")
                    return
                if token.startswith("-"):
                    fail(path, f"{prefix}cargo nextest run uses an unreviewed option {token}"
                         f" (NEXTEST_ALLOWED_FLAGS / NEXTEST_ALLOWED_VALUE_OPTS in {THIS_SCRIPT}): {rendered}")
                    return
                i += 1
                continue
            opt_name = token.partition("=")[0]
            if opt_name in NEXTEST_AFTER_DD_WEAKENING_OPTS:
                fail(path, f"{prefix}cargo nextest run must not use weakening test option {opt_name}: {rendered}")
                return
            if token in NEXTEST_AFTER_DD_FLAGS:
                i += 1
                continue
            if token in NEXTEST_AFTER_DD_VALUE_OPTS and i + 1 < len(args):
                i += 2
                continue
            if "=" in token and opt_name in NEXTEST_AFTER_DD_VALUE_OPTS:
                i += 1
                continue
            if ("$" in token or "__SUBST__" in token) and (path, token) not in NEXTEST_ALLOWED_VAR_ARGS:
                fail(path, f"{prefix}cargo nextest run must not forward unchecked parameter"
                     f" {token}: {rendered}")
                return
            if token.startswith("-"):
                fail(path, f"{prefix}cargo nextest run uses an unreviewed test option {token}"
                     f" (NEXTEST_AFTER_DD_FLAGS / NEXTEST_AFTER_DD_VALUE_OPTS in {THIS_SCRIPT}): {rendered}")
                return
            i += 1


def check_test_runner_command(path, owner, rest, fail):
    """Inspect a simple command after prefix stripping for cargo / cargo-nextest / dynamic cargo."""
    if not rest:
        return
    prefix = f"{owner}: " if owner else ""
    if is_cargo_token(rest[0]):
        check_cargo_command(path, owner, rest, fail)
        return
    if is_cargo_nextest_binary(rest[0]):
        normalized = ["cargo", *rest[1:]] if len(rest) > 1 and rest[1] == "nextest" else ["cargo", "nextest", *rest[1:]]
        check_cargo_command(path, owner, normalized, fail)
        return
    if is_dynamic_cargo_test(rest):
        fail(path, f"{prefix}test runner binary must be a literal `cargo` command,"
             f" not a substitution or variable: {' '.join(rest)}")
        return
    for pos in range(len(rest)):
        if rest[pos] == "cargo":
            check_cargo_command(path, owner, rest[pos:], fail)
            return


def command_start(words):
    """Return (index_of_command, inline_assignments, is_query_command)."""
    i = 0
    assignments = []
    query_command = False
    while i < len(words):
        token = words[i]
        base = token.rsplit("/", 1)[-1]
        if base in {"env", "time", "command", "builtin", "exec", "nohup", "nice"}:
            i += 1
            while i < len(words) and words[i].startswith("-"):
                if base == "command" and any(ch in words[i][1:] for ch in ("v", "V")):
                    query_command = True
                i += 2 if words[i] in {"-u", "--unset", "-C", "--chdir", "-n", "--adjustment"} else 1
            continue
        if base == "timeout":
            i += 1
            while i < len(words) and words[i].startswith("-"):
                i += 2 if words[i] in {"-k", "--kill-after", "-s", "--signal"} else 1
            if i < len(words):
                i += 1  # duration
            continue
        if assign := re.match(r"([A-Z][A-Z0-9_]*)\+?=(.*)", token, re.S):
            assignments.append((assign[1], assign[2]))
            i += 1
            continue
        break
    return i, assignments, query_command


def check_github_env_writes(path, owner, script, fail):
    """Reject redirection or tee/dd writes to GITHUB_ENV or GITHUB_PATH without matching plain echo strings."""
    tokens, substs = tokenize_shell_stream(script)
    prefix = f"{owner}: workflow step " if owner else "script "
    for idx, tok in enumerate(tokens):
        if tok in {">", ">>", ">|", ">>|"} and idx + 1 < len(tokens):
            if m := re.search(r"\b(GITHUB_(?:ENV|PATH))\b", tokens[idx + 1]):
                fail(path, f"{prefix}may not write {m[1]}: {tok} {tokens[idx + 1]}")
        elif tok.rsplit("/", 1)[-1] == "tee":
            j = idx + 1
            while j < len(tokens) and tokens[j] not in SHELL_SEPARATORS | {"\n"}:
                if m := re.search(r"\b(GITHUB_(?:ENV|PATH))\b", tokens[j]):
                    fail(path, f"{prefix}may not write {m[1]}: tee {tokens[j]}")
                j += 1
        elif tok.startswith("of=") and (m := re.search(r"\b(GITHUB_(?:ENV|PATH))\b", tok)):
            fail(path, f"{prefix}may not write {m[1]}: {tok}")
    for inner in substs:
        check_github_env_writes(path, owner, inner, fail)


def read_target_vars(args):
    """Return variable names targeted by a shell `read` command."""
    targets = []
    i = 0
    while i < len(args):
        tok = args[i]
        if tok in {"<", "<<", "<<<"}:
            break
        if tok == "--":
            i += 1
            while i < len(args) and args[i] not in {"<", "<<", "<<<"}:
                targets.append(args[i])
                i += 1
            break
        if tok == "-a" and i + 1 < len(args):
            targets.append(args[i + 1])
            i += 2
            continue
        if tok in {"-p", "-d", "-n", "-N", "-t", "-u", "-i"}:
            i += 2
            continue
        if tok.startswith("-"):
            i += 1
            continue
        targets.append(tok)
        i += 1
    return targets


def check_script_variable(script_path, var_name, value, fail):
    """Variable rules for workflow-called shell scripts."""
    if var_name.startswith("NEXTEST_"):
        fail(script_path, f"script may not set the variable {var_name}; NEXTEST_* overrides are forbidden")
    elif var_name == "CARGO" or (var_name.startswith("CARGO_") and var_name not in SCRIPT_CARGO_ENV):
        fail(script_path, f"script may not set the variable {var_name};"
             f" reviewed Cargo variables are in SCRIPT_CARGO_ENV in {THIS_SCRIPT}")
    elif var_name in SCRIPT_DISALLOWED_ENV:
        fail(script_path, f"script may not set the variable {var_name};"
             f" disallowed names are in SCRIPT_DISALLOWED_ENV in {THIS_SCRIPT}")
    elif var_name == "RUSTFLAGS" and script_path not in SCRIPT_RUSTFLAGS_ALLOWED:
        fail(script_path, f"script may not set the variable RUSTFLAGS;"
             f" reviewed scripts are in SCRIPT_RUSTFLAGS_ALLOWED in {THIS_SCRIPT}")
    elif var_name == "RUSTDOCFLAGS" and not DENIED_LINTS.fullmatch(value or ""):
        fail(script_path, f"RUSTDOCFLAGS may only deny lints: {value}")


def check_filtered_tests(path, document, fail):
    """Workflow steps keep reviewed cargo test/nextest shapes and cannot inject env overrides."""
    is_pinned_setup_action = path in {
        action.removeprefix("./") + "/action.yml"
        for action, digest in LOCAL_ACTIONS.items() if digest is not None
    }
    if is_pinned_setup_action:
        return
    for job_name, job_steps in steps_by_job(document).items():
        for step in job_steps:
            script = step.get("run") or ""
            if not script:
                continue
            variants = [CI_SWITCH.sub(lambda match: match[group], script) for group in (1, 2)]
            if variants[0] == variants[1]:
                variants = [variants[0]]
            for expanded in variants:
                check_github_env_writes(path, job_name, expanded, fail)
                allowed_inline = (INLINE_WORKFLOW_ENV | {"LC_ALL", "IFS"}
                                  if path.endswith("/release.yml") and job_name in PUBLISHERS
                                  else INLINE_WORKFLOW_ENV)
                for words, piped_in in shell_commands_with_pipe(expanded):
                    if not words:
                        continue
                    cmd_idx, assignments, query_command = command_start(words)
                    for var_name, _ in assignments:
                        if var_name not in allowed_inline:
                            fail(path, f"{job_name}: may not set the variable {var_name};"
                                 f" reviewed names are in CI_ENV in {THIS_SCRIPT}")
                    if query_command or cmd_idx >= len(words):
                        continue
                    rest = words[cmd_idx:]
                    head = rest[0]
                    if head in {"export", "declare", "typeset", "local", "readonly"}:
                        for token in rest[1:]:
                            if token.startswith("-"):
                                continue
                            name_part = token.split("+=", 1)[0].split("=", 1)[0]
                            if "$" in name_part or "__SUBST__" in name_part:
                                fail(path, f"{job_name}: workflow step may not assign a dynamic variable name: {token}")
                                continue
                            if re.fullmatch(r"[A-Z][A-Z0-9_]*", name_part) and name_part not in INLINE_WORKFLOW_ENV:
                                fail(path, f"{job_name}: may not set the variable {name_part};"
                                     f" reviewed names are in CI_ENV in {THIS_SCRIPT}")
                        continue
                    if head == "read":
                        for var_name in read_target_vars(rest[1:]):
                            if re.fullmatch(r"[A-Z][A-Z0-9_]*", var_name) and var_name not in allowed_inline:
                                fail(path, f"{job_name}: may not set the variable {var_name};"
                                     f" reviewed names are in CI_ENV in {THIS_SCRIPT}")
                        continue
                    if is_indirect_shell(rest, piped_in=piped_in):
                        fail(path, f"{job_name}: workflow step may not run an indirect shell command: {' '.join(words)}")
                        continue
                    check_test_runner_command(path, job_name, rest, fail)


def check_filtered_test_script(root, fail):
    script = root / FILTERED_TEST_SCRIPT
    if not script.is_file():
        fail(FILTERED_TEST_SCRIPT, "reviewed filtered cargo test wrapper is missing")
        return
    digest = hashlib.sha256(script.read_bytes()).hexdigest()
    if digest != FILTERED_TEST_SCRIPT_SHA256:
        fail(FILTERED_TEST_SCRIPT, f"filtered cargo test wrapper differs from the reviewed one; after review,"
             f" set FILTERED_TEST_SCRIPT_SHA256 in {THIS_SCRIPT} to {digest}")


def check_nextest_config(root, fail):
    """Guard .config/nextest.toml against filter or no-tests weakening."""
    config_path = root / ".config/nextest.toml"
    if not config_path.is_file():
        return
    rel = ".config/nextest.toml"
    data = tomllib.loads(config_path.read_text())
    for profile_name, profile in (data.get("profile") or {}).items():
        if not isinstance(profile, dict):
            continue
        if "default-filter" in profile:
            fail(rel, f"nextest profile {profile_name} may not set default-filter")
        if "no-tests" in profile and profile["no-tests"] != "fail":
            fail(rel, f"nextest profile {profile_name} may not weaken no-tests to {profile['no-tests']!r}")
        for override in profile.get("overrides") or []:
            if not isinstance(override, dict):
                continue
            if "default-filter" in override:
                fail(rel, f"nextest profile {profile_name} override may not set default-filter")
            if "no-tests" in override and override["no-tests"] != "fail":
                fail(rel, f"nextest profile {profile_name} override may not weaken no-tests")


def is_direct_test_command(rest):
    if not rest:
        return False
    base = rest[0].rsplit("/", 1)[-1]
    if base == "cargo" and len(rest) >= 2 and rest[1] in {"test", "nextest", "t"}:
        return True
    if base == "cargo-nextest" or is_dynamic_cargo_test(rest):
        return True
    if base == "run-filtered-cargo-test.sh":
        return True
    return rest[0] in SELF_CHECKING_TEST_SCRIPTS or any(rest[0].endswith("/" + s) for s in SELF_CHECKING_TEST_SCRIPTS)


def extract_shell_functions(text):
    """Return {name: body_text} for top-level shell function definitions."""
    functions = {}
    lines = join_shell_lines(text)
    i = 0
    while i < len(lines):
        line = lines[i]
        m = (re.match(r"^([A-Za-z_][A-Za-z0-9_]*)\s*\(\s*\)\s*(\{)?\s*(.*)$", line)
             or re.match(r"^function\s+([A-Za-z_][A-Za-z0-9_]*)(?:\s*\(\s*\))?\s*(\{)?\s*(.*)$", line))
        if not m:
            i += 1
            continue
        name = m[1]
        has_brace = bool(m[2])
        tail = m[3]
        if not has_brace:
            if i + 1 < len(lines) and lines[i + 1].lstrip().startswith("{"):
                i += 1
                tail = lines[i].lstrip()[1:]
            else:
                i += 1
                continue
        depth = 1
        body = []
        chunk = tail
        while True:
            in_sq = in_dq = False
            j = 0
            while j < len(chunk):
                ch = chunk[j]
                if ch == "\\" and not in_sq:
                    j += 2
                    continue
                if ch == "'" and not in_dq:
                    in_sq = not in_sq
                elif ch == '"' and not in_sq:
                    in_dq = not in_dq
                elif not in_sq and not in_dq:
                    if ch == "#":
                        break
                    if ch == "{":
                        depth += 1
                    elif ch == "}":
                        depth -= 1
                        if depth == 0:
                            body.append(chunk[:j])
                            break
                j += 1
            if depth == 0:
                break
            body.append(chunk)
            i += 1
            if i >= len(lines):
                break
            chunk = lines[i]
        functions[name] = "\n".join(body)
        i += 1
    return functions


def collect_test_wrappers(text):
    """Return (wrappers, single_cmd_wrappers) for shell functions invoking test commands.

    `single_cmd_wrappers` contains only wrappers whose body is a single direct
    test command with no compound lists or control flow, because Bash disables
    `errexit` inside a function called on the left of `||`.
    """
    functions = extract_shell_functions(text)
    wrappers = set()
    single_cmd_wrappers = set()
    compound_tokens = {";", ";;", "&", "&&", "||", "|", "(", ")", "{", "}", "if", "for", "while", "until", "case", "!"}
    for name, body in functions.items():
        toks, substs = tokenize_shell_stream(body)
        cmds = shell_subcommands(body)
        if not substs and len(cmds) == 1 and not any(t in compound_tokens for t in toks):
            idx, _, query = command_start(cmds[0])
            if not query and idx < len(cmds[0]) and is_direct_test_command(cmds[0][idx:]):
                single_cmd_wrappers.add(name)
                wrappers.add(name)
    changed = True
    while changed:
        changed = False
        for name, body in functions.items():
            if name in wrappers:
                continue
            for words in shell_subcommands(body):
                cmd_idx, _, query = command_start(words)
                if query or cmd_idx >= len(words):
                    continue
                rest = words[cmd_idx:]
                if is_direct_test_command(rest) or rest[0] in wrappers:
                    wrappers.add(name)
                    changed = True
                    break
    return wrappers, single_cmd_wrappers


def is_nonzero_exit_code(token):
    return bool(re.fullmatch(r"[0-9]+", token)) and 1 <= int(token) <= 255


def is_nonzero_abort_rhs(rhs_tokens):
    """Return True only when an `||` handler unconditionally exits/returns 1..255."""
    tokens = [t for t in rhs_tokens if t != "\n"]
    if not tokens:
        return False
    if len(tokens) == 2 and tokens[0] in {"return", "exit"} and is_nonzero_exit_code(tokens[1]):
        return True
    if tokens[0] == "{" and tokens[-1] == "}":
        inner = tokens[1:-1]
        if any(tok in {"&&", "||"} for tok in inner):
            return False
        stmts, cur = [], []
        for tok in inner:
            if tok == ";":
                if cur:
                    stmts.append(cur)
                    cur = []
            else:
                cur.append(tok)
        if cur:
            stmts.append(cur)
        if not stmts:
            return False
        for stmt in stmts:
            if stmt[0] in {"return", "exit"} and (len(stmt) < 2 or not is_nonzero_exit_code(stmt[1])):
                return False
        last = stmts[-1]
        return len(last) == 2 and last[0] in {"return", "exit"} and is_nonzero_exit_code(last[1])
    return False


def extract_or_rhs(tokens, start):
    """Return tokens of the command or brace group immediately following `||`."""
    n = len(tokens)
    i = start
    while i < n and tokens[i] == "\n":
        i += 1
    if i >= n:
        return []
    if tokens[i] == "{":
        depth = 0
        rhs = []
        while i < n:
            tok = tokens[i]
            rhs.append(tok)
            if tok == "{":
                depth += 1
            elif tok == "}":
                depth -= 1
                if depth == 0:
                    break
            i += 1
        return rhs
    stop = {"\n", ";", ";;", "&", "&&", "||", "|", ")", "}", "then", "do", "fi", "done", "else", "elif"}
    rhs = []
    while i < n and tokens[i] not in stop:
        rhs.append(tokens[i])
        i += 1
    return rhs


def check_script_failure_suppression(script_path, text, wrappers, single_cmd_wrappers, fail):
    """Reject failure suppression (||, !, if, &, trap exit 0, set +e, shopt) around test commands and wrappers."""
    tokens, substs = tokenize_shell_stream(text)
    msg_hint = (
        "(let set -e stop the script; || return 1 / || exit 1 is allowed only on"
        " a single direct test command, not on a multi-command wrapper or group)"
    )

    def is_test_or_wrapper(rest):
        return is_direct_test_command(rest) or (bool(rest) and rest[0] in wrappers)

    def mark_groups_has_test(stack):
        for frame in reversed(stack):
            if frame["is_func_body"]:
                break
            frame["has_test"] = True

    n = len(tokens)
    i = 0
    cond_depth = 0
    negated = False
    pipeline_has_test = False
    pipeline_allows_abort = True
    pipeline_preview = ""
    group_stack = []
    case_depth = 0
    awaiting_case_in = False
    in_case_pattern = False
    cur = []

    def check_simple(words, next_tok, next_idx):
        nonlocal negated, pipeline_has_test, pipeline_allows_abort, pipeline_preview
        if not words:
            return
        cmd_idx, _, query = command_start(words)
        if query or cmd_idx >= len(words):
            return
        rest = words[cmd_idx:]
        head = rest[0]
        if head == "set":
            for idx, tok in enumerate(rest[1:], 1):
                if (re.fullmatch(r"\+[A-Za-z]*e[A-Za-z]*", tok)
                        or (tok == "+o" and idx + 1 < len(rest) and rest[idx + 1] in {"errexit", "pipefail"})):
                    fail(script_path, f"script may not disable errexit or pipefail: {' '.join(words)}")
                    break
        elif head == "shopt":
            if any(t.startswith("-u") for t in rest[1:]) and any(t in {"errexit", "pipefail"} for t in rest[1:]):
                fail(script_path, f"script may not disable errexit or pipefail: {' '.join(words)}")
        elif head == "trap" and len(rest) >= 2:
            handler = None
            for tok in rest[1:]:
                if tok in {"-p", "-l", "--"}:
                    continue
                handler = tok
                break
            if handler is not None and handler != "-" and re.search(r"\b(?:exit|return)\s+0\b", handler):
                fail(script_path, f"script may not install a trap that exits 0: {' '.join(words)}")
        if is_test_or_wrapper(rest):
            rendered = " ".join(words)
            mark_groups_has_test(group_stack)
            if not (is_direct_test_command(rest) or rest[0] in single_cmd_wrappers):
                pipeline_allows_abort = False
            pipeline_has_test = True
            pipeline_preview = rendered
            if cond_depth > 0 or negated:
                fail(script_path, f"script may not suppress test command failure {msg_hint}: {rendered}")

    def check_pipeline_end(sep_tok, sep_idx):
        nonlocal pipeline_has_test, pipeline_allows_abort, pipeline_preview, negated
        if pipeline_has_test:
            if sep_tok == "&":
                fail(script_path, f"script may not suppress test command failure {msg_hint}: {pipeline_preview} &")
            elif sep_tok == "||":
                rhs = extract_or_rhs(tokens, sep_idx + 1)
                if not (pipeline_allows_abort and is_nonzero_abort_rhs(rhs)):
                    fail(script_path, f"script may not suppress test command failure {msg_hint}: {pipeline_preview} || {' '.join(rhs)}")
        if sep_tok != "|":
            pipeline_has_test = False
            pipeline_allows_abort = True
            pipeline_preview = ""
            negated = False

    while i < n:
        tok = tokens[i]
        # Skip case pattern headers cleanly.
        if tok == "case" and not cur:
            case_depth += 1
            awaiting_case_in = True
            i += 1
            continue
        if tok == "in" and awaiting_case_in and cur:
            cur = []
            awaiting_case_in = False
            in_case_pattern = True
            i += 1
            continue
        if tok == "esac":
            case_depth = max(0, case_depth - 1)
            awaiting_case_in = False
            in_case_pattern = False
            cur = []
            pipeline_has_test = False
            pipeline_allows_abort = True
            negated = False
            i += 1
            continue
        if in_case_pattern:
            if tok == ")":
                in_case_pattern = False
                cur = []
            i += 1
            continue
        if tok == ";;" and case_depth > 0:
            check_simple(cur, tok, i)
            cur = []
            check_pipeline_end(tok, i)
            in_case_pattern = True
            i += 1
            continue

        # Detect shell function definitions: `name() {` or `function name [()] {`.
        if not cur and i + 1 < n and tokens[i + 1] == "()":
            j = i + 2
            while j < n and tokens[j] == "\n":
                j += 1
            if j < n and tokens[j] == "{":
                group_stack.append({"opener": "{", "is_func_body": True, "has_test": False, "in_cond": False, "negated": False})
                i = j + 1
                continue
        if not cur and i + 2 < n and tokens[i + 1] == "(" and tokens[i + 2] == ")":
            j = i + 3
            while j < n and tokens[j] == "\n":
                j += 1
            if j < n and tokens[j] == "{":
                group_stack.append({"opener": "{", "is_func_body": True, "has_test": False, "in_cond": False, "negated": False})
                i = j + 1
                continue
        if not cur and tok == "function" and i + 1 < n:
            j = i + 2
            if j < n and tokens[j] == "()":
                j += 1
            elif j + 1 < n and tokens[j] == "(" and tokens[j + 1] == ")":
                j += 2
            while j < n and tokens[j] == "\n":
                j += 1
            if j < n and tokens[j] == "{":
                group_stack.append({"opener": "{", "is_func_body": True, "has_test": False, "in_cond": False, "negated": False})
                i = j + 1
                continue

        if tok in {"if", "elif", "while", "until"} and not cur:
            cond_depth += 1
            negated = False
            i += 1
            continue
        if tok in {"then", "do"}:
            check_simple(cur, tok, i)
            cur = []
            check_pipeline_end(tok, i)
            cond_depth = max(0, cond_depth - 1)
            i += 1
            continue
        if tok in {"else", "fi", "done"} and not cur:
            pipeline_has_test = False
            pipeline_allows_abort = True
            negated = False
            i += 1
            continue
        if tok == "!" and not cur:
            negated = True
            i += 1
            continue
        if tok in {"{", "("} and not cur:
            group_stack.append({
                "opener": tok,
                "is_func_body": False,
                "has_test": False,
                "in_cond": cond_depth > 0,
                "negated": negated,
            })
            negated = False
            i += 1
            continue
        if tok in {"}", ")"}:
            check_simple(cur, tok, i)
            cur = []
            check_pipeline_end(tok, i)
            opener = "{" if tok == "}" else "("
            if group_stack and group_stack[-1]["opener"] == opener:
                frame = group_stack.pop()
                if not frame["is_func_body"] and frame["has_test"]:
                    if frame["in_cond"] or frame["negated"]:
                        fail(script_path, f"script may not suppress test command failure {msg_hint}: {opener} ... {tok}")
                    mark_groups_has_test(group_stack)
                    pipeline_has_test = True
                    pipeline_allows_abort = False
                    pipeline_preview = f"{opener} ... {tok}"
            i += 1
            continue
        if tok in {"\n", ";", "&", "&&", "||", "|"}:
            check_simple(cur, tok, i)
            cur = []
            check_pipeline_end(tok, i)
            i += 1
            continue
        cur.append(tok)
        i += 1
    if cur:
        check_simple(cur, "\n", n)
        check_pipeline_end("\n", n)
    for inner in substs:
        check_script_failure_suppression(script_path, inner, wrappers, single_cmd_wrappers, fail)


def check_called_scripts(root, files, fail):
    """Every shell script called by a workflow or action follows cargo, shell-construct and env rules."""
    called = sorted({
        match[0]
        for file in files
        for match in re.finditer(r"(?:scripts|crates)/[A-Za-z0-9_./-]+\.sh", file.read_text())
    })
    for script_path in called:
        if script_path == FILTERED_TEST_SCRIPT:
            continue
        file = root / script_path
        if not file.is_file():
            continue
        text = file.read_text()
        if script_path in SELF_CHECKING_TEST_SCRIPTS:
            expected_digest, patterns = SELF_CHECKING_TEST_SCRIPTS[script_path]
            for pattern in patterns:
                if pattern not in text:
                    fail(script_path, f"self-checking test runner is missing required check: {pattern}")
            digest = hashlib.sha256(file.read_bytes()).hexdigest()
            if digest != expected_digest:
                fail(script_path, f"self-checking test runner differs from the reviewed one; after review,"
                     f" set its digest in SELF_CHECKING_TEST_SCRIPTS in {THIS_SCRIPT} to {digest}")
            continue
        if not re.search(r"(?m)^set -(?:[A-Za-z]*e[A-Za-z]*u|[A-Za-z]*u[A-Za-z]*e)[A-Za-z]*o pipefail$", text):
            fail(script_path, "script must enable set -euo pipefail")
        check_github_env_writes(script_path, None, text, fail)
        wrappers, single_cmd_wrappers = collect_test_wrappers(text)
        check_script_failure_suppression(script_path, text, wrappers, single_cmd_wrappers, fail)
        for words, piped_in in shell_commands_with_pipe(text):
            if not words:
                continue
            cmd_idx, assignments, query_command = command_start(words)
            for var_name, value in assignments:
                check_script_variable(script_path, var_name, value, fail)
            if query_command or cmd_idx >= len(words):
                continue
            rest = words[cmd_idx:]
            head = rest[0]
            if head in {"export", "declare", "typeset", "local", "readonly"}:
                for token in rest[1:]:
                    if token.startswith("-"):
                        continue
                    name_part = token.split("+=", 1)[0].split("=", 1)[0]
                    if "$" in name_part or "__SUBST__" in name_part:
                        fail(script_path, f"script may not assign a dynamic variable name: {token}")
                        continue
                    sep = "+=" if "+=" in token else ("=" if "=" in token else "")
                    value = token.split(sep, 1)[1] if sep else None
                    if re.fullmatch(r"[A-Z][A-Z0-9_]*", name_part):
                        check_script_variable(script_path, name_part, value, fail)
                continue
            if head == "read":
                for var_name in read_target_vars(rest[1:]):
                    if re.fullmatch(r"[A-Z][A-Z0-9_]*", var_name):
                        check_script_variable(script_path, var_name, None, fail)
                continue
            if is_indirect_shell(rest, piped_in=piped_in):
                fail(script_path, f"script may not run an indirect shell command: {' '.join(words)}")
                continue
            if script_path == "scripts/check-ai-provider-lanes.sh" and head == "run_tests" and len(rest) > 1:
                extra = rest[2:]
                if any(arg not in AI_RUN_TESTS_ALLOWED_EXTRA for arg in extra):
                    fail(script_path, f"run_tests may only receive reviewed format options"
                         f" (AI_RUN_TESTS_ALLOWED_EXTRA in {THIS_SCRIPT}): {' '.join(rest)}")
            check_test_runner_command(script_path, None, rest, fail)


def check_scoped_commands(path, document, documents, fail):
    """Scoped release lanes run their exact reviewed positive commands."""
    required = needs(document["jobs"].get("replay-scoped-validate") or {})
    for lane, commands in SCOPED_LANE_COMMANDS.items():
        job = document["jobs"].get(lane)
        if job is None:
            fail(path, f"scoped release lane is missing: {lane}")
        job_steps = lane_steps(job or {}, documents) if lane in required else []
        scripts = [script_lines(step) for step in job_steps]
        for command in commands:
            if not any(f"\n{command}\n" in f"\n{script}\n" for script in scripts):
                fail(path, f"{lane}: scoped release validation does not run {command}"
                     f" (SCOPED_LANE_COMMANDS in {THIS_SCRIPT})")


def check_final_publisher_steps(path, all_jobs, fail):
    """Both publishers tag and publish alike, from their own directory."""
    final = {name: repr(((all_jobs.get(name) or {}).get("steps") or [])[-2:]) for name in PUBLISHERS}
    directories = [PUBLISHERS[name][1] for name in ("release", "release-scoped")]
    if final["release"].replace(*directories) != final["release-scoped"]:
        fail(path, "release-scoped: the tag and publish steps must equal those of release, apart from the directory")


def check_release_workflow(path, document, fail):
    """The guard, the lanes and the validators that stand before publication."""
    check_keys(path, "release workflow", document, RELEASE_WORKFLOW_KEYS, fail)
    all_jobs = document["jobs"]
    if list(triggers(document)) != ["workflow_dispatch"]:
        fail(path, "release must have workflow_dispatch as its only trigger")
    if (document.get("concurrency") or {}).get("cancel-in-progress") != "false":
        fail(path, "release concurrency must set cancel-in-progress: false")
    guard = all_jobs.get("guard") or {}
    if guard.get("environment") != "release":
        fail(path, "guard: must keep the protected release environment")
    check_keys(path, "guard", guard, GUARD_KEYS, fail)
    guard_steps = guard.get("steps") or []
    for step in guard_steps:
        check_keys(path, "guard: step", step, STEP_KEYS, fail)
    check_checkout(path, "guard", guard_steps, "${{ inputs.target_ref }}", fail)
    if without_versions(guard_steps[1:]) != reviewed_steps(reviewed_release_steps.GUARD_STEPS):
        fail(path, f"guard: steps differ from the reviewed release proofs, GUARD_STEPS in {REVIEWED_STEPS}")
    check_env(path, "release workflow", document, LANE_ENV, fail)

    profiles = {condition: {} for condition in RELEASE_VALIDATORS}
    for name, job in all_jobs.items():
        check_env(path, name, job, LANE_ENV, fail)
        for step in job.get("steps") or []:
            check_env(path, name, step, RELEASE_STEP_ENV, fail)
            if "continue-on-error" in step:
                fail(path, f"{name}: must not tolerate a failed step")
        if "continue-on-error" in job:
            fail(path, f"{name}: must not tolerate a failed job")
        if any(is_checkout(step) for step in job.get("steps") or []):
            check_checkout(path, name, job["steps"], "${{ inputs.target_ref }}", fail)
        if name == "guard":
            continue
        if "guard" not in needs(job):
            fail(path, f"{name}: release job must need guard")
        if job.get("if") in profiles:
            profiles[job["if"]][name] = job
        else:
            fail(path, f"{name}: release job must run for exactly one validation profile")

    check_final_publisher_steps(path, all_jobs, fail)
    for condition, validator_name in RELEASE_VALIDATORS.items():
        profile = profiles[condition]
        validator = profile.get(validator_name)
        if validator is None:
            fail(path, f"{validator_name}: release validation job is missing")
            continue
        publishers = [name for name, job in profile.items() if writes(job.get("permissions"))]
        published = {*publishers, *(builder for name in publishers for builder in digest_builders(profile[name], profile))}
        lanes = profile.keys() - published - {validator_name}
        for lane in sorted(lanes - set(needs(validator))):
            fail(path, f"{validator_name}: does not need validation lane {lane}")
        for name in sorted(published):
            if validator_name not in needs(profile[name]):
                fail(path, f"{name}: must need {validator_name}")
            if name in publishers:
                check_publisher_steps(path, name, profile[name], fail)
                continue
            check_bundle_steps(path, name, profile[name], fail)
        results = [step for step in validator.get("steps") or []
                   if (step.get("env") or {}).get("LANE_RESULTS") == "${{ toJSON(needs) }}"]
        if not results:
            fail(path, f"{validator_name}: must read the result of every needed job")
        check_keys(path, validator_name, validator, RELEASE_LANE_KEYS, fail)
        for step in validator.get("steps") or []:
            check_keys(path, f"{validator_name}: step", step, STEP_KEYS, fail)
        if validator_name == "replay-scoped-validate":
            validator_steps = validator.get("steps") or []
            check_checkout(path, validator_name, validator_steps, "${{ inputs.target_ref }}", fail)
            if without_versions(validator_steps[1:]) != reviewed_steps(reviewed_release_steps.SCOPED_VALIDATE_STEPS):
                fail(path, f"{validator_name}: steps differ from the reviewed scoped validation,"
                     f" SCOPED_VALIDATE_STEPS in {REVIEWED_STEPS}")
        for name in sorted(lanes):
            job = profile[name]
            if "uses" in job:
                continue  # check_workflow_calls and check_shared_lane cover it.
            check_keys(path, f"{name}: release lane", job, RELEASE_LANE_KEYS, fail)
            check_checkout(path, name, job.get("steps") or [], "${{ inputs.target_ref }}", fail)
            check_steps(path, name, job.get("steps") or [], fail)
            # Matrix values reach the lane's commands as text.
            for _, value in strings((job.get("strategy") or {}).get("matrix")):
                if not re.fullmatch(r"[A-Za-z0-9_., -]+", value) and value != PROVIDER_MATRIX:
                    fail(path, f"{name}: matrix value is not plain text: {value}")


def lane_steps(job, documents):
    """The steps a release lane runs: its own, its called lane's and local actions'."""
    called = documents.get(job.get("uses", "").removeprefix("./"))
    sources = list(called["jobs"].values()) if called else [job]
    found = []
    for source in sources:
        for step in source.get("steps") or []:
            action = documents.get(step.get("uses", "").removeprefix("./") + "/action.yml")
            found += steps_by_job(action)["(action)"] if action else [step]
    naming = {name: value for source in sources for name, value in variables(source).items()}
    return [{**step, "env": {**naming, **variables(step)}} for step in found]


def check_lane_commands(path, document, documents, fail):
    """A lane that only this table describes still does its job."""
    required = needs(document["jobs"].get("validate") or {})
    for lane, commands in LANE_COMMANDS.items():
        job = document["jobs"].get(lane)
        if job is None:
            fail(path, f"release validation lane is missing: {lane}")
        job_steps = lane_steps(job or {}, documents) if lane in required else []
        scripts = [CI_SWITCH.sub(lambda match: match[2], script_lines(step)) for step in job_steps]
        for command in commands:
            if not any(f"\n{command}\n" in f"\n{script}\n" for script in scripts):
                fail(path, f"{lane}: full release validation does not run {command}"
                     f" (LANE_COMMANDS in {THIS_SCRIPT})")
        case, target = LANE_NAMING.get(lane, (None, ""))
        if case and not any(target in script and all(step["env"].get(name) == case for name in NAMING_ENV)
                            for step, script in zip(job_steps, scripts)):
            fail(path, f"{lane}: full release validation does not test {case} names")


def check_self_checks(documents, fail):
    """CI and release validation run this check and its tests."""
    for path in [".github/workflows/ci.yml", ".github/workflows/release.yml"]:
        job = (documents.get(path) or {"jobs": {}})["jobs"].get("workspace-integrity") or {}
        for command in SELF_CHECKS:
            runs = [step for step in job.get("steps") or [] if command in script_lines(step).split("\n")]
            if not runs:
                fail(path, f"workspace-integrity: must run {command}")
            check_steps(path, "workspace-integrity", runs, fail)
    ci = documents.get(".github/workflows/ci.yml") or {"jobs": {}}
    job = ci["jobs"].get("workspace-integrity") or {}
    if job.get("if") != "github.event_name != 'schedule'" or "continue-on-error" in job:
        fail(".github/workflows/ci.yml", "workspace-integrity: must run and pass for every change")
    check_keys(".github/workflows/ci.yml", "workspace-integrity", job, WORKSPACE_INTEGRITY_KEYS | {"continue-on-error"}, fail)


def check_schema_export_script(root, fail):
    script_path = "scripts/check-schema-export.sh"
    script = (root / script_path).read_text()
    for command in SCHEMA_EXPORT_MACROS_TESTS:
        if command not in script:
            fail(script_path, f"missing locked macros test: {command.strip()}")


def check_ai_parity_script(root, fail):
    script_path = "scripts/run-owned-database-lanes.sh"
    script = (root / script_path).read_text()
    match = re.search(r"(?ms)^run_ai_parity\(\) \{\n(.*?)^\}\n", script)
    if not match:
        fail(script_path, "missing run_ai_parity function")
        return
    body_lines = [re.sub(r"\s+", " ", line) for line in shell_lines(match[1]) or []]
    for command in AI_PARITY_REQUIRED_COMMANDS:
        if command not in body_lines:
            fail(script_path, f"run_ai_parity is missing required AI parity test: {command}")
    postgres_match = re.search(r"(?ms)^run_ai_postgres\(\) \{\n(.*?)^\}\n", script)
    postgres_lines = [re.sub(r"\s+", " ", line) for line in shell_lines(postgres_match[1]) or []] if postgres_match else []
    if "run_ai_parity postgres" not in postgres_lines:
        fail(script_path, "run_ai_postgres must invoke run_ai_parity postgres")
    if not re.search(r"(?m)^\s*ai-mssql\)\s*run_ai_parity mssql\s*;;\s*$", script):
        fail(script_path, "ai-mssql lane must invoke run_ai_parity mssql")


def compose_files(root):
    for pattern in ["compose.y*ml", "compose.*.y*ml", "docker-compose*.y*ml"]:
        yield from sorted(root.glob(pattern))


def check_compose(root, fail):
    for file in compose_files(root):
        path = file.relative_to(root).as_posix()
        text = strip_comments(file.read_text())
        for image in re.findall(r"(?m)^\s+image:[ \t]*(\S+)", text):
            if not IMAGE_DIGEST.search(image.strip("'\"")):
                fail(path, f"image is not pinned by digest: {image}")
        lines = text.splitlines()
        for i, line in enumerate(lines):
            if line.strip() != "ports:":
                continue
            for entry in block(lines, i)[1:]:
                entry = entry.strip()
                if not entry.startswith("- "):
                    continue
                mapping = entry[2:].strip().strip("'\"")
                if not mapping.startswith("127.0.0.1:"):
                    fail(path, f"port is not bound to IPv4 loopback: {mapping}")
        for key, value in re.findall(r"(?m)^\s+([A-Z_]*PASSWORD[A-Z_]*):[ \t]*(.+)$", text):
            value = value.strip().strip("'\"")
            if not re.fullmatch(r"\$\{[A-Z0-9_]+:\?[^}]+\}", value):
                fail(path, f"{key} must come from a required environment variable")


def check_image_defaults(root, fail):
    for path, pattern in IMAGE_DEFAULTS.items():
        match = pattern.search((root / path).read_text())
        if not match:
            fail(path, "default test image declaration is missing")
        elif not IMAGE_DIGEST.search(match[1]):
            fail(path, f"default test image is not pinned by digest: {match[1]}")


def argument_tokens(text):
    """Split a literal Rust/Python argument array, preserving dynamic positions."""
    parts, start, depth, quoted, escaped = [], 0, 0, None, False
    for i, char in enumerate(text):
        if quoted:
            if escaped:
                escaped = False
            elif char == '\\':
                escaped = True
            elif char == quoted:
                quoted = None
        elif char in {'"', "'"}:
            quoted = char
        elif char in '([{':
            depth += 1
        elif char in ')]}':
            depth -= 1
        elif char == ',' and depth == 0:
            parts.append(text[start:i].strip())
            start = i + 1
    parts.append(text[start:].strip())
    return [re.fullmatch(r'''(?:r#*)?(["'])([^"'\n]+)\1#*''', part)[2]
            if re.fullmatch(r'''(?:r#*)?(["'])([^"'\n]+)\1#*''', part) else None
            for part in parts if part]


def literal_run_images(text):
    # Options with a separate value must not be mistaken for image names.
    value_options = {'--name', '--env', '-e', '--publish', '-p', '--volume', '-v',
                     '--label', '-l', '--network', '--user', '-u', '--workdir', '-w',
                     '--hostname', '-h', '--entrypoint', '--add-host', '--memory', '--memory-swap', '-m',
                     '--cpus', '--pull', '--health-cmd', '--health-interval',
                     '--health-timeout', '--health-retries', '--platform', '--shm-size'}
    calls = []
    for command in re.finditer(r'Command::new\(\s*"(?:docker|podman)"\s*\)(.*?);', text, re.S):
        body = command[1]
        array = re.search(r'\.args\(\s*&?\[(.*?)\]\s*\)', body, re.S)
        if array:
            calls.append(argument_tokens(array[1]))
        else:
            # Literal arg chains; dynamic positions remain None.
            args = re.findall(r'\.arg\((.*?)\)(?=\s*\.|\s*$)', body, re.S)
            calls.append([argument_tokens(value)[0] if argument_tokens(value) else None for value in args])
    for array in re.finditer(r'''\[\s*(["'])(?:docker|podman)\1\s*,(.*?)\]''', text, re.S):
        calls.append(argument_tokens(array[2]))
    for args in calls:
        if not args or args[0] != 'run':
            continue
        i = 1
        while i < len(args):
            value = args[i]
            if value is None:
                break  # Dynamic image: outside this literal-only check.
            if value in value_options:
                i += 2
            elif value == '--':
                if i + 1 < len(args) and args[i + 1] is not None:
                    yield args[i + 1]
                break
            elif value.startswith('-'):
                i += 1
            else:
                yield value
                break


def check_owned_postgres(root, documents, fail):
    action = OWNED_POSTGRES_ACTION
    for workflow, job in [('ci.yml', 'owned-postgres-complete'),
                          ('owned-postgres-manual.yml', 'qualify-postgres'),
                          ('release.yml', 'owned-postgres-complete')]:
        path = '.github/workflows/' + workflow
        body = (documents.get(path) or {'jobs': {}})['jobs'].get(job) or {}
        targets = [step.get('uses', '') for step in body.get('steps') or []]
        if (len(targets) != 2 or not targets[0].startswith('actions/checkout@')
                or targets[-1] != action or body.get('timeout-minutes') != '120'
                or body.get('permissions') != {'contents': 'read'}):
            fail(path, 'owned PostgreSQL caller must use the shared action with the bounded read-only job')
    ci = (root / '.github/workflows/ci.yml').read_text()
    if 'workflow_dispatch' in ci:
        fail('.github/workflows/ci.yml', 'manual PostgreSQL dispatch must be separate from CI')
    manual = (root / '.github/workflows/owned-postgres-manual.yml').read_text()
    if ('on:\n  workflow_dispatch:\n' not in manual or '  push:' in manual
            or '  pull_request:' in manual or 'group: owned-postgres-manual-' not in manual):
        fail('.github/workflows/owned-postgres-manual.yml', 'manual PostgreSQL trigger/concurrency is not isolated')
    shared = (root / '.github/actions/owned-postgres-complete/action.yml').read_text()
    for command in ['scripts/run-owned-database-lanes.sh postgres\n',
                    'scripts/run-owned-database-lanes.sh postgres-legacy\n']:
        if command not in shared:
            fail(action, 'shared action is missing an owned PostgreSQL family')


def test_image_literals(file, text):
    # Cargo's explicit optional dependency feature syntax resembles an
    # image tag. Limit the exception to the manifest's [features] table.
    features = (
        re.search(r"(?ms)^[ \t]*\[features\][ \t]*(?:#[^\n]*)?\n(.*?)(?=^[ \t]*\[|\Z)", text)
        if file.name == "Cargo.toml" else None
    )
    for match in re.finditer(r"""["']([^"'\n]+)["']""", text):
        literal = match[1]
        if (features and features.start(1) <= match.start() < features.end(1)
                and re.fullmatch(r"dep:[A-Za-z0-9_-]+", literal)):
            continue
        yield literal


def check_workflows(root, fail):
    """Check every workflow and composite action; return how many there are."""
    files = sorted((root / ".github/workflows").glob("*.y*ml"))
    files += sorted((root / ".github/actions").glob("**/action.y*ml"))
    documents = {}
    for file in files:
        path = file.relative_to(root).as_posix()
        try:
            documents[path] = workflow_yaml.parse(file.read_text())
            if "/workflows/" in f"/{path}" and not isinstance(documents[path].get("jobs"), dict):
                del documents[path]
                fail(path, "workflow has no jobs")
        except workflow_yaml.WorkflowSyntaxError as error:
            fail(path, f"not in the reviewed YAML subset: {error}")
    for file in files:
        path = file.relative_to(root).as_posix()
        text = file.read_text()
        document = documents.get(path)
        check_action_pins(path, text, fail)
        if document is not None:
            check_toolchains(path, document, fail)
            check_steps_use_reviewed_names(path, document, fail)
            check_filtered_tests(path, document, fail)
        if "/workflows/" in f"/{path}":
            if document is not None:
                check_runners(path, document, fail)
                check_publishers(path, text, document, fail)
                check_workflow_calls(path, document, documents, fail)
                if is_shared_lane(document):
                    check_shared_lane(path, document, fail)
                elif path.endswith("/release.yml"):
                    check_release_workflow(path, document, fail)
                    check_lane_commands(path, document, documents, fail)
                    check_scoped_commands(path, document, documents, fail)
                elif path.endswith("/ci.yml"):
                    check_ci_workflow(path, document, fail)
                else:
                    check_env(path, "workflow", document, OTHER_WORKFLOW_ENV, fail)
                    for name, job in document["jobs"].items():
                        check_env(path, name, job, OTHER_WORKFLOW_ENV, fail)
                        for step in job.get("steps") or []:
                            check_env(path, name, step, OTHER_WORKFLOW_ENV, fail)
            for image in re.findall(r"(?m)^\s+(?:image|container):[ \t]*(\S+)$", strip_comments(text)):
                if not IMAGE_DIGEST.search(image.strip("'\"")):
                    fail(path, f"job container image is not pinned by digest: {image}")
    check_owned_postgres(root, documents, fail)
    check_local_actions(documents, fail)
    check_self_checks(documents, fail)
    check_schema_export_script(root, fail)
    check_filtered_test_script(root, fail)
    check_nextest_config(root, fail)
    check_called_scripts(root, files, fail)
    check_ai_parity_script(root, fail)
    return len(files)


def check(root):
    fail = Failures()
    count = check_workflows(root, fail)
    for file in test_source_files(root):
        path = file.relative_to(root).as_posix()
        text = file.read_text()
        for image in literal_run_images(text):
            if not IMAGE_DIGEST.search(image) and not re.fullmatch(r'sha256:[0-9a-f]{64}', image):
                fail(path, f"container run image is not pinned by digest: {image}")
        for literal in test_image_literals(file, text):
            if (TEST_IMAGE.fullmatch(literal) and not IMAGE_DIGEST.search(literal)
                    and literal not in NON_IMAGE_TEST_LITERALS.get(path, [])):
                fail(path, f"Rust test image is not pinned by digest: {literal}")
    for dockerfile in (root / "crates").rglob("*"):
        if not dockerfile.is_file() or not (dockerfile.name == 'Dockerfile'
                or dockerfile.name.endswith('.Dockerfile') or dockerfile.name.startswith('Dockerfile.')):
            continue
        for image in re.findall(r"(?mi)^FROM (?:--platform=\S+ )?([^\s]+)", dockerfile.read_text()):
            if image != "scratch" and not IMAGE_DIGEST.search(image):
                fail(dockerfile.relative_to(root), f"Dockerfile image is not pinned by digest: {image}")
    check_compose(root, fail)
    check_image_defaults(root, fail)
    return fail.messages, count


def main():
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("--root", type=Path, default=Path(__file__).resolve().parents[1],
                        help="checkout to inspect (default: this repository)")
    args = parser.parse_args()
    messages, count = check(args.root.resolve())
    if messages:
        for message in messages:
            print(f"workflow-supply-chain: {message}", file=sys.stderr)
        sys.exit(1)
    print(f"Workflow supply chain: {count} workflow/action files pinned; publishers run no builds; "
          "release validation needs every lane; shared lanes are read-only; test images digest-pinned.")


if __name__ == "__main__":
    main()
