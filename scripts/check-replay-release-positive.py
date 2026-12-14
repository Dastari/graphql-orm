#!/usr/bin/env python3
"""Positive source/manifest conformance only; never dispatch CI or refusal tests."""

import importlib.util
import json
import re
import types

from replay_release import (COMPILERS, EXCLUDED_JOBS, QUALIFIED, ROOT, commands,
                            metadata_commands, require, source)


AUTH_PREPARE = r'''
      - id: git-auth
        name: Prepare masked Git authentication
        env:
          GH_TOKEN: ${{ github.token }}
        run: |
          set -euo pipefail
          encoded=$(printf 'x-access-token:%s' "$GH_TOKEN" | base64 -w0)
          echo "::add-mask::${encoded}"
          header="AUTHORIZATION: basic ${encoded}"
          echo "::add-mask::${header}"
          printf 'header=%s\n' "${header}" >> "${GITHUB_OUTPUT}"
'''[1:]
AUTH_ENV = r'''
          GIT_CONFIG_COUNT: "1"
          GIT_CONFIG_KEY_0: http.https://github.com/.extraheader
          GIT_CONFIG_VALUE_0: ${{ steps.git-auth.outputs.header }}
'''[1:]
TAG_HARDENING = r'''
          [[ "${RELEASE_ID}" =~ ^workspace-[0-9]{4}\.[0-9]{2}\.[0-9]{2}\.[0-9]+$ ]]
          git fetch origin main --tags --force
          test "$(git rev-parse HEAD)" = "$(git rev-parse origin/main)"
          test "$(git rev-parse HEAD)" = "${GITHUB_SHA}"
          if git show-ref --verify --quiet "refs/tags/${RELEASE_ID}"; then
            echo "release tag already exists: ${RELEASE_ID}" >&2
            exit 1
          fi
          # Compare the entire tag set with the trusted checked-out package manifests.
          expected_tags=$(for manifest in crates/*/Cargo.toml; do
            awk -F '"' '/^name = / && !name {name=$2} /^version = / {print name "-v" $2; exit}' "$manifest"
          done | LC_ALL=C sort)
          package_tags=$(jq -er '.packages | map(.tag) | sort | .[]' "BUNDLE_DIR/${RELEASE_ID}.json")
          test "${package_tags}" = "${expected_tags}"
          while IFS= read -r package_tag; do
            [[ "${package_tag}" =~ ^[a-z][a-z0-9-]*-v[0-9]+\.[0-9]+\.[0-9]+$ ]]
          done <<<"${package_tags}"
'''[1:]


def check_tag_hardening(tag_step, directory):
    start = tag_step.index('          [[ "${RELEASE_ID}" =~')
    end = tag_step.index('          tags_to_push=()')
    require(tag_step[start:end] == TAG_HARDENING.replace('BUNDLE_DIR', directory),
            'publisher tag hardening differs from exact reviewed literal')
    return tag_step[:start] + tag_step[end:]


def jobs(text):
    text = text.replace("          persist-credentials: false\n", "")
    text = text.replace(AUTH_PREPARE, '')
    text = text.replace(AUTH_ENV, '')
    text = text.replace("        with:\n      -", "      -")
    matches = list(re.finditer(r"(?m)^  ([a-z][a-z0-9-]*):\n", text))
    return {match[1]: text[match.start():matches[i + 1].start() if i + 1 < len(matches) else len(text)]
            for i, match in enumerate(matches) if match.start() > text.index("jobs:\n")}


def load_supply_chain():
    spec = importlib.util.spec_from_file_location(
        "workflow_supply_chain", ROOT / "scripts/check-workflow-supply-chain.py")
    supply_chain = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(supply_chain)
    return supply_chain


def inline_shared_lanes(text, supply_chain):
    """Compare the commands a full lane runs, not the shared lane it calls."""
    for body in supply_chain.jobs(text).values():
        lane = supply_chain.effective_job(ROOT, body)
        require(lane is not None, "full lane calls an unreadable workflow")
        if lane != body:
            text = text.replace(body, lane.rstrip() + "\n\n", 1)
    return text


