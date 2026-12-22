---
title: "Testing and verification"
kind: reference
status: active
owner: workspace-maintainers
last_reviewed: 2026-12-19
review_by: 2027-03-11
supersedes: []
---

# Testing and verification

Run the narrowest package and backend lane that covers a change. Database
backends are alternative configurations, so never use workspace
`--all-features`.

Full release validation follows the stable compiler used by CI (Rust 1.97.1
at the current release preparation). Compile-failure snapshots track that
compiler's diagnostics. Rust 1.97.1 is the workspace minimum. `main` pushes and
release validation always run the full `scripts/check-msrv.sh` matrix across
all workspace packages and explicit backend/provider graphs. On PRs,
`router-msrv` runs `scripts/check-msrv.py` first, so drift in the root
`rust-toolchain.toml` channel fails before lane selection. `router-msrv` then
runs the full `scripts/check-msrv.sh` matrix whenever a PR touches a guarded
path (`.github/**`, `scripts/**`, or any `.cargo/` directory or
`rust-toolchain*` file at any depth), has an indeterminate diff, or has a
differing or unresolved toolchain pin in `ci.yml`. On equal-pin PRs that do not
touch guarded paths, the short lane trusts the reviewed configuration already
on `main` (pin resolution reflects `main`'s reviewed workflow rather than
proving the effective compiler) and checks the default workspace graph
(`--workspace --all-targets`), while the explicit alternate backend, provider,
storage, backup, and router `auth-agql` graphs run in the other CI jobs.

The UI snapshot lane requires `rust-src` so standard-library panic excerpts
match across local and CI runs. The repository toolchain and ORM CI jobs install
that component explicitly.

The `runtime-live` owned lane includes the runtime GraphQL CI test sets for
SQLite and PostgreSQL, including assurance, format, many-to-many and long-table
search regressions.

The `callback-errors` owned lane runs callback refusal and keyset compatibility
regressions on SQLite and a test-owned PostgreSQL container:
`bash scripts/run-owned-database-lanes.sh callback-errors`. SQL Server callback
refusals remain covered by the `bulk-refusals` lane.

## Workflow dependencies and permissions

