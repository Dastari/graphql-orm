---
title: "Development and Verification"
kind: reference
status: active
owner: graphql-orm-ai-maintainers
last_reviewed: 2026-08-11
review_by: 2027-02-01
supersedes: []
---

# Development and Verification

## Default checks

```bash
cargo fmt -p graphql-orm-ai --check
cargo test -p graphql-orm-ai --features provider-openai,provider-anthropic,provider-xai,provider-ollama,provider-openai-compatible,local-harness,provider-codex-app-server,provider-grok-acp
cargo clippy -p graphql-orm-ai --all-targets --features provider-openai,provider-anthropic,provider-xai,provider-ollama,provider-openai-compatible,local-harness,provider-codex-app-server,provider-grok-acp -- -D warnings
RUSTDOCFLAGS="-D warnings -D missing_docs" \
  cargo doc -p graphql-orm-ai --features provider-openai,provider-anthropic,provider-xai,provider-ollama,provider-openai-compatible,local-harness,provider-codex-app-server,provider-grok-acp --no-deps
```

Check the optional naming contract independently:

```bash
export GRAPHQL_ORM_AI_CASE=PascalCase GRAPHQL_ORM_RESOLVER_CASE=PascalCase \
  GRAPHQL_ORM_ARGUMENT_CASE=PascalCase GRAPHQL_ORM_FIELD_CASE=PascalCase
cargo test -p graphql-orm-ai --test graphql_naming
RUSTDOCFLAGS="-D warnings -D missing_docs" cargo doc -p graphql-orm-ai --no-deps
```

Compile other backends without connecting to them:

```bash
cargo check -p graphql-orm -p graphql-orm-macros -p graphql-orm-ai --no-default-features --features postgres,runtime-graphql --all-targets
cargo check -p graphql-orm -p graphql-orm-macros -p graphql-orm-ai --no-default-features --features mssql,runtime-graphql --all-targets
cargo clippy -p graphql-orm-ai --no-default-features --features postgres --all-targets -- -D warnings
cargo clippy -p graphql-orm-ai --no-default-features --features mssql --all-targets -- -D warnings
```

The integration and checkpoint/compaction suites run through the owned database
lanes.

```bash
scripts/run-owned-database-lanes.sh ai-postgres
scripts/run-owned-database-lanes.sh ai-mssql
```

The SQL Server lane uses the ORM's pinned image and OpenSSL-generated TLS
certificates. It starts a new database with generated credentials for each test,
caps containers at 3 GiB with zero swap, and sets a 15-second query deadline
for the runtime pool and for external DDL statements. Set
`GRAPHQL_ORM_TEST_MSSQL_PULL=missing` to pull the pinned image on first use.

The test forces the local Docker socket, generates a container identity,
ownership label, credentials, database, and loopback port, and accepts no URL
from the environment or command line. It verifies the label again before
cleanup. CI treats an unavailable Docker socket as failure; a local developer
run reports a skip.

Check the provider TLS feature selection: the ring build must not depend on
aws-lc or QUIC, every stack must compile, and zero or two stacks must fail:

```bash
scripts/check-ai-provider-tls.sh all
```

Do not run Cargo `--all-features`: the persistence backends are intentionally
mutually exclusive. Provider feature matrices must select exactly one backend.

## Media decoder test isolation

Tests using `AiResolvedToolImage::decode_bounded` share the test-only
`DECODE_TEST_LOCK` for their fixture lifetime. The production pool has two
workers and refuses saturation immediately; unrelated fixtures must not compete
for those slots. The deterministic busy-pool test separately preserves that refusal.

## Database tests

Default tests use in-memory SQLite. PostgreSQL and MSSQL integration tests are
permitted only through a harness that creates and owns a disposable Docker
container, generated credentials, unique database, and cleanup. A generic
database URL is never accepted. The PostgreSQL parity test is the concrete
implementation of that rule; no MSSQL behavioral harness exists yet.

## Rustdoc

The crate denies rustdoc warnings and missing public documentation in CI.
Public APIs need useful documentation, not placeholder comments. Fallible
methods document `# Errors`; proof types explain the exact binding they
establish and any checks that still remain.

Private ORM derive output is kept in the private persistence module and is the
only scoped exception to generated missing-doc warnings.

## Release-policy check

Public Rust/runtime changes must update `README.md`, `CHANGELOG.md`, and
`MIGRATION.md` together. The policy also enforces crate-version movement and a
new schema-module version for persistence changes. Standalone
`changed_companions` declarations only affect generated event hooks and
leave the module fingerprint unchanged.

On a committed branch, compare against the reviewed base:

```bash
crates/graphql-orm-ai/scripts/check-release-policy.sh <base-revision>
cargo semver-checks --manifest-path crates/graphql-orm-ai/Cargo.toml \
  --baseline-rev <base-revision> --default-features
```

CI additionally runs `cargo-semver-checks` against a baseline checkout. The
current and baseline manifests resolve their matching workspace dependency
sets independently. The explicit default-feature selection is required: the
backend features are mutually exclusive, while the tool's ordinary heuristic
attempts to enable every feature at once.