def without_timeout(body):
    # A job's wall-clock limit is runner capacity, not verification content.
    return re.sub(r"(?m)^    timeout-minutes: [0-9]+\n", "", body)


def without_default_token(body):
    # A calling job must state the read-only token that other jobs inherit from
    # the workflow. Any other permission still differs from the qualified job.
    return body.replace("    permissions:\n      contents: read\n", "", 1)


# The qualified single ORM job now runs as these parallel jobs (#269).
ORM_JOBS = ["orm", "orm-runtime-graphql", "orm-backends"]
# Full-profile lanes added after the qualified snapshot. They have no qualified
# counterpart; the scoped verification record lists them as unexecuted (#494).
ADDED_FULL_JOBS = ["schema-export", "dependency-audit", "owned-postgres-complete", "ai-harnesses",
                   "orm-sqlite-features", "orm-backend-contracts", "orm-case-features",
                   "ai-mssql-parity", "ai-provider-tls", "standalone-fixtures"]
# Reviewed changes to qualified lanes: (current text, qualified text). Each entry
# adds verification or renames a test target; none removes a qualified command.
REVIEWED_LANE_CHANGES = {
    "s3-security": [
        # Storage unit, core integration and doc tests with the S3 feature (#1090).
        ("""      - name: Run S3 storage unit, core integration, and doc tests
        run: |
          cargo test -p graphql-orm-storage --locked --features local,s3 --lib --test storage_core
          cargo test -p graphql-orm-storage --locked --features local,s3 --doc
""", ""),
    ],
    "ai-postgres-parity": [
        # The shared launcher runs the renamed durable_parity target and the
        # effect guard, backup identity and database_parity_ tests (#847).
        ("""    env:
      CARGO_BUILD_JOBS: "1"
      CARGO_PROFILE_DEV_DEBUG: "0"
      CARGO_PROFILE_TEST_DEBUG: "0"
""", ""),
        ("        run: scripts/run-owned-database-lanes.sh ai-postgres\n",
         "        run: cargo test -p graphql-orm-ai --no-default-features --features postgres,provider-openai"
         " --test postgres_parity --locked -- --test-threads=1\n"),
    ],
    "router": [
        # The opt-in pqc feature's tests, Clippy and Rustdoc (#1471).
        ("          cargo test -p graphql-orm-router --features pqc --locked\n", ""),
        ("          cargo clippy -p graphql-orm-router --all-targets --features pqc --locked -- -D warnings\n", ""),
        ('          RUSTDOCFLAGS="-D warnings -D missing_docs" cargo doc -p graphql-orm-router --no-deps'
         " --features pqc --locked\n", ""),
    ],
    "orm-security-sqlite": [
        # Release coverage that only CI ran before (#1028).
        ("""            current_authority hook_request_authority_agql authorization_mode authorized_pagination \\
""", """            current_authority authorization_mode authorized_pagination \\
"""),
    ],
    "orm-security-portable": [
        # The same coverage for SQL Server (#1028).
        ("""        include:
          - backend: sqlite
            targets: subscription_portable_authorization bounded_protected_scans
          - backend: postgres
            targets: subscription_portable_authorization bounded_protected_scans
          # Other lanes run this target on SQLite and PostgreSQL only.
          - backend: mssql
            targets: subscription_portable_authorization bounded_protected_scans authorized_page_context_binding
""", "        backend: [sqlite, postgres, mssql]\n"),
        ("${{ matrix.targets }}", "subscription_portable_authorization bounded_protected_scans"),
    ],
    "alternate-features": [
        # The PostgreSQL backup round trip (#1028).
        ("""      - name: Backup round trip on a test-owned PostgreSQL container
        run: bash scripts/run-owned-database-lanes.sh backup-postgres
""", ""),
    ],
}
# Contract sources that moved after the qualified generator was published.
MOVED_CONTRACT_SOURCES = {
    # Split into submodules (#1285 and #1173).
    "crates/graphql-orm-ai/src/persistence.rs": "crates/graphql-orm-ai/src/persistence/schema_module.rs",
    "crates/graphql-orm-ai-tool-profiles/src/query_plans.rs": "crates/graphql-orm-ai-tool-profiles/src/query_plans/mod.rs",
}
# The qualified publisher is split into a read-only bundle job, which runs every
# step that compiles or interprets code, and a publisher that holds the write,
# OIDC and attestation permissions and runs only verification, attestation,
# tagging and publication (#493). Each step moves byte-identically.
BUNDLE_STEPS = ["Reclaim runner disk", "Generate deterministic release bundle",
                "Build approved router artifact", "Create checksums"]