Pin external GitHub Actions to full commit SHAs and retain the upstream version
in a comment. Review the upstream revision before updating a pin, including
composite action dependencies and downloaded tools; pinning the entry point does
not make those dependencies immutable. Keep workflow token permissions at
`contents: read`, granting write and attestation permissions only to the release
publication job. Changes must preserve every backend and provider validation
lane and the protected release gate. This follows
[GitHub's secure-use guidance](https://docs.github.com/en/actions/reference/security/secure-use).

The Linux test and Clippy jobs in CI use mold. The
[`ci-rust-test-tools` action](../../.github/actions/ci-rust-test-tools/action.yml)
verifies both the mold and cargo-nextest archives against committed SHA-256
digests before extracting them. Linker selection uses the CI job environment.
Release publication and replay use the default toolchain linker.

Nextest runs the converted CI suites. Cargo continues to run doctests
(`cargo test --doc`) and the dedicated security runner that checks libtest's
passing-test count for each target. The
[nextest configuration](../../.config/nextest.toml) limits each owned-service
test group to one thread. Select `--profile ci-postgres` or `--profile ci-mssql`
for mixed test binaries running against an owned database. Use
`--run-ignored ignored-only` for ignored tests alone, or `--run-ignored all` to
include them with the regular suite. Automatic retries are disabled.

### Lanes shared by CI and release validation

CI and full release validation call the same reusable workflow for these lanes,
so their steps, timeout and toolchain cannot drift apart:

| Lane | What it checks |
| --- | --- |
| [`lane-dependency-audit.yml`](../../.github/workflows/lane-dependency-audit.yml) | Advisories for every tracked lockfile |
| [`lane-schema-export.yml`](../../.github/workflows/lane-schema-export.yml) | Macros tests and schema-export equivalence |
| [`lane-s3-security.yml`](../../.github/workflows/lane-s3-security.yml) | Owned S3 transport, deletion and storage tests |
| [`lane-sqlserver-security.yml`](../../.github/workflows/lane-sqlserver-security.yml) | The owned SQL Server lane, TLS and query notifications |
| [`lane-orm-security-sqlite.yml`](../../.github/workflows/lane-orm-security-sqlite.yml) | Current authority and subscription privacy on SQLite |
| [`lane-orm-sqlite-features.yml`](../../.github/workflows/lane-orm-sqlite-features.yml) | SQLite with `chrono`, `time`, `spatial`, `change-journal`, `owned-planning-replay`, and `router-protocol` with PascalCase names |
| [`lane-orm-backend-contracts.yml`](../../.github/workflows/lane-orm-backend-contracts.yml) | PostgreSQL and SQL Server contracts that need no owned server, the SQL Server suites with native TLS and Rustls, and PostgreSQL client TLS, write, sort and hidden-key contracts on an owned container |
| [`lane-orm-case-features.yml`](../../.github/workflows/lane-orm-case-features.yml) | The suites that spell names, with snake_case naming |
| [`lane-ai-postgres-parity.yml`](../../.github/workflows/lane-ai-postgres-parity.yml) | Durable AI services on an owned PostgreSQL container |
| [`lane-ai-mssql-parity.yml`](../../.github/workflows/lane-ai-mssql-parity.yml) | Durable AI services on an owned SQL Server container |
| [`lane-ai-provider-tls.yml`](../../.github/workflows/lane-ai-provider-tls.yml) | AI provider TLS selection: the ring build's dependencies and the one-stack guard |
| [`lane-standalone-fixtures.yml`](../../.github/workflows/lane-standalone-fixtures.yml) | Locked standalone fixtures: backup adapter backend selection, AI backup preflight end-to-end fixture, and `graphql-orm-usage` skill examples |

`ci.yml` and `release.yml` keep each lane's trigger condition, dependencies and
token permissions. The `ref` input selects the commit; release validation passes
its `target_ref`. Where a lane has a `ci` input, `true` selects CI's tools from the
section above (mold, and nextest where the lane uses it) and CI's debug-info
setting. `false` selects the default linker, `cargo test` and no debug info.

When you change a shared lane:

- Set every environment variable the lane reads in the lane file. A caller's
  workflow-level `env` does not reach a called workflow.
- Keep the called job's ID equal to the calling job's ID. `rust-cache` builds
  its key from the called job's ID.
- Expect GitHub to report the check as `<calling job> / <called job>`, for example
  `dependency-audit / dependency-audit`. A branch rule that requires one of these
  checks must use that name.
- Keep lanes that differ in what they verify in `ci.yml` and `release.yml`.
- Add a new lane to `needs` of `validate` in `release.yml`, to `ADDED_FULL_JOBS`
  and `EXCLUDED_JOBS` in the two replay scripts, and its commands to
  `LANE_COMMANDS` in `scripts/check-workflow-supply-chain.py`. CI fails until all
  of them agree.
- Write each command on its own line. A lane may not use `||`, `&&`, a pipe, a
  redirect or a shell condition, because each can hide a failed command. Put a
  comment on its own line.
- Set only environment variables listed in `LANE_ENV` in that script. Others, such
  as `BASH_ENV`, can replace the commands that follow.
- Use only the local actions listed in `LOCAL_ACTIONS`. When you change the script
  of an action that prepares the runner, update its digest there.
- Run filtered and `-- --ignored` `cargo test` commands (in workflows and in
  workflow-called shell scripts such as `scripts/run-owned-database-lanes.sh`)
  through `scripts/run-filtered-cargo-test.sh` (or `cargo nextest run` in CI
  without weakening `--no-tests`), so a filter or `--ignored` selection that
  matches zero tests always fails.

These rules apply to every workflow step and script that runs tests, also outside
the shared lanes. They stop careless or accidental weakening in changes that are
reviewed. They do not stop someone who hides a command on purpose, so review each
change to a workflow or script as well.

- A step that mentions a test runner contains only plain commands: one `cargo`,
  `echo`, `printf`, `unset` or repository script per line, and `for` loops over
  literal words. Put anything else, such as a pipe or a condition, in another step.
  A prefix such as `timeout` or `env` is not plain either.
- A step that runs tests, also through a local action, may not set `if`,
  `continue-on-error` or `working-directory`. No job may set `continue-on-error` or
  `defaults`, and a job's `if` must be one of the forms in `JOB_CONDITIONS`.
- A test command may contain only the matrix keys in `MATRIX_KEYS`, and their values
  are plain names. Other `${{ … }}` values are refused, and so is `matrix.exclude`.
- Call a shell or Python script by its literal path in the repository, such as
  `scripts/name.sh`. The path may start with `${repository_root}/`. Python may also
  read a quoted heredoc. The check refuses every other form.
- `.config/nextest.toml` may use only the keys in `NEXTEST_CONFIG_KEYS` and the lists
  next to it. Do not commit another nextest configuration or a `.cargo/config.toml`.
- A script that runs tests is pinned by its SHA-256 digest in
  [`config/test-script-digests.sha256`](../../config/test-script-digests.sha256).
  After each change to one, check that the change skips no test and hides no
  failure. Then run this command, and commit the new digest with the script. It
  changes no digest while another rule fails:

  ```sh
  python3 scripts/check-workflow-supply-chain.py --update-digests
  ```

  When two branches change the same script, their digests conflict. Merge the
  script first, then run the command again.
- To let a new script run tests, add it to `PINNED_SCRIPTS` in
  `scripts/check-workflow-supply-chain.py`. In any other script that a workflow
  reaches, the check refuses a test command, the name of a pinned script, and changes
  to `GITHUB_ENV` or to the nextest and Cargo configuration. A Python script that
  only contains such text as data belongs in `SCRIPTS_ABOUT_TESTS`.

Known limits, which a reviewer must cover:

- The check searches text. It does not find a command that is assembled from parts,
  or a test that a program other than a shell, Python or Cargo starts.
- It finds called scripts by their literal paths. It does not follow a Python
  `import` or a path that Python computes, such as `Path(__file__).with_name(…)`.
- In a pinned script, only the digest shows that the result of a function or block
  that runs tests is ignored, as in `run_tests || true`.
- Scripts in `SCRIPTS_ABOUT_TESTS` are not searched.

`scripts/check-workflow-supply-chain.py` enforces the security rules for shared
lanes and for every release lane; see the
[release process](../operations/release/process.md#release-validation-gate). It
accepts one YAML spelling only: plain keys, two-column indentation and no flow
mappings. `scripts/workflow_yaml.py` describes that subset.

### What only CI runs

Release validation leaves out these CI checks:

- PostgreSQL, SQL Server and `sqlite,postgres` runs of selected `compile_ui`
  modules, and their `spatial` and `chrono` variants. They compare compiler
  diagnostics. The release `orm` job runs the complete default `compile_ui` suite.
- `--lib` tests with only `sqlite` or only `postgres`. Release runs the same tests
  with `runtime-graphql` enabled as well.
- Some Clippy, Rustdoc and `cargo check` feature combinations.
- `fresh-consumers`, which builds storage consumers without a lockfile. It resolves
  the newest allowed dependency versions, so a new third-party release can fail it
  without a change in this repository. It runs on pull requests, on `main` and
  weekly, but cannot block a release.
- The pull-request checks: package release policy, SemVer and documentation impact.

## Baseline ORM lane

```sh
cargo fmt --all -- --check
cargo test -p graphql-orm --no-default-features --features sqlite
cargo clippy -p graphql-orm --no-default-features --features sqlite -- -D warnings
cargo doc -p graphql-orm --no-deps
```

Compile every affected backend lane explicitly:

```sh
cargo check -p graphql-orm --no-default-features --features sqlite
cargo check -p graphql-orm --no-default-features --features postgres --all-targets
cargo check -p graphql-orm --no-default-features --features mssql --all-targets
cargo check -p graphql-orm --no-default-features --features "sqlite mssql" --all-targets
```

When manifests or backend features change, inspect the resolved graph:

```sh
cargo tree -p graphql-orm --locked --no-default-features --features sqlite
cargo tree -p graphql-orm --locked --no-default-features --features postgres
cargo tree -p graphql-orm --locked --no-default-features --features mssql
cargo tree --duplicates --workspace --locked
```

### Workspace lint coverage

The derive macros, operation catalogue, AI runtime, AI tool profiles, backup,
and router protocol inherit the workspace lints. Cargo applies package lints
to libraries, build scripts, examples, and integration tests. Give test and
example crates a short description before any crate-level `cfg`, so the
description stays available when the target is disabled.
Keep fixture entities in private modules when their derives emit public helpers
that are internal to the test or example.
The AI persistence and provider-session modules retain their documentation
exceptions for generated helpers used internally.

The ORM, router, and storage use local lint tables. Each table applies its
unsafe-code lint to all Cargo targets, including binaries, examples, build
scripts, and tests.

- The ORM library and build script forbid unsafe code. The package denies it
  with item-level expectations for the SQLite connection-limit and allocation
  tracking tests. The row-binding diagnostic test enables internal logging in
  a child process before starting its Tokio runtime.
- The router package forbids unsafe code and registers its fuzzing
  configuration. The outbound proxy test passes the proxy variables to a
  child process before it starts.
- The storage package denies unsafe code and its library forbids it outside
  Windows local builds. The atomic no-replace rename has an item-level
  expectation on Windows.

Use the narrowest scope when a Clippy exception preserves a public signature,
requires a particular fixture shape, or reflects intentional generated code.
The wrapper generator keeps the lint attributes used by the
`async_graphql::SimpleObject` derive on the impls it replaces.

Track coverage of missing ORM public API documentation and remaining test
hygiene in [#545].

[#545]: https://github.com/Dastari/graphql-orm/issues/545

## GraphQL naming lanes

Generated names follow the `GRAPHQL_ORM_RESOLVER_CASE`,
`GRAPHQL_ORM_ARGUMENT_CASE` and `GRAPHQL_ORM_FIELD_CASE` build variables
([naming configuration](../reference/graphql-orm/macros-and-attributes.md#naming-configuration)).
The build scripts turn them into `cfg(graphql_orm_resolver_case = "...")`,
`cfg(graphql_orm_argument_case = "...")` and `cfg(graphql_orm_field_case =
"...")`, with the values `camel`, `pascal`, `snake`, `screaming_snake`,
`lower` and `upper`, which tests can use too.

Tests that build GraphQL documents spell names through
`crates/graphql-orm/tests/support/graphql_case.rs`. Its `resolver_name`,
`argument_name` and `field_name` take the default camelCase spelling, and apply
the same `convert_case` conversion the derive macros use for the selected
case. Fixed wire names such as `NodeId` and `RecordVersion` are written
literally. The CI `orm-case-features` job runs `write_assurance_contracts`,
`keyed_changed_subscriptions`, `node_ids`, `grouped_aggregates` and the
`record_version_ui` compile contract with all three variables set to
`snake_case`:

```sh
export GRAPHQL_ORM_RESOLVER_CASE=snake_case GRAPHQL_ORM_ARGUMENT_CASE=snake_case GRAPHQL_ORM_FIELD_CASE=snake_case
cargo test -p graphql-orm --no-default-features --features sqlite --test write_assurance_contracts --test keyed_changed_subscriptions --test node_ids --test grouped_aggregates
cargo test -p graphql-orm --no-default-features --features sqlite --test compile_ui record_version_ui
```

A different value rebuilds graphql-orm and everything above it in the same
target directory. Use a separate `CARGO_TARGET_DIR` per naming lane when you
switch often.

## Compile contracts

The main trybuild compile-fail and compile-pass contracts live in
`crates/graphql-orm/tests/compile_ui/`, with one module per area. Nextest runs
the tests that acquire the shared `support/ui.rs` lock one at a time in the
`compile-ui` group. Select a module with a filter, for example
`cargo test -p graphql-orm --test compile_ui dependent_delete_ui::`.

## Required authorization and privacy regressions

CI and release validation select security integration targets explicitly. The
default SQLite package suite does not enable `auth-agql` and therefore cannot
exercise the current-authority integration tests. The `orm-security-sqlite` job
enables `sqlite,auth-agql` and runs `current_authority`,
`hook_request_authority_agql`, `authorization_mode`, `authorized_pagination`, `subscription_release_authorization`,
`subscription_provenance_authorization` and `subscription_repository_provenance`.
These cover accepted-request coherence and revocation, strict policy modes,
bounded authorized pagination, event-time authority and private provenance.

The `orm-security-portable` matrix runs `subscription_portable_authorization`,
`bounded_protected_scans` and `authorized_page_context_binding` with exactly one backend selected: SQLite, PostgreSQL
or MSSQL. In release validation, the matrix runs `authorized_page_context_binding`
on MSSQL only; the `orm` and `owned-postgres-complete` jobs run it on the other
two backends. SQLite uses temporary in-memory databases. The other profiles create
their own disposable loopback containers with random ownership identities and
exact-identity cleanup; they do not take an application database URL. These
portable tests are not ignored, so an `--ignored` invocation would skip them.
The matrix also compiles and runs warnings-denied library Clippy with
`auth-agql` on each backend; this is compile/lint coverage for PostgreSQL/MSSQL
current-authority integration, not a claim of runtime parity for SQLite-only
tests.

Both jobs use one Cargo build worker and one test thread; CI runs the portable
matrix concurrently across up to three backends while release validation admits
one backend at a time, and each job has a finite timeout. The shared
`scripts/run-security-test-targets.sh` executes each selected target separately
and requires a nonzero passing-test count in its output, so a feature-gated
zero-test binary cannot satisfy the security gate. Ordinary ignored benchmarks
remain excluded. Run the same explicit targets locally through the applicable
resource-controlled runner:

```sh
bash scripts/run-security-test-targets.sh sqlite,auth-agql current_authority hook_request_authority_agql authorization_mode authorized_pagination subscription_release_authorization subscription_provenance_authorization subscription_repository_provenance
bash scripts/run-security-test-targets.sh postgres subscription_portable_authorization bounded_protected_scans authorized_page_context_binding
bash scripts/run-security-test-targets.sh mssql subscription_portable_authorization bounded_protected_scans authorized_page_context_binding
```

Nested fixture Cargo commands inherit the caller's `CARGO_BUILD_JOBS` budget.
The cross-crate, relationship-capability, backend-coexistence, federation,
migration compatibility and repository aggregate fixture drivers use locked
dependency resolution; a stale fixture lockfile fails validation instead of
being silently rewritten during a test. Managed Samba storage and backup tests
also require the reviewed workspace lockfile. The independent
`crates/graphql-orm-macros/fixtures/relationship-capability` workspace retains its
own reviewed `Cargo.lock`; generate or update that lock explicitly before
running its parent driver. Include this lock when collecting fixture dependency
evidence.

Every fixture driver builds its workspace into one shared `target/fixtures`
directory, so dependency builds that fixture lockfiles have in common compile
once per run. Run fixture workspaces by hand with
`--target-dir target/fixtures` as well; without it Cargo writes a `target/`
directory inside the fixture's source tree.

Release validation runs the ORM lanes as three parallel jobs: `orm` (the
default package suite, the router-protocol and case-feature contract tests,
Clippy and Rustdoc), `orm-runtime-graphql` (runtime GraphQL on owned SQLite and
PostgreSQL, and the SQL Server refusal) and `orm-backends` (the PostgreSQL and
SQL Server lanes, owned fixtures and the consumer examples).
`scripts/check-replay-release-positive.py` requires the three jobs together to
retain the commands of the qualified single ORM job, with explicit PostgreSQL,
MSSQL and SQLite/MSSQL all-target check and warnings-denied Clippy coverage. The one intended
difference is that the SQLite migration API fixture now runs only through the
default suite's `consumer_fixtures::migration_api_compatibility_fixture` module, which ran the
same command.

The shared `orm-sqlite-features` and `orm-backend-contracts` lanes run beside these
jobs in both workflows.

CI runs the same three jobs, and also moves the fixture runner tests into a
fourth parallel job, `orm-fixtures`. The `orm` job excludes fixture tests with
a nextest filterset that matches exact binary and test names.
`orm-fixtures` runs the two fixture binaries in sequence because they share
`target/fixtures`. The `workspace-integrity` job runs
`scripts/check-ci-orm-split.py` to verify that the exclusions match all
non-ignored tests in those binaries. A local
`cargo test -p graphql-orm` still runs everything.

## ORM integration test harnesses

Integration test harnesses use `tests/<binary>/main.rs`. Each moved file keeps
its original stem as a module name and retains its backend and feature guards.
Pass the module prefix after `--` to select just its tests, for example
`cargo test -p graphql-orm --test sqlite_append_only -- append_only_composite::`.
Keep a harness small enough to compile within the build memory cap and group
modules that run together under the same test selectors. For ignored owned-database
tests, also pass `--ignored --test-threads=1` and use the backend feature for
the lane.

| Integration binary | Modules |
| --- | --- |
| `auth_contracts` | `agql_assurance`, `auth_bridge` |
| `backup_and_identifier_contracts` | `identifier_length`, `keyword_identifiers`, `runtime_decimals`, `runtime_link_backup`, `static_composite_backup` |
| `consumer_fixtures` | `backend_coexistence_fixture`, `migration_api_compatibility_fixture`, `relationship_capability_fixture`, `repository_aggregate_consumer_fixture` |
| `core_contracts` | `bidirectional_keyset_input`, `canonical_json_properties`, `fenced_leases`, `rls_policy_sql` |
| `cross_crate_fixtures` | `cross_crate_relations_fixture`, `federation_end_to_end_fixture` |
| `filter_spatial_and_redaction_contracts` | `derived_scalar_filters`, `sensitive_hook_redaction`, `spatial_sqlite` |
| `migration_apply_contracts` | `legacy_migration_history`, `migration_apply` |
| `mssql_federation_contracts` | `federation_entity_keys_mssql`, `federation_operation_roots_mssql` |
| `mssql_owned_connections` | `mssql_notifications`, `mssql_tls`, `mssql_transport` |
| `mssql_owned_queries` | `mssql_correctness`, `mssql_integration` |
| `mssql_owned_writes` | `mssql_restore_marker`, `mssql_trigger_writes`, `mssql_writes` |
| `mutation_lifecycle_contracts` | `lifecycle_cleanup_and_deferred`, `lifecycle_hooks`, `lifecycle_related_writes` |
| `package_boundaries` | `backend_dependency_isolation`, `main_api_compatibility`, `storage_boundary` |
| `portable_quoting_and_row_scopes` | `identifier_quoting_properties`, `qualified_read_predicates`, `read_predicate_row_scopes` |
| `postgres_key_contracts` | `binary_keys`, `portable_primitives_postgres` |
| `postgres_legacy_policy_subscriptions` | `app_repository_helpers`, `entity_policy`, `generated_subscriptions`, `propagated_subscriptions`, `row_policy_and_input_transform` |
| `postgres_legacy_schema_relations` | `bidirectional_join_relations`, `json_fields`, `recursive_relations`, `renamed_columns`, `schema_only_entity`, `uuid_contract` |
| `postgres_legacy_write_contracts` | `composite_mutations`, `generated_upserts`, `mutation_context_reads`, `nullable_update_clear`, `trusted_internal_writes` |
| `postgres_owned_contracts` | `authorized_pagination_postgres`, `postgres_constraint_index_idempotency` |
| `postgres_rls_contracts` | `postgres_rls`, `postgres_rls_drift` |
| `postgres_runtime_repository` | `repository_only_postgres`, `runtime_records_postgres`, `runtime_relations_postgres` |
| `postgres_table_contracts` | `postgres_qualified_tables`, `retention_purge_postgres` |
| `postgres_write_contracts` | `row_write_tracker`, `transaction_postgres` |
| `read_authority_and_partition_contracts` | `authorization_partitions`, `referenced_field_read_authority`, `runtime_relation_filters`, `runtime_static_readability` |
| `read_predicate_closure_contracts` | `read_predicate_budget_shapes`, `read_predicate_closure`, `read_predicate_closure_delivery`, `read_predicate_closure_parity` |
| `row_count_refusals` | `bulk_refusals`, `single_row_refusals` |
| `runtime_format_contracts` | `runtime_compat_goldens`, `runtime_field_formats`, `runtime_typed_defaults` |
| `runtime_read_contracts` | `runtime_key_reads`, `runtime_read_bind_budget` |
| `runtime_record_contracts` | `query_ir`, `runtime_records` |
| `runtime_repository_contracts` | `runtime_auto_actor`, `runtime_auto_timestamps`, `runtime_dependent_deletes` |
| `runtime_schema_contracts` | `runtime_descriptions`, `runtime_filters`, `runtime_identity_goldens`, `runtime_label_fields` |
| `schema_and_storage_evolution_contracts` | `backup_date_time_and_self_cycles`, `node_id_complex_object`, `schema_roots_large_schema`, `sqlite_integer_to_real_rebuild` |
| `sqlite_append_only` | `append_only`, `append_only_composite`, `append_only_create_authorization` |
| `sqlite_authorization_contracts` | `authorization_error_contract`, `custom_operation_authorization`, `field_safety`, `keyless_field_policy`, `post_image_reader_scope`, `read_predicate_negation_delivery`, `relation_operation_assurance`, `relation_resolver_sequence` |
| `sqlite_catalogue_and_sync_contracts` | `backup_metadata`, `cache_sync`, `fixture_target_dir`, `resolver_catalogue`, `semantic_catalogue` |
| `sqlite_closure_contracts` | `closure_sqlite_collation`, `closure_sqlite_goldens` |
| `sqlite_federation_keys` | `federation_entity_keys_execution`, `federation_entity_keys_sdl`, `federation_operation_roots` |
| `sqlite_federation_subgraphs` | `federation_shareable_aggregate_results`, `federation_shareable_page_info`, `federation_stub_only_subgraph` |
| `sqlite_generated_root_contracts` | `recheck386_descriptions`, `review386_error_probes`, `review386_hidden_probes` |
| `sqlite_input_disclosure` | `custom_input_disclosure_roots`, `generated_input_disclosure` |
| `sqlite_keyset_authority` | `keyset_cursor_binding`, `keyset_residual_policy` |
| `sqlite_lifecycle_and_subscription_contracts` | `poisoned_error_buffer`, `retention_purge`, `standalone_create_lifetime`, `subscription_diagnostics`, `subscription_relation_tuples` |
| `sqlite_migration_rebuilds` | `migration_sqlite_prefix`, `migration_sqlite_rebuild_preservation`, `migration_sqlite_unique_preservation` |
| `sqlite_missing_database` | `generated_mutation_missing_database`, `generated_query_missing_database` |
| `sqlite_ordering_and_pagination` | `computed_order_and_complex_relations`, `default_sort_primary_key`, `empty_order_workaround`, `keyset_cursor_field_authority`, `runtime_keyset_order` |
| `sqlite_query_contracts` | `query_shape_selection`, `root_field_names` |
| `sqlite_query_inputs` | `composite_keyset_pagination`, `date_filters`, `semantic_filter_contracts`, `static_signed64_capability` |
| `sqlite_read_visibility_contracts` | `operation_assurance`, `point_read_visibility`, `recheck386_columns`, `scalar_policy_relations`, `search_similar_limits`, `transform_read` |
| `sqlite_runtime_queries` | `runtime_queries`, `runtime_relations` |
| `sqlite_schema_and_migration_contracts` | `compound_foreign_keys`, `generated_root_opt_out`, `mutation_shape_selection`, `sqlite_default_idempotency`, `unique_index_duplicates` |
| `sqlite_schema_contracts` | `generated_input_member_inventory`, `graphql_attribute_composition` |
| `sqlite_schema_metadata` | `generated_object_fields`, `schema_modules`, `wrapper_object_parity` |
| `sqlite_sql_and_metadata_contracts` | `generated_filter_sql`, `mssql_ddl_rendering`, `resolver_operation_metadata`, `static_int64_filters`, `temporal_engine_compatibility` |
| `sqlite_storage_contracts` | `portable_constraints`, `public_host_timestamps`, `sqlite_memory_lifetime` |
| `sqlite_subscription_authority` | `composite_readonly_subscriptions`, `subscription_integer_keys` |
| `sqlite_transaction_contracts` | `transaction_api`, `transaction_authority`, `transaction_extensions` |
| `sqlite_write_authority_contracts` | `hook_request_authority`, `repository_only_entity`, `row_write_post_image`, `transient_input_and_delete_version`, `write_authority_binding` |
| `sqlite_write_contracts` | `conditional_update`, `update_assignment_field_names`, `write_authorization_fences` |
| `sqlite_write_exposure_contracts` | `generated_mutation_exposure`, `repository_field_write_decisions`, `sqlx_free_boundary`, `standalone_create_hook_id`, `zero_public_write_inputs` |
| `write_assurance_contracts` | `managed_version`, `update_assurance`, `update_assurance_registry` |
| `write_pipeline_contracts` | `nested_create_write_pipeline`, `sqlite_change_journal_sensitive_keys`, `upsert_write_pipeline`, `write_pipeline_seal` |
| `write_scope_contracts` | `bulk_write_targets`, `transaction_scope_backends` |

The existing `sqlserver-security` job executes `scripts/run-owned-database-lanes.sh mssql`,
including the `mssql_integration` module in `mssql_owned_queries` (MONEY reads and two-parent paginated relation loading),
and the `derived_scalar_filters` module with `chrono`,
then the ignored owned TLS and query-notification tests. Both CI and release use
the same lane script. SQLite/PostgreSQL SQLx fixtures are gated to their supported
backends. Fixtures that select a backend through mutually exclusive feature
attributes or untyped pools run only when one backend is enabled. The combined
SQLite/MSSQL lane compiles the dedicated coexistence fixtures and explicitly
selected entities; strict multi-backend selection diagnostics remain enforced. Release security jobs depend
on the protected `guard`; the aggregate `validate` gate requires them before
publication. Workflow configuration establishes required execution, not a
passing result for an unexecuted candidate.

## Package-specific lanes

Select companion crates explicitly and use their documented provider features.
For example:

```sh
cargo test -p graphql-orm-storage
cargo test -p graphql-orm-backup --features orm-sqlite
cargo check -p graphql-orm-ai --no-default-features --features postgres
cargo test -p graphql-orm-router-protocol
cargo test -p graphql-orm-router
cargo test -p graphql-orm-router --features auth-agql
```

Run package-local tests and their required feature matrices whenever a change
crosses the package boundary.

## Dependency security review

Run `python3 scripts/check-dependency-audit.py` to audit all tracked lockfiles.
The initial RustSec clone has a 90-second deadline and one retry in a fresh
directory for transient network failures. Check `database-fetch.txt` in the
audit artifact for the outcome. A failed checkout stops the audit. The
freshness checks and scans run once against the successful checkout.

Run `cargo audit --json` against the committed root lockfile and retain the
advisory database revision and output with verification evidence. A nonzero
result requires triage; it must not be silently converted into a successful
security check. Inspect vulnerability, unsoundness, unmaintained and yanked
reports, and check each selected backend/provider graph with `cargo tree
--locked -p <package> --no-default-features --features <lane> -i <dependency>`.
An optional dependency in the lockfile is not proof of runtime reachability.

Prefer compatible patched dependencies and removal of unused legacy features.
For unresolved advisories, record the affected path, exposure conditions,
mitigation, owner and next review date. Recheck those decisions when features
or upstream adapters change. Do not use blanket advisory ignores or substitute
a passing build for security review. Use the
[RustSec advisory database](https://rustsec.org/advisories/) as the source of
affected and patched ranges; keep version inventories generated from Cargo
metadata instead of maintaining a second dependency list here.

Provider implementations are separate feature lanes. Run them locally one at
a time so an accidental dependency on another provider feature cannot make a
lane pass:

```sh
scripts/check-ai-provider-lanes.sh test
scripts/check-ai-provider-lanes.sh clippy
scripts/check-ai-provider-lanes.sh doc
```

The runner covers `provider-openai`, `provider-anthropic`, `provider-xai`,
`provider-ollama`, `provider-openai-compatible`, `local-harness`,
`provider-codex-app-server`, and `provider-grok-acp`, each with only SQLite and
that provider enabled.
Pass one provider feature as the second argument for a focused run, and
`--list` to print the lane set as JSON. The release workflow uses both to give
every provider lane its own runner and its own `target/`. These local commands
are release evidence; a hosted workflow result is not a substitute.

Router changes also require warnings-denied package lanes and the dependency
boundary check:

```sh
cargo clippy -p graphql-orm-router-protocol --all-targets -- -D warnings
cargo clippy -p graphql-orm-router --all-targets -- -D warnings
cargo clippy -p graphql-orm-router --all-targets --features auth-agql -- -D warnings
RUSTDOCFLAGS="-D warnings -D missing_docs" cargo doc -p graphql-orm-router-protocol --no-deps
RUSTDOCFLAGS="-D warnings -D missing_docs" cargo doc -p graphql-orm-router --no-deps
RUSTDOCFLAGS="-D warnings -D missing_docs" cargo doc -p graphql-orm-router --no-deps --features auth-agql
scripts/check-workspace-dependencies.sh
python3 scripts/generate-workspace-inventory.py --check
python3 scripts/check-documentation.py
```

Router integration tests own their loopback subgraphs, listeners, and
timeouts. They include raw HTTP and `graphql-transport-ws` clients plus an
upstream WebSocket subgraph and exercise authentication, expiry, bounded
connections/operations, failure isolation, conditional schema/protocol polling,
in-flight request pinning, invalid-candidate last-known-good behavior, and
authenticated subscription retirement/reconnect after atomic graph-and-policy
replacement. The standalone-binary smoke test performs pre-bind checking,
authenticated HTTP and WebSocket execution, downstream timeout/recovery,
signal drain, and listener-release checks. The bounded hardening campaign also
covers repeated reload, JWKS outage/rotation, WebSocket churn, and subscription
lag. They must not contact a deployed subgraph or application database.

## Required S3 transport regressions

The CI and release `s3-security` jobs execute the reviewed SDK graph's owned
HTTP lost-response/replacement and HTTPS trusted-CA/untrusted-CA regressions.
The HTTP fixture requires ambiguous single-attempt deletion to preserve a
replacement lock. The HTTPS parent creates a loopback Python server and
temporary CA/server certificates, then runs isolated child clients with private
trust configuration. It requires `openssl` and `python3`; no Docker, cloud
account, application endpoint or service credentials are used.

Run the same selected tests locally through the applicable resource-controlled
runner:

```sh
bash scripts/run-owned-s3-security-tests.sh
```

The script uses the S3 feature without provider defaults and selects each test
by its exact module-qualified name in the `storage_s3` binary. It runs the
loopback HTTP regressions, the ignored HTTPS parent, and the ignored multipart
conformance test. Run the environment-configured S3 round trip separately.
Proxy and real-service test environment settings are cleared within the script.
In CI, the script uses nextest with an exact filter and fails on an empty
match. The Cargo mode used by release validation requires a nonzero passing
count in the final parent summary. Nested HTTPS child summaries cannot
satisfy that check. Both modes run the selected cases one at a time.

Each job has one Cargo build worker and a finite timeout. It also runs storage
all-targets Clippy with explicit `local,s3,azure` features, warnings-denied
Rustdoc with `local,s3`, and backup compilation with the dependency feature
`graphql-orm-storage/s3`. Local examples and Azure placeholder helpers require
that explicit Clippy profile; the backup package has no feature named `s3`.
The release job depends on the protected `guard`, and aggregate `validate`
requires its success before publication. These gates establish required
execution; passing results must still be recorded for the exact candidate.

## External-service tests

SQLite tests may use temporary local databases. PostgreSQL and MSSQL acceptance
tests may run only against infrastructure the test creates, labels,
loopback-publishes, and removes itself—never an application, staging, shared
developer, or manually supplied database. The canonical local runner rejects
ambient database URL variables:

```sh
scripts/run-owned-database-lanes.sh sqlite
scripts/run-owned-database-lanes.sh postgres
scripts/run-owned-database-lanes.sh postgres-legacy
scripts/run-owned-database-lanes.sh mssql
scripts/run-owned-database-lanes.sh ai-postgres
```

`scripts/run-owned-database-lanes.sh postgres-client-tls` runs `postgres_client_tls`
on owned PostgreSQL 17 and 18 containers with `postgres` and `postgres-hybrid-tls`,
each alone and in a build that contains both rustls providers. It checks that only
`sslmode=verify-ca` installs a process-wide provider and that one installed by the
application stays. It reads the key-exchange group from
the server's handshake bytes, checks classical fallback and the refusal of untrusted
certificates and wrong host names, and proves that a build in which SQLx selects
`ring` is refused. The `orm-backend-contracts` lane runs it in CI and in releases.
`scripts/run-owned-database-lanes.sh page-limit-contract` runs
`page_limit_contract` (the opt-in oversized page refusal, the declared
`schema_roots!` maximum, host keyset maxima and exact host `paginate` reads) on SQLite, an owned PostgreSQL
container and an owned SQL Server container.
`scripts/run-owned-database-lanes.sh authorized-page` runs the context-bound
authorized page regressions (`authorized_page_context_binding`) on SQLite,
PostgreSQL and SQL Server. The `postgres` lane includes the same test binary.
`scripts/run-owned-database-lanes.sh keyset-index-order` runs
`keyset_index_order`, `keyset_cursor_equality` and `null_column_decode` on SQLite, an
owned PostgreSQL container and an owned SQL Server container: keyset pages against a fully null-ranked reference, cursors
issued by an earlier version, rows deleted between pages, `NULL` in a column
declared `NOT NULL`, cross-backend `NULL` decoding for non-`Option` columns,
complete traversals over every stored form, collation and code page, the single statement
of a page without a cursor, the existence query of a page with one, row-level
security on PostgreSQL, the exact SQL difference, the plan and rows read that
a matching index gives for first and deep pages, and on PostgreSQL the plan of
the `NULL` search in text order. The three backend lanes include the same test
binaries.

`scripts/run-owned-database-lanes.sh unique-index-preflight` runs the conditional
unique-index regressions on SQLite and test-owned PostgreSQL: a newly added
predicate column, duplicate keys inside the filter, and duplicates outside it.
`scripts/run-owned-database-lanes.sh index-introspection` runs the PostgreSQL
conditional-index suite and the SQL Server covering-index regression. The
SQL Server test checks drift, destructive replacement, unmanaged-table
preservation, and replanning after the host executes both index definitions.

It also checks that opaque partial-index predicates remain distinct from
plain indexes on SQLite, test-owned PostgreSQL, and test-owned SQL Server.

`scripts/run-owned-database-lanes.sh query-loader-batch` runs the relation
default-order, batch-isolation, filter-limit and relation-count-order
regressions (`query_loader_batch`, `order_aggregate_visibility`) on SQLite,
PostgreSQL and SQL Server. The `postgres` and `mssql` lanes include the same
two test binaries.

Use `all` only when the machine has enough memory for the lanes to run
sequentially. Docker absence or failure is a failed required lane, not a skip.
Follow the [PostgreSQL testing runbook](../operations/runbooks/postgres-testing.md)
and [MSSQL reference](../reference/graphql-orm/mssql.md) for the owned-resource
contract and coverage.

Owned PostgreSQL and SQL Server tests are intentionally ignored in ordinary
unit-test runs because they start containers. Invoke them through the canonical
runner rather than exporting `TEST_DATABASE_URL`, `MSSQL_TEST_DATABASE_URL`, or
`DATABASE_URL`. The `postgres-legacy` lane migrates older generated-schema, relation, mutation,
RLS, transaction, projection, and PostGIS tests to the owned harness. No ORM
integration test accepts a manually supplied database URL. These tests now use
`#[ignore]` for container startup rather than silently passing without a URL.
The lifecycle regression proves cloned pools keep their container alive and
release it when the last pool is dropped; exact identity and ownership labels
remain required for cleanup. PostGIS tests use a separate owned PostGIS image.

## Authentication bridge lane

Changes involving `auth-agql` must retain one external Git selector and its
reviewed locked commit, and test the bridge feature explicitly:

```sh
cargo check -p graphql-orm --no-default-features --features "sqlite auth-agql"
cargo test -p graphql-orm --no-default-features --features "sqlite auth-agql" --test auth_contracts -- agql_assurance::
cargo tree -p graphql-orm --locked --no-default-features --features "sqlite auth-agql"
cargo test -p graphql-orm-router --locked --features auth-agql
cargo tree -p graphql-orm-router --locked --features auth-agql
```

The graph must resolve one canonical `agql-auth` selector and its reviewed
locked commit (a full revision, or an actually published tag; never mixed
tag/revision/path sources), and one
`graphql-orm`/macro universe. The router lane exercises only the one-way
resource-server validator and matcher adapters; it must not instantiate
issuer-side or storage services.

## Newer compiler compatibility

`scripts/check-async-trait-clippy.sh 1.99.0` builds a bounded temporary crate
using async-trait 0.1.89 and runs warnings-denied Clippy. This reproduces the
compatibility issue tracked in [#107](https://github.com/Dastari/graphql-orm/issues/107)
without changing the reviewed compiler baseline or suppressing unused-future
diagnostics. Run it through the shared build-slot wrapper on shared machines.
A passing reproducer alone does not qualify a baseline upgrade: an owning macro
compatibility fix and warnings-denied storage plus all affected AI
provider/backend Clippy lanes are still required.

## Test-image static checks

`scripts/check-workflow-supply-chain.py` checks quoted image-shaped references
in test/support Rust, shell, Python, TOML, YAML, JSON and JavaScript/TypeScript
files, plus Dockerfile variants. It also checks literal Docker/Podman run
arguments in Rust command calls and literal argument arrays; an untagged image
pulls `latest` and must be pinned by digest too. Exact path/literal exceptions
identify non-image fixture data and intentional negative tests.

This is a static literal check, not a language parser or a complete inventory of
container execution. It does not cover image names and tags assembled from
separate values, other dynamic image arguments, or files outside the scanned
`crates/**/tests`, `support`, `test_support` and `test-support` directories. Review
those paths when adding or changing container launch code.

## Manual PostgreSQL qualification

The separate `owned-postgres-manual.yml` workflow is dispatch-only and uses its
own concurrency group. It calls the same local PostgreSQL action as main-push
CI and full release validation. Run it on a selected branch with
`gh workflow run owned-postgres-manual.yml --ref <branch>`.
It does not create skipped check runs for CI's other jobs or share CI's main
concurrency group. The runner has a 120-minute timeout and reclaims disk before
executing the two owned PostgreSQL test families. No release is triggered.

The focused `bash scripts/run-owned-database-lanes.sh migration-journal` lane
executes the PostgreSQL journal and TRUNCATE regressions, journaled dependent
deletes, catalog-read cancellation, and the PostgreSQL router fixture using
test-owned disposable databases. Use it to repeat the journal portion of
`postgres-legacy` after a recorder change.