PUBLISH_STEPS = ["Attest release assets", "Create annotated release tags",
                 "Publish immutable workspace release"]
SHARED_STEPS = ["Restore release tag visibility"]
DIGEST_STEPS = ["Verify the bundle artifact identity",
                "Verify every bundle file against the build job's checksum digest"]
FIXTURE_MANIFEST = "--manifest-path crates/graphql-orm/tests/fixtures/"


def setup_steps(body):
    body = re.sub(r"(?m)^ *#.*\n", "", body)
    return body[body.index("    steps:\n"):body.index("      - name: ")]


def orm_commands(body):
    """Each command line of the job's run blocks, with explicit fixture output."""
    lines = []
    for block in re.findall(r"(?m)^        run: \|\n((?:          .*\n)+)", body):
        for line in block.splitlines():
            line = line.strip()
            # Fixture workspaces build into the shared fixture target directory
            # instead of the source tree; the verified command is unchanged.
            line = re.sub(r"(" + re.escape(FIXTURE_MANIFEST) + r"[^ ]+) --target-dir target/fixtures",
                          r"\1", line)
            lines.append(line)
    return lines


def named_steps(body):
    found = {}
    for match in re.finditer(r"(?m)^      - name: (.+)\n", body):
        end = body.find("\n      - ", match.start() + 1)
        found[match[1]] = body[match.start():end + 1 if end != -1 else len(body)].rstrip() + "\n"
    return found


def job_needs(body):
    listed = re.search(r"(?m)^    needs:\n((?:      - .*\n)+)", body)
    return [line.strip()[2:] for line in listed[1].splitlines()] if listed else []


def check_publisher_split(bundle, publisher, bundle_name, validator, reference=None):
    """The publisher's steps, split across a read-only bundle job."""
    built, published = named_steps(bundle), named_steps(publisher)
    check_tag_hardening(published["Create annotated release tags"],
                        "release-dist" if bundle_name == "release-bundle" else "target/scoped-dist")
    for name in BUNDLE_STEPS:
        require(name not in published, f"publisher runs a bundle step: {name}")
    for name in PUBLISH_STEPS:
        require(name in published and name not in built, f"publisher step missing or moved: {name}")
    for name in SHARED_STEPS + ["Create checksums"]:
        require(name in built, f"bundle step missing: {name}")
    for name in SHARED_STEPS:
        require(published.get(name) == built[name], f"publisher setup changed: {name}")
    if reference is not None:
        original = named_steps(reference)
        # Raw GH_TOKEN is no longer needed by the Git-only tag step.
        original['Create annotated release tags'] = original['Create annotated release tags'].replace(
            '          GH_TOKEN: ${{ github.token }}\n', '')
        previous_install = 'cargo install cargo-cyclonedx --version 0.5.9 --locked'
        current_install = 'python3 scripts/install-reviewed-cargo-tool.py cargo-cyclonedx'
        require(current_install in built['Build approved router artifact'], 'reviewed CycloneDX installer missing')
        built['Build approved router artifact'] = built['Build approved router artifact'].replace(current_install, previous_install)
        binary_check = '          python3 scripts/check-router-binary.py release-dist/graphql-orm-router\n'
        require(binary_check in built['Build approved router artifact'], 'router binary content check missing')
        built['Build approved router artifact'] = built['Build approved router artifact'].replace(binary_check, '', 1)
        for name in BUNDLE_STEPS + SHARED_STEPS:
            require(built.get(name) == original[name], f"bundle step changed: {name}")
        tag_step = check_tag_hardening(published["Create annotated release tags"], "release-dist")
        published["Create annotated release tags"] = tag_step
        for name in PUBLISH_STEPS:
            require(published[name] == original[name], f"publisher step changed: {name}")
        require(reference[reference.index("    permissions:\n"):reference.index("    name:")] in publisher.replace("      actions: read\n", ""),
                "publisher permissions changed")
    for name in DIGEST_STEPS:
        require(name in published, f"publisher does not verify the bundle by digest: {name}")
    require(f"needs.{bundle_name}.outputs.checksums-sha256" in published[DIGEST_STEPS[1]]
            and "sha256sum --check --strict SHA256SUMS" in published[DIGEST_STEPS[1]],
            "publisher checksum verification changed")
    require(job_needs(bundle) == ["guard", validator]
            and job_needs(publisher) == ["guard", validator, bundle_name],
            "publisher validation boundary changed")
    require("    permissions:\n      contents: read\n" in bundle and ": write" not in bundle,
            "bundle job must be read-only")
    require("    permissions:\n      contents: write\n      actions: read\n      id-token: write\n      attestations: write\n" in publisher,
            "publisher permissions changed")
    for forbidden in ["rust-toolchain", "rust-cache", "cargo ", "python3", "reclaim-runner-disk", "upload-artifact"]:
        require(forbidden not in publisher, f"publisher runs build tooling: {forbidden}")
    require("rust-cache" not in bundle, "bundle job restores a cache")


def check_orm_setup(current, previous):
    expected = setup_steps(previous).replace("components: clippy\n", "components: clippy,rust-src\n")
    require(setup_steps(current) == expected, "ORM setup differs from the reviewed rust-src addition")


def check_orm_split(old, new):
    qualified = old["orm"]
    for name in ORM_JOBS:
        check_orm_setup(new[name], qualified)
        require("    needs: guard\n" in new[name], f"ORM job dependency changed: {name}")
    split = [line for name in ORM_JOBS for line in orm_commands(new[name])]
    expected = orm_commands(qualified)
    # The SQLite migration API fixture command is byte-identical to the one the
    # default suite's consumer_fixtures migration API runner executes.
    expected[expected.index("for backend in sqlite postgres mssql; do")] = "for backend in postgres mssql; do"
    # Runtime search coverage was added after the qualified snapshot.
    expected = [line.replace("--test runtime_relations -- --test-threads=1",
                             "--test runtime_relations --test runtime_search_graphql --test runtime_search_writes -- --test-threads=1")
                .replace("--features postgres,runtime-graphql --lib --test runtime_graphql --test runtime_mutations -- --test-threads=1",
                         "--features postgres,runtime-graphql --lib --test runtime_graphql --test runtime_mutations --test runtime_search_graphql --test runtime_search_writes --test runtime_search_ir -- --test-threads=1")
                .replace("--test runtime_search_graphql", "--test runtime_live --test runtime_search_graphql")
                # Runtime operation assurance coverage was added after the qualified snapshot.
                .replace("--test runtime_search_writes -- --test-threads=1",
                         "--test runtime_search_writes --test runtime_operation_assurance -- --test-threads=1")
                # Runtime scalar read-back coverage was added after the qualified snapshot.
                .replace("--features sqlite,runtime-graphql --lib --test runtime_graphql --test runtime_mutations ",
                         "--features sqlite,runtime-graphql --lib --test runtime_graphql --test runtime_mutations --test runtime_scalar_readback ")
                .replace("--features postgres,runtime-graphql --lib --test runtime_graphql --test runtime_mutations ",
                         "--features postgres,runtime-graphql --lib --test runtime_graphql --test runtime_mutations --test runtime_scalar_readback ")
                # The two SQLite runtime query binaries now share one harness.
                .replace("--test runtime_queries --test runtime_relations", "--test sqlite_runtime_queries")
                for line in expected]
    # Backend target coverage is deliberately stronger than the qualified job.
    old_check = "cargo check -p graphql-orm --no-default-features --features postgres --locked"
    expected[expected.index(old_check):expected.index(old_check) + 1] = [
        "for backend in postgres mssql sqlite,mssql; do",
        'cargo check -p graphql-orm --locked --no-default-features --features "$backend" --all-targets',
        'cargo clippy -p graphql-orm -p graphql-orm-macros --locked --no-default-features --features "$backend" --all-targets -- -D warnings',
        "done",
    ]
    # Reviewed additive PostgreSQL coverage already present on main (#507).
    expected = [line.replace('--test runtime_strings -- --include-ignored',
                             '--test runtime_strings --test full_text_search -- --include-ignored')
                .replace('--test host_timestamps --locked -- --ignored',
                         '--test host_timestamps --test point_read_visibility_backends --test visible_row_pages --locked -- --ignored')
                if line.startswith('cargo test -p graphql-orm ') else line for line in expected]
    expected += [
        # postgres_rls and postgres_rls_drift share the postgres_rls_contracts harness (#771).
        'cargo test -p graphql-orm --locked --no-default-features --features postgres --test postgres_rls_contracts -- --include-ignored --test-threads=1',
        'cargo test -p graphql-orm --locked --no-default-features --features postgres,change-journal --test postgres_rls_coverage --test postgres_change_journal_paths --test dependent_delete_repro -- --include-ignored --test-threads=1',
        # Fail closed if the filtered catalog_read_cancellation test matches nothing (#1539).
        'scripts/run-filtered-cargo-test.sh -p graphql-orm --locked --no-default-features --features postgres,change-journal --lib catalog_read_cancellation -- --include-ignored --test-threads=1',
    ]
    # The naming features became build variables (#508): the same test under
    # the same PascalCase-field, snake_case-argument contract.
    old_case = "cargo test -p graphql-orm --no-default-features --features sqlite,field-case-pascal,argument-case-snake --test federation_entity_keys_case_features --locked"
    expected[expected.index(old_case)] = (
        "GRAPHQL_ORM_FIELD_CASE=PascalCase GRAPHQL_ORM_ARGUMENT_CASE=snake_case "
        "cargo test -p graphql-orm --no-default-features --features sqlite --test federation_entity_keys_case_features --locked")
    # Standalone test binaries joined shared harnesses with the same tests (#1011).
    # SQLite runtime coverage gained the format tests that CI ran (#1028).
    expected = [line.replace("--test migration_apply --test legacy_migration_history", "--test migration_apply_contracts")
                .replace("--test federation_entity_keys_mssql", "--test mssql_federation_contracts")
                .replace("--test runtime_operation_assurance -- ", "--test runtime_operation_assurance --test runtime_graphql_formats -- ")
                for line in expected]
    # The shared fixture harness only enables its cross-crate relations
    # module in this PostgreSQL lane. Record and query IR tests run together.
    expected = [line.replace("--test cross_crate_relations_fixture", "--test cross_crate_fixtures")
                .replace("--test runtime_records --test query_ir", "--test runtime_record_contracts")
                if line.startswith("cargo test -p graphql-orm ") else line for line in expected]
    # Fail closed if `-- --ignored` runs match zero tests (#1539).
    expected = [line.replace("cargo test ", "scripts/run-filtered-cargo-test.sh ", 1)
                if line.startswith("cargo test ") and " -- --ignored" in line else line
                for line in expected]
    require(sorted(split) == sorted(expected), "ORM lane commands changed by the split")
    for line in [line for name in ORM_JOBS for line in new[name].splitlines()
                 if FIXTURE_MANIFEST in line and line.strip().startswith(("cargo ", "scripts/run-filtered-cargo-test.sh "))]:
        require("--target-dir target/fixtures" in line, "fixture command builds into the source tree")
    require("CARGO_BUILD_JOBS" not in new["orm"] and "CARGO_BUILD_JOBS" not in new["orm-backends"]
            and new["orm-runtime-graphql"].count('CARGO_BUILD_JOBS: "2"') == 1,
            "ORM lane build parallelism changed")


# Reviewed expansion: full router tests already run on 1.97.1 in the router job.
MSRV_SCRIPT = """#!/usr/bin/env bash
set -euo pipefail
# Invoke under the caller's build resource wrapper, like any other Cargo lane.
python3 scripts/check-msrv.py
export CARGO_BUILD_JOBS=1
cargo check --workspace --all-targets --locked
for backend in postgres mssql; do
  cargo check -p graphql-orm --no-default-features --features "${backend}" --all-targets --locked
done
cargo check -p graphql-orm-ai --no-default-features --features postgres,provider-openai --locked
cargo check -p graphql-orm-ai --no-default-features --features mssql --locked
cargo check -p graphql-orm-storage --no-default-features --features local,s3,smb,azure --locked
cargo check -p graphql-orm-backup --no-default-features --features local,orm-postgres --locked
cargo check -p graphql-orm-router --features auth-agql --locked
"""

def check_msrv_expansion(current, previous, script):
    expected = previous.replace("Router minimum supported Rust version", "Workspace minimum supported Rust version").replace("Verify router minimum", "Verify workspace minimum").replace("toolchain: 1.90.0", "toolchain: 1.97.1")
    expected = expected.replace("          cargo test -p graphql-orm-router-protocol --locked\n          cargo test -p graphql-orm-router --locked\n", "          scripts/check-msrv.sh\n")
    require(without_timeout(current).rstrip() == without_timeout(expected).rstrip(), "workspace MSRV job differs from its reviewed expansion")
    require(script == MSRV_SCRIPT, "workspace MSRV commands differ from the reviewed expansion")


def main():
    workflow = (ROOT / ".github/workflows/release.yml").read_text()
    old = jobs(source(QUALIFIED, ".github/workflows/release.yml").decode())
    supply_chain = load_supply_chain()
    new = jobs(inline_shared_lanes(workflow, supply_chain))
    for name in EXCLUDED_JOBS:
        require(name in new, f"full lane is missing from release.yml: {name}; restore it, or record its "
                "reviewed removal in scripts/replay_release.py")
    require(sorted(ADDED_FULL_JOBS) == sorted(supply_chain.LANE_COMMANDS),
            "LANE_COMMANDS in check-workflow-supply-chain.py must name the commands of every added full lane")
    require("default: full\n" in workflow and "- replay-scoped-positive-v1\n" in workflow,
            "full profile must remain the default")
    # Every original matrix command, provider enumeration, failure/skip rule,
    # permission and full publisher step is byte-identical after selection.
    # Only the job-level timeout may differ, and the qualified ORM job is split
    # into parallel jobs that together run the same commands. The MSRV job has
    # one exact reviewed expansion; full router tests already use that compiler.
    for name in ADDED_FULL_JOBS:
        require(name in EXCLUDED_JOBS and name not in old, f"added full lane is not recorded: {name}")
        require(new[name].startswith(f"  {name}:\n    if: inputs.validation_profile == 'full'\n")
                and "    needs: guard\n" in new[name], f"added full lane selection changed: {name}")
    require("run: scripts/check-schema-export.sh" in new["schema-export"],
            "release validation must run the macros tests and schema-export check")
    for name in [job for job in EXCLUDED_JOBS if job not in ORM_JOBS and job not in ADDED_FULL_JOBS]:
        body = new[name].replace("    if: inputs.validation_profile == 'full'\n", "", 1)
        if name == "workspace-integrity":
            current = """      - name: Check workflow and test-image supply-chain pins
        run: |
          python3 scripts/check-workflow-supply-chain.py
          python3 scripts/test-workflow-supply-chain.py
          python3 scripts/test-release-approval.py
"""
            require(current in body, "workflow supply-chain gate is required")
            body = body.replace(current, "", 1)
        if name == "orm-security-sqlite":
            current = """      - name: Require exact receiver-purpose admission
        run: bash scripts/run-security-test-targets.sh sqlite,receiver-admission receiver_admission
"""
            require(current in body, "receiver admission security gate is required")
            body = body.replace(current, "", 1)
        for current, previous in REVIEWED_LANE_CHANGES.get(name, []):
            require(body.count(current) == 1, f"reviewed lane change is missing: {name}: {(current.split(chr(10))[0]).strip()}")
            body = body.replace(current, previous, 1)
        if name == "sqlserver-security":
            previous = """      - name: Verify TLS, writes, and retained query notifications on owned servers
        run: cargo test -p graphql-orm --locked --no-default-features --features mssql --test mssql_tls --test mssql_writes --test mssql_notifications -- --ignored --test-threads=1
"""
            current = """      - name: Execute the complete owned MSSQL lane
        env:
          GRAPHQL_ORM_TEST_MSSQL_PULL: missing
        run: scripts/run-owned-database-lanes.sh mssql
      - name: Verify TLS and retained query notifications on owned servers
        env:
          GRAPHQL_ORM_TEST_MSSQL_PULL: missing
        run: scripts/run-filtered-cargo-test.sh -p graphql-orm --locked --no-default-features --features mssql --test mssql_owned_connections -- --ignored --test-threads=1
"""
            require(current in body, "complete owned MSSQL execution is required")
            body = body.replace(current, previous, 1)
        if name == "ai-graphql-naming":
            # The `graphql-case-pascal` feature became build variables (#508).
            # The lane runs the same test under the same PascalCase contract.
            previous = """      - run: cargo test -p graphql-orm-ai --features graphql-case-pascal --test graphql_naming --locked
"""
            current = """      - run: cargo test -p graphql-orm-ai --test graphql_naming --locked
        env:
          GRAPHQL_ORM_AI_CASE: PascalCase
          GRAPHQL_ORM_RESOLVER_CASE: PascalCase
          GRAPHQL_ORM_ARGUMENT_CASE: PascalCase
          GRAPHQL_ORM_FIELD_CASE: PascalCase
"""
            require(current in body, "the AI naming lane must run under the PascalCase build variables")
            body = body.replace(current, previous, 1)
        if name == "router-msrv":
            check_msrv_expansion(body, old[name], (ROOT / "scripts/check-msrv.sh").read_text())
            require(all(command in new["router"] for command in [
                "cargo test -p graphql-orm-router-protocol --locked",
                "cargo test -p graphql-orm-router --locked",
            ]), "full router tests must remain at the workspace minimum compiler")
            body = old[name]
        require(without_default_token(without_timeout(body)).rstrip()
                == without_default_token(without_timeout(old[name])).rstrip(),
                f"full profile changed: {name}")
    check_orm_split(old, new)
    validate = new["validate"].replace("    if: inputs.validation_profile == 'full'\n", "", 1)
    lanes = re.findall(r"(?m)^      - ([a-z0-9-]+)\n", validate[validate.index("    needs:\n"):validate.index("    runs-on:")])
    require(sorted(lanes) == sorted(["guard", *EXCLUDED_JOBS]), "validation must need every full lane")
    require(validate[validate.index("    runs-on:"):].rstrip()
            == old["validate"][old["validate"].index("    runs-on:"):].rstrip(), "full profile changed: validate")
    for name in ["replay-scoped-integrity", "replay-scoped-positive", "replay-scoped-validate",
                 "release-scoped-bundle", "release-scoped"]:
        require("if: inputs.validation_profile == 'replay-scoped-positive-v1'" in new[name],
                "scoped selection must be explicit")
        require("always()" not in new[name] and "continue-on-error" not in new[name],
                "scoped validation must not bypass failures/skips")
    require("needs: [guard, replay-scoped-integrity, replay-scoped-positive]" in new["replay-scoped-validate"],
            "scoped mandatory dependencies changed")
    require(new["release"].startswith("  release:\n    if: inputs.validation_profile == 'full'\n")
            and new["release-bundle"].startswith("  release-bundle:\n    if: inputs.validation_profile == 'full'\n"),
            "full publisher selection changed")
    require("if: inputs.validation_profile == 'replay-scoped-positive-v1'" in new["release-scoped-bundle"],
            "scoped selection must be explicit")
    check_publisher_split(new["release-bundle"], new["release"], "release-bundle", "validate", old["release"])
    check_publisher_split(new["release-scoped-bundle"], new["release-scoped"],
                          "release-scoped-bundle", "replay-scoped-validate")
    require("--verification-evidence" in new["release-scoped-bundle"]
            and 'push --atomic origin' in new["release-scoped"]
            and 'test "$(git rev-parse HEAD)" = "$(git rev-parse origin/main)"' in new["release-scoped"],
            "scoped evidence/atomic publication missing")
    require("environment: release" in new["guard"] and 'test "${INCLUDE_ROUTER}" = false' in new["guard"]
            and 'test "${GITHUB_SHA}" = "${TARGET_REF}"' in new["guard"], "protected source-only entry guard changed")
    for compiler in COMPILERS:
        specs = commands(compiler)
        require(len(specs) == 38, "literal positive command count changed")
        require(all("--all-features" not in spec["command"] for spec in specs), "unsupported workspace feature union")
        tests = [spec for spec in specs if "test" in spec["command"]]
        require(sum(spec["expectedTests"] or 0 for spec in tests) == 16,
                "positive test counts changed")
    literal = json.loads((ROOT / "docs/operations/release/replay-positive-commands.json").read_text())
    require(literal == {"metadata": metadata_commands(), **{c: commands(c) for c in COMPILERS}},
            "literal command reference differs from implementation")
    module_spec = importlib.util.spec_from_file_location("release_manifest", ROOT / "scripts/generate-release-manifest.py")
    module = importlib.util.module_from_spec(module_spec)
    module_spec.loader.exec_module(module)
    first = module.build_manifest("workspace-2000.01.01.1", "HEAD", True)
    second = module.build_manifest("workspace-2000.01.01.1", "HEAD", True)
    require(first == second and module.render_notes(first) == module.render_notes(second),
            "positive manifest generation is not deterministic")
    require("verification" not in first, "default full manifest shape changed")
    original = types.ModuleType("original_release_manifest")
    original.__file__ = str(ROOT / "scripts/generate-release-manifest.py")
    generator = source(QUALIFIED, "scripts/generate-release-manifest.py").decode()
    for previous, current in MOVED_CONTRACT_SOURCES.items():
        require(f'"{previous}"' in generator, f"qualified generator does not read {previous}")
        generator = generator.replace(f'"{previous}"', f'"{current}"')
    exec(compile(generator, original.__file__, "exec"), original.__dict__)
    require(first == original.build_manifest("workspace-2000.01.01.1", "HEAD", False)
            and module.render_notes(first) == original.render_notes(first),
            "default full manifest or notes changed from released generator")
    contracts = first["contracts"]
    require(len({row["name"] for row in contracts}) == len(contracts)
            and contracts == sorted(contracts, key=lambda row: row["name"]), "contract order changed")
    replay = [row for row in contracts if row["name"].startswith("graphql-orm-owned-planning-replay-")]
    require(len(replay) == 3, "both explicit recipes and format must remain recorded")
    print(f"Positive release conformance: {len(EXCLUDED_JOBS)} full lanes preserve reviewed backend coverage and the ORM job split; "
          f"{len(ADDED_FULL_JOBS)} additive full lanes; publishers split from read-only bundle jobs; 5 explicit scoped jobs; "
          "deterministic manifest and three replay contract rows.")


if __name__ == "__main__":
    main()
