#!/usr/bin/env python3
"""Regression tests for scripts/check-workflow-supply-chain.py.

Each test copies the files the checker reads into a temporary tree, reverts
one hardening rule, and requires the checker to report it. The unmodified copy
must pass, so every failure is caused by the single reverted rule.
"""

import hashlib
import importlib.util
import shutil
import json
import os
import re
import subprocess
import tempfile
import unittest
import unittest.mock
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
SPEC = importlib.util.spec_from_file_location("supply_chain", ROOT / "scripts/check-workflow-supply-chain.py")
supply_chain = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(supply_chain)
workflow_yaml = supply_chain.workflow_yaml

COPIED = [
    ".github",
    "compose.yaml",
    "crates/graphql-orm-router/fuzz/run.sh",
    "crates/graphql-orm-storage/tests/samba/run.sh",
]
COPIED += [str(p.relative_to(ROOT)) for p in sorted((ROOT / "scripts").glob("*.sh"))]
COPIED += [str(p.relative_to(ROOT)) for p in supply_chain.test_source_files(ROOT)]
COPIED += [str(p.relative_to(ROOT)) for p in (ROOT / "crates").rglob("*")
           if p.is_file() and (p.name == "Dockerfile" or p.name.endswith(".Dockerfile") or p.name.startswith("Dockerfile."))]
CHECKOUT = "actions/checkout@fbc6f3992d24b796d5a048ff273f7fcc4a7b6c09 # v5"
TOOLCHAIN = "dtolnay/rust-toolchain@cf201f30d2291af293e25b32e435b13c42d51aaf # 1.97.1"
CACHE = "Swatinem/rust-cache@6323deb102c322ba6fcbdcafc7e3dddab59af2b6 # v2"


class SupplyChainTests(unittest.TestCase):
    def setUp(self):
        self.directory = tempfile.TemporaryDirectory(prefix="workflow-supply-chain-")
        self.root = Path(self.directory.name)
        for name in COPIED:
            source, target = ROOT / name, self.root / name
            target.parent.mkdir(parents=True, exist_ok=True)
            if source.is_dir():
                shutil.copytree(source, target)
            else:
                shutil.copy2(source, target)

    def tearDown(self):
        self.directory.cleanup()

    def edit(self, name, old, new, count=1):
        path = self.root / name
        text = path.read_text()
        self.assertGreaterEqual(text.count(old), count, f"{name} no longer contains {old!r}")
        path.write_text(text.replace(old, new, count))

    def messages(self):
        return supply_chain.check(self.root)[0]

    def assertReported(self, fragment):
        messages = self.messages()
        self.assertTrue(any(fragment in message for message in messages),
                        f"expected {fragment!r} in {messages}")

    def release_job(self, name):
        return supply_chain.jobs((self.root / ".github/workflows/release.yml").read_text())[name]

    def test_checkout_credentials_are_not_persisted(self):
        self.edit(".github/workflows/ci.yml", "persist-credentials: false", "persist-credentials: true")
        self.assertReported("checkout must disable persisted credentials")

    def test_publisher_tag_validation_is_required(self):
        self.edit(".github/workflows/release.yml", "test \"${package_tags}\" = \"${expected_tags}\"", ": # removed tag binding")
        self.assertReported("publisher must bind tags to workspace manifests")

    def test_floating_rust_postgres_image_is_rejected(self):
        path = self.root / "crates/example/tests/image.rs"
        path.parent.mkdir(parents=True)
        path.write_text('const IMAGE: &str = "postgres:17-alpine";')
        self.assertReported("Rust test image is not pinned by digest")

    def test_scoped_unexpected_manifest_tag_fails_before_tag_creation(self):
        self.test_unexpected_manifest_tag_fails_before_tag_creation("release-scoped", "target/scoped-dist")

    def test_unexpected_manifest_tag_fails_before_tag_creation(self, job_name="release", directory="release-dist"):
        # Run the actual publisher shell with a recording git stub; never push or tag.
        job = self.release_job(job_name)
        script = next(code for code in supply_chain.run_scripts(job) if "tags_to_push=()" in code)
        binary = self.root / "bin"
        binary.mkdir()
        git = binary / "git"
        git.write_text('#!/bin/bash\ncase "$*" in\n*show-ref*) if [[ ${EXISTING_RELEASE:-} == 1 ]]; then exit 0; fi; exit 1;;\n*origin/main*) echo \"${MAIN_SHA:-a}\";;\n*rev-parse*) echo a;;\ntag*) echo tagged >> "$TAG_LOG";;\nesac\n')
        git.chmod(0o755)
        tags = []
        for manifest in ROOT.glob("crates/*/Cargo.toml"):
            target = self.root / manifest.relative_to(ROOT)
            target.parent.mkdir(parents=True, exist_ok=True)
            target.write_text(manifest.read_text())
            import tomllib
            package = tomllib.loads(manifest.read_text())["package"]
            tags.append({"tag": package["name"] + "-v" + package["version"]})
        dist = self.root / directory
        dist.mkdir(parents=True)
        manifest = dist / "workspace-2000.01.01.1.json"
        env = {**os.environ, "PATH": str(binary) + ":" + os.environ["PATH"],
               "RELEASE_ID": "workspace-2000.01.01.1", "GITHUB_SHA": "a",
               "GH_TOKEN": "test", "TAG_LOG": str(self.root / "tag.log")}
        for extra in ["other-v1.0.0", "--force", "graphql-orm-v999.0.0"]:
            manifest.write_text(json.dumps({"packages": tags + [{"tag": extra}]}))
            result = subprocess.run(["bash", "-c", script], cwd=self.root, env=env, capture_output=True)
            self.assertNotEqual(result.returncode, 0)
            self.assertFalse((self.root / "tag.log").exists())
        manifest.write_text(json.dumps({"packages": tags}))
        for invalid in ["workspace-2000.01.01.1\n", "..", "refs/workspace-2000.01.01.1", "-workspace-2000.01.01.1"]:
            invalid_result = subprocess.run(["bash", "-c", script], cwd=self.root,
                                            env={**env, "RELEASE_ID": invalid}, capture_output=True)
            self.assertNotEqual(invalid_result.returncode, 0)
            self.assertFalse((self.root / "tag.log").exists())
        moved = subprocess.run(["bash", "-c", script], cwd=self.root,
                               env={**env, "MAIN_SHA": "b"}, capture_output=True)
        self.assertNotEqual(moved.returncode, 0)
        self.assertFalse((self.root / "tag.log").exists())
        existing = subprocess.run(["bash", "-c", script], cwd=self.root,
                                  env={**env, "EXISTING_RELEASE": "1"}, capture_output=True)
        self.assertNotEqual(existing.returncode, 0)
        self.assertFalse((self.root / "tag.log").exists())
        result = subprocess.run(["bash", "-c", script], cwd=self.root, env=env, capture_output=True)
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertTrue((self.root / "tag.log").exists())

    def test_other_test_images_and_dockerfile_names(self):
        for directory in ["crates/example/tests", "crates/example/src/test_support", "crates/example/test-support"]:
            path = self.root / directory / "images.rs"
            path.parent.mkdir(parents=True, exist_ok=True)
            for ref in ["docker.io/library/postgres:17-alpine", "redis:7", "mcr.microsoft.com/mssql/server:2022-latest", "registry.example:5000/team/image:v1"]:
                path.write_text('const IMAGE: &str = "' + ref + '";')
                self.assertReported("Rust test image is not pinned by digest")
            path.unlink()
        for extension in ['toml', 'yaml', 'json', 'js']:
            path = self.root / "crates/example/tests" / ('images.' + extension)
            path.write_text('"docker.io/library/redis:7"')
            self.assertReported("Rust test image is not pinned by digest")
            path.unlink()
        for name in ["test.Dockerfile", "Dockerfile.test"]:
            path = self.root / "crates/example/tests" / name
            path.write_text("FROM redis:7\n")
            self.assertReported("Dockerfile image is not pinned by digest")
            path.unlink()

    def test_cargo_feature_dependency_syntax_keeps_image_checks(self):
        path = self.root / "crates/example/tests/fixtures/example/Cargo.toml"
        path.parent.mkdir(parents=True, exist_ok=True)
        features = '''[features]
default = [
    "dep:graphql-orm-ai",
]
'''
        path.write_text(features)
        self.assertEqual(self.messages(), [])
        path.write_text(features + 'redis = ["redis:7"]\n')
        self.assertReported("test image is not pinned by digest: redis:7")
        path.write_text(features + '[package.metadata.example]\nimage = "dep:graphql-orm-ai"\n')
        self.assertReported("test image is not pinned by digest: dep:graphql-orm-ai")

    def test_manual_dispatch_is_separate_and_shares_the_postgres_action(self):
        ci = (self.root / '.github/workflows/ci.yml').read_text()
        self.assertNotIn('workflow_dispatch', ci)
        self.assertIn("if: github.event_name == 'push' && github.ref == 'refs/heads/main'",
                      supply_chain.jobs(ci)['owned-postgres-complete'])
        manual = (self.root / '.github/workflows/owned-postgres-manual.yml').read_text()
        self.assertIn('  workflow_dispatch:', manual)
        self.assertNotIn('  push:', manual)
        self.assertNotIn('  pull_request:', manual)
        self.assertIn('group: owned-postgres-manual-', manual)
        for file, name in [('ci.yml', 'owned-postgres-complete'),
                           ('owned-postgres-manual.yml', 'qualify-postgres'),
                           ('release.yml', 'owned-postgres-complete')]:
            body = supply_chain.jobs((self.root / '.github/workflows' / file).read_text())[name]
            self.assertIn('uses: ./.github/actions/owned-postgres-complete', body)
            self.assertIn('timeout-minutes: 120', body)
        self.edit('.github/workflows/owned-postgres-manual.yml',
                  './.github/actions/owned-postgres-complete', './.github/actions/other')
        self.assertReported('owned PostgreSQL caller must use the shared action')

    def test_postgres_lane_selects_remaining_ignored_targets(self):
        # Record the launcher arguments without building or starting containers.
        binary = self.root / "bin"
        binary.mkdir()
        cargo = binary / "cargo"
        cargo.write_text('#!/bin/bash\nprintf "%s\\n" "$*"\n'
                         'printf "test result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out\\n"\n')
        cargo.chmod(0o755)
        env = {**os.environ, "PATH": str(binary) + ":" + os.environ["PATH"]}
        for variable in ("DATABASE_URL", "TEST_DATABASE_URL", "MSSQL_TEST_DATABASE_URL"):
            env.pop(variable, None)
        result = subprocess.run(
            ["bash", "scripts/run-owned-database-lanes.sh", "postgres"],
            cwd=ROOT, env=env, check=True, capture_output=True, text=True,
        )
        selected = set()
        for line in result.stdout.splitlines():
            if "--test-threads=1" in line and ("--ignored" in line or "--include-ignored" in line):
                arguments = line.split()
                selected.update(value for option, value in zip(arguments, arguments[1:]) if option == "--test")
        for target in (
            "postgres_owned_contracts", "bounded_mutation_sentinels",
            "row_count_refusals", "delete_propagation", "denied_relations",
            "host_integer_key", "host_primary_keys",
            "postgres_runtime_repository",
        ):
            with self.subTest(target=target):
                self.assertIn(target, selected)

    def test_untagged_container_run_image_is_rejected(self):
        path = self.root / 'crates/example/tests/container.rs'
        path.parent.mkdir(parents=True)
        for call in ['Command::new("docker").args(["run", "redis"]).status();',
                     'Command::new("podman").arg("run").arg("redis").status();',
                     'subprocess.run(["docker", "run", "redis"])',
                     "subprocess.run(['docker', 'run', 'redis'])",
                     'Command::new("docker").args(["run", "-d", "--name", "owned", "docker.io/library/redis"]).status();']:
            path.write_text(call)
            self.assertReported('container run image is not pinned by digest')
        path.write_text('Command::new("docker").args(["run", "redis@sha256:' + 'a' * 64 + '"]).status();')
        self.assertEqual(self.messages(), [])
        path.write_text('Command::new("docker").args(["run", "--memory", "4g", "--memory-swap", "4g", "redis@sha256:' + 'a' * 64 + '"]).status();')
        self.assertEqual(self.messages(), [])

    def test_credentials_are_masked_and_never_passed_in_git_argv(self):
        workflow = supply_chain.jobs((self.root / '.github/workflows/release.yml').read_text())
        count = 0
        for name, body in workflow.items():
            if 'GIT_CONFIG_COUNT:' not in body:
                continue
            count += 1
            self.assertEqual(body.count('- id: git-auth'), 1)
            self.assertIn('set -euo pipefail\n          encoded=$(', body)
            self.assertIn('echo "::add-mask::${encoded}"', body)
            self.assertIn('echo "::add-mask::${header}"', body)
            self.assertIn('GIT_CONFIG_KEY_0: http.https://github.com/.extraheader', body)
            self.assertNotIn('git -c ', body)
            self.assertNotIn('git config http.', body)
            # Only Git steps receive the config, not the later bundle compiler.
            for step in supply_chain.steps(body):
                if any('name: ' + name in step for name in
                       ['Restore release tag visibility', 'Create annotated release tags']):
                    self.assertNotIn('GH_TOKEN:', step)
                if 'GIT_CONFIG_COUNT:' in step:
                    self.assertTrue('git fetch' in step or 'git push' in step)
                    self.assertNotIn('cargo ', step)
        self.assertEqual(count, 5)

    def test_ci_and_release_call_the_same_shared_lanes(self):
        lanes = [path.stem.removeprefix("lane-") for path in (self.root / ".github/workflows").glob("lane-*.yml")]
        self.assertGreaterEqual(len(lanes), 12)
        for file, ci in [("ci.yml", "true"), ("release.yml", "false")]:
            workflow = supply_chain.jobs((self.root / ".github/workflows" / file).read_text())
            for name in lanes:
                with self.subTest(file=file, lane=name):
                    self.assertEqual(supply_chain.called_workflow(workflow[name]),
                                     f"./.github/workflows/lane-{name}.yml")
                    called = (self.root / f".github/workflows/lane-{name}.yml").read_text()
                    # Swatinem/rust-cache keys its cache on the called job's id.
                    self.assertEqual(list(supply_chain.jobs(called)), [name])
                    if "      ci:\n" in called:
                        self.assertIn(f"      ci: {ci}\n", workflow[name])

    def test_unlocked_dependencies_cannot_block_a_release(self):
        # fresh-consumers resolves whatever third parties published that day.
        command = "python3 scripts/check-storage-fresh-consumers.py"
        workflows = self.root / ".github/workflows"
        self.assertIn(f"      - run: {command}\n", supply_chain.jobs((workflows / "ci.yml").read_text())["fresh-consumers"])
        for file in [workflows / "release.yml", *workflows.glob("lane-*.yml")]:
            self.assertNotIn("check-storage-fresh-consumers", file.read_text())

    def test_release_lanes_run_the_release_commands(self):
        release = supply_chain.effective_job(self.root, self.release_job("s3-security"))
        self.assertIn("          ref: ${{ inputs.target_ref }}\n", release)
        self.assertIn("run: bash scripts/run-owned-s3-security-tests.sh\n", release)
        self.assertIn("cargo test -p graphql-orm-storage --locked --features local,s3 --lib", release)
        self.assertNotIn("inputs.ci", release)
        self.assertNotIn(supply_chain.CI_ONLY_STEP, release)
        ci = supply_chain.jobs((self.root / ".github/workflows/ci.yml").read_text())["s3-security"]
        ci = supply_chain.effective_job(self.root, ci)
        self.assertIn("run: bash scripts/run-owned-s3-security-tests.sh --nextest\n", ci)
        self.assertIn(f"      - uses: {supply_chain.CI_ONLY_STEP}\n", ci)

    def test_release_validation_follows_the_schema_export_call(self):
        self.edit(".github/workflows/lane-schema-export.yml", "run: scripts/check-schema-export.sh", "run: 'true'")
        self.assertReported("full release validation does not run scripts/check-schema-export.sh")

    def test_calling_jobs_pass_only_a_read_token_and_the_release_commit(self):
        call = "    uses: ./.github/workflows/lane-s3-security.yml\n"
        read = "    permissions:\n      contents: read\n" + call
        ref = call + "    with:\n      ref: ${{ inputs.target_ref }}\n"
        for old, new, message in [
            (call, call + "    secrets: inherit\n", "s3-security: calling job must not pass secrets"),
            (call, call + "    secrets:\n      TOKEN: ${{ secrets.TOKEN }}\n", "s3-security: calling job must not pass secrets"),
            (read, call, "s3-security: calling job must pass an explicit read-only token"),
            (read, read.replace("contents: read", "contents: write"),
             "s3-security: calling job must pass an explicit read-only token"),
            (read, read.replace(":\n      contents: read", ": write-all"),
             "s3-security: calling job must pass an explicit read-only token"),
            (ref, call + "    with:\n", "s3-security: release lane does not pass the release commit"),
            (call, "    uses: example/shared/.github/workflows/lane.yml@" + "a" * 40 + " # v1\n",
             "s3-security: calls a workflow outside this repository"),
            (call, "    uses: ./.github/workflows/absent.yml\n", "s3-security: calls a missing workflow"),
            (call, "    uses: ./.github/workflows/fuzz.yml\n", "s3-security: calls a workflow without a workflow_call trigger"),
        ]:
            with self.subTest(message=message, new=new):
                path = self.root / ".github/workflows/release.yml"
                original = path.read_text()
                self.edit(".github/workflows/release.yml", old, new)
                self.assertReported(message)
                path.write_text(original)

    def test_shared_lanes_cannot_be_dispatched_skipped_or_widened(self):
        lane = ".github/workflows/lane-s3-security.yml"
        job = "  s3-security:\n"
        step = "      - name: Lint the supported storage target profile\n"
        for old, new, message in [
            ("  workflow_call:\n", "  workflow_dispatch:\n  workflow_call:\n", "must have workflow_call as its only trigger"),
            ("\npermissions:\n", "    secrets:\n      TOKEN:\n        required: true\n\npermissions:\n", "must not declare secrets"),
            ("  contents: read\n", "  contents: write\n", "workflow-level permissions must be explicit and read-only"),
            (job, job + "    permissions:\n      id-token: write\n", "s3-security: shared lane must not hold write permissions"),
            (job, job + "    if: inputs.ci\n", "s3-security: shared lane job must not be conditional"),
            (step, step + "        continue-on-error: true\n", "must not tolerate a failed step"),
            (step, step + "        if: inputs.ci\n", "s3-security: verification step may be skipped: if: inputs.ci"),
            ("          ref: ${{ inputs.ref }}\n", "", "s3-security: must check out the commit it is given"),
            ("    timeout-minutes: 45\n", "", "s3-security: job must have a positive timeout"),
            (f"uses: {CACHE}", "uses: Swatinem/rust-cache@v2", "action is not pinned to a full commit SHA"),
            (job, "  nested:\n    uses: ./.github/workflows/lane-schema-export.yml\n" + job,
             "nested: shared lane must not call another workflow"),
        ]:
            with self.subTest(message=message):
                path = self.root / lane
                original = path.read_text()
                self.edit(lane, old, new)
                self.assertReported(message)
                path.write_text(original)

    def test_workspace_integrity_runs_both_contract_suites(self):
        ci = supply_chain.jobs((self.root / '.github/workflows/ci.yml').read_text())
        for script in ['check-workflow-supply-chain.py', 'test-workflow-supply-chain.py',
                       'test-release-workflow-contract.py', 'test-reviewed-cargo-tool.py',
                       'check-replay-release-positive.py', 'test-router-notices.py',
                       'generate-router-notices.py --check']:
            self.assertIn('          python3 scripts/' + script + '\n', ci['workspace-integrity'])

    def test_current_tree_passes(self):
        self.assertEqual(self.messages(), [])

    def test_mutable_action_tags_are_rejected(self):
        # The #492 regression: the schema-export job used floating tags.
        self.edit(".github/workflows/ci.yml", f"      - uses: {CHECKOUT}\n", "      - uses: actions/checkout@v4\n")
        self.assertReported("action is not pinned to a full commit SHA: actions/checkout@v4")

    def test_missing_version_comment_is_rejected(self):
        self.edit(".github/workflows/ci.yml", f"uses: {CACHE}", f"uses: {CACHE.split(' #')[0]}")
        self.assertReported("pinned action has no version comment")

    def test_floating_toolchains_are_rejected(self):
        self.edit(".github/workflows/ci.yml", f"uses: {TOOLCHAIN}", "uses: dtolnay/rust-toolchain@stable")
        self.assertReported("selects no reviewed toolchain")

    def test_floating_toolchain_input_is_rejected(self):
        self.edit(".github/workflows/ci.yml", "toolchain: 1.97.1", "toolchain: stable")
        self.assertReported("selects floating toolchain stable")

    def test_publisher_may_not_restore_caches_or_build(self):
        # The #493 regression: the publisher compiled with write permissions.
        verify = "      - name: Verify the bundle artifact identity\n"
        self.assertIn(verify, self.release_job("release"))
        self.edit(".github/workflows/release.yml", verify,
                  f"      - uses: {TOOLCHAIN}\n      - uses: {CACHE}\n"
                  "      - run: cargo build -p graphql-orm-router --release --locked\n" + verify)
        self.assertReported("release: job with write permissions uses dtolnay/rust-toolchain@")
        self.assertReported("release: job with write permissions uses Swatinem/rust-cache@")
        self.assertReported("release: job with write permissions runs cargo")

    def test_publisher_may_not_run_repository_scripts(self):
        verify = "      - name: Verify the bundle artifact identity\n"
        self.edit(".github/workflows/release.yml", verify,
                  "      - run: scripts/check-release-manifest.sh\n" + verify)
        self.assertReported("release: job with write permissions runs a repository script")

    def test_publisher_must_verify_the_bundle_digest(self):
        self.edit(".github/workflows/release.yml", "sha256sum --check --strict SHA256SUMS",
                  "sha256sum --check SHA256SUMS", count=2)
        self.assertReported("release: job with write permissions does not verify asset checksums")
        self.assertReported("release-scoped: job with write permissions does not verify asset checksums")

    def test_publisher_must_consume_a_read_only_build_output(self):
        publisher = self.release_job("release")
        self.edit(".github/workflows/release.yml", publisher,
                  publisher.replace("needs.release-bundle.outputs.", "needs.validate.outputs."))
        self.assertReported("release: job with write permissions consumes no digest from a build job")

    def test_bundle_job_may_not_hold_write_permissions(self):
        bundle = self.release_job("release-bundle")
        self.edit(".github/workflows/release.yml", bundle,
                  bundle.replace("    permissions:\n      contents: read\n",
                                 "    permissions:\n      contents: write\n", 1))
        self.assertReported("release: build job release-bundle holds write permissions")

    def test_workflow_permissions_must_be_read_only(self):
        self.edit(".github/workflows/ci.yml", "permissions:\n  contents: read\n",
                  "permissions:\n  contents: write\n")
        self.assertReported("ci.yml: workflow-level permissions must be explicit and read-only")

    def test_release_validation_must_run_schema_export(self):
        # The #494 regression: the macros tests ran only in CI.
        self.edit(".github/workflows/release.yml", "      - schema-export\n", "")
        self.assertReported("full release validation does not run scripts/check-schema-export.sh")

    def test_schema_export_script_must_run_locked_macros_tests(self):
        self.edit("scripts/check-schema-export.sh", "cargo test -p graphql-orm-macros --locked\n",
                  "cargo test -p graphql-orm-macros\n")
        self.assertReported("missing locked macros test")

    def test_ai_parity_lane_must_run_schema_module_tests(self):
        self.edit(
            "scripts/run-owned-database-lanes.sh",
            '  cargo test -p graphql-orm-ai --locked --no-default-features \\\n'
            '    --features "${backend},provider-openai" --test schema_module -- --test-threads=1\n',
            "",
        )
        self.assertReported("run_ai_parity is missing required AI parity test")

    def test_ai_parity_lanes_must_route_postgres_and_mssql_through_run_ai_parity(self):
        self.edit("scripts/run-owned-database-lanes.sh", "  run_ai_parity postgres\n", "")
        self.assertReported("run_ai_postgres must invoke run_ai_parity postgres")
        self.edit("scripts/run-owned-database-lanes.sh", "  ai-mssql) run_ai_parity mssql ;;\n", "  ai-mssql) true ;;\n")
        self.assertReported("ai-mssql lane must invoke run_ai_parity mssql")

    def test_samba_image_must_be_digest_pinned(self):
        # The #495 regression: the SMB fixture pulled a floating tag.
        path = self.root / "crates/graphql-orm-storage/tests/samba/run.sh"
        text = path.read_text()
        start = text.index("IMAGE=${SMB_TEST_IMAGE:-")
        end = text.index("}\n", start)
        path.write_text(text[:start] + "IMAGE=${SMB_TEST_IMAGE:-dperson/samba:latest" + text[end:])
        self.assertReported("default test image is not pinned by digest: dperson/samba:latest")

    def test_compose_image_ports_and_password_are_hardened(self):
        # The #500 regression: compose published fixed credentials on every interface.
        path = self.root / "compose.yaml"
        text = path.read_text()
        image = next(line for line in text.splitlines() if line.strip().startswith("image:"))
        password = next(line for line in text.splitlines() if line.strip().startswith("POSTGRES_PASSWORD:"))
        text = (text.replace(image, "    image: postgres:16-alpine")
                .replace('"127.0.0.1:55432:5432"', '"55432:5432"')
                .replace(password, "      POSTGRES_PASSWORD: postgres"))
        path.write_text(text)
        self.assertReported("image is not pinned by digest: postgres:16-alpine")
        self.assertReported("port is not bound to IPv4 loopback: 55432:5432")
        self.assertReported("POSTGRES_PASSWORD must come from a required environment variable")

    def test_job_container_images_must_be_digest_pinned(self):
        self.edit(".github/workflows/managed-smb.yml", "    runs-on: ubuntu-latest\n",
                  "    runs-on: ubuntu-latest\n    container: rust:1.97.1\n")
        self.assertReported("job container image is not pinned by digest: rust:1.97.1")


RELEASE = ".github/workflows/release.yml"
CI = ".github/workflows/ci.yml"
S3 = ".github/workflows/lane-s3-security.yml"
MSSQL = ".github/workflows/lane-sqlserver-security.yml"
AUDIT = ".github/workflows/lane-dependency-audit.yml"
POSTGRES_ACTION = ".github/actions/owned-postgres-complete/action.yml"
FULL = "    if: inputs.validation_profile == 'full'\n"
S3_CALL = "    uses: ./.github/workflows/lane-s3-security.yml\n"
S3_LANE = "  s3-security:\n"
S3_RUN = "        run: bash scripts/run-owned-s3-security-tests.sh${{ inputs.ci && ' --nextest' || '' }}\n"
S3_LINT = "      - name: Lint the supported storage target profile\n"
RELEASE_REF = "          ref: ${{ inputs.target_ref }}\n"
LANE_REF = "          ref: ${{ inputs.ref }}\n"
LANE_CHECKOUT = f"      - uses: {CHECKOUT}\n        with:\n          persist-credentials: false\n{LANE_REF}"
ROUTER_TEST = "          cargo test -p graphql-orm-router-protocol --locked\n"
NOT_YAML = "not in the reviewed YAML subset"
GUARD_CHANGED = "guard: steps differ from the reviewed release proofs, GUARD_STEPS in scripts/reviewed_release_steps.py"
PUBLISHER_CHANGED = ("release: steps differ from the reviewed bundle verification,"
                     " PUBLISHER_STEPS in scripts/reviewed_release_steps.py")
SCOPED_FINAL = "release-scoped: the tag and publish steps must equal those of release"
TLS = ".github/workflows/lane-ai-provider-tls.yml"
TLS_RUN = "        run: scripts/check-ai-provider-tls.sh all\n"
DISK_ACTION = ".github/actions/reclaim-runner-disk/action.yml"
TOOLS_ACTION = ".github/actions/ci-rust-test-tools/action.yml"
CASES = ".github/workflows/lane-orm-case-features.yml"
SQLITE = ".github/workflows/lane-orm-sqlite-features.yml"
CONTRACTS = ".github/workflows/lane-orm-backend-contracts.yml"
STANDALONE = ".github/workflows/lane-standalone-fixtures.yml"
FILTERED_TEST_MSG = "filtered or unreviewed cargo test must use scripts/run-filtered-cargo-test.sh or cargo nextest run"
CARGO_SUBCMD_MSG = "cargo command must use a reviewed subcommand"
RUNNER_MSG = "runs-on must select a reviewed GitHub-hosted runner"
BUNDLE_CHANGED = "steps differ from the reviewed bundle steps"
SCOPED_VALIDATE_CHANGED = "replay-scoped-validate: steps differ from the reviewed scoped validation"
OWNED_DB_SCRIPT = "scripts/run-owned-database-lanes.sh"
AI_LANES_SCRIPT = "scripts/check-ai-provider-lanes.sh"
SMB_VENDOR_SCRIPT = "scripts/test-smb-vendor.sh"
CI_TRIGGERS_MSG = "ci.yml must keep exact pull_request, push (main) and schedule triggers"
NOT_RUN = "full release validation does not run "
PROOF_START = '          test "$protection" = true\n'
IDENTITY = "      - name: Verify the bundle artifact identity\n"
CHECKSUMS = "      - name: Verify every bundle file against the build job's checksum digest\n"
SUMS = "          sha256sum --check --strict SHA256SUMS\n"
MATRIX = "        toolchain: ['1.97.1', '1.98.1']\n"
SKIPPED = "verification step may be skipped"
HIDDEN = "verification command may hide a failure"

# (what the change does, file, job or None, old text, new text, reported message).
# The first three groups are every mutation in the review of PR #1494.
REVIEW_CAUGHT = [
    ("unpinned action in a lane", S3, None, f"uses: {CACHE}", "uses: Swatinem/rust-cache@v2",
     "action is not pinned to a full commit SHA"),
    ("release caller gains contents: write", RELEASE, "s3-security", "contents: read", "contents: write",
     "s3-security: calling job must pass an explicit read-only token"),
    ("release caller gains id-token: write", RELEASE, "s3-security", "      contents: read\n",
     "      contents: read\n      id-token: write\n", "s3-security: calling job must pass an explicit read-only token"),
    ("caller gains secrets: inherit", RELEASE, "s3-security", S3_CALL, S3_CALL + "    secrets: inherit\n",
     "s3-security: calling job must not pass secrets"),
    ("release caller omits ref", RELEASE, "s3-security", "      ref: ${{ inputs.target_ref }}\n", "",
     "s3-security: release lane does not pass the release commit"),
    ("release caller passes main", RELEASE, "s3-security", "ref: ${{ inputs.target_ref }}", "ref: main",
     "s3-security: release lane does not pass the release commit"),
    ("lane falls back to main", S3, None, LANE_REF, "          ref: ${{ inputs.ref || 'main' }}\n",
     "s3-security: must check out the commit it is given"),
    ("job condition in a lane", S3, None, S3_LANE, S3_LANE + "    if: inputs.ci\n",
     "s3-security: shared lane job must not be conditional"),
    ("step condition in a lane", S3, None, S3_LINT, S3_LINT + "        if: inputs.ci\n", SKIPPED),
    ("continue-on-error in a lane step", S3, None, S3_LINT, S3_LINT + "        continue-on-error: true\n",
     "s3-security: must not tolerate a failed step"),
    ("call to another repository", RELEASE, "s3-security", S3_CALL,
     "    uses: example/shared/.github/workflows/lane.yml@" + "a" * 40 + " # v1\n",
     "s3-security: calls a workflow outside this repository"),
    ("nested call in a lane", S3, None, S3_LANE,
     "  nested:\n    uses: ./.github/workflows/lane-schema-export.yml\n" + S3_LANE,
     "nested: shared lane must not call another workflow"),
    ("pull_request_target on a lane", S3, None, "  workflow_call:\n", "  pull_request_target:\n  workflow_call:\n",
     "shared lane must have workflow_call as its only trigger"),
    ("lane loses its timeout", S3, None, "    timeout-minutes: 45\n", "", "s3-security: job must have a positive timeout"),
    ("floating toolchain in a lane", S3, None, f"uses: {TOOLCHAIN}", "uses: dtolnay/rust-toolchain@stable",
     "selects no reviewed toolchain"),
    ("workflow-level write permission in a lane", S3, None, "  contents: read\n", "  contents: write\n",
     "workflow-level permissions must be explicit and read-only"),
    ("validate loses schema-export", RELEASE, "validate", "      - schema-export\n", "",
     "validate: does not need validation lane schema-export"),
]
REVIEW_MISSED = [
    ("validate loses s3-security", RELEASE, "validate", "      - s3-security\n", "",
     "validate: does not need validation lane s3-security"),
    ("validate loses sqlserver-security", RELEASE, "validate", "      - sqlserver-security\n", "",
     "validate: does not need validation lane sqlserver-security"),
    ("validate loses dependency-audit", RELEASE, "validate", "      - dependency-audit\n", "",
     "validate: does not need validation lane dependency-audit"),
    ("caller loses needs: guard", RELEASE, "s3-security", "    needs: guard\n", "",
     "s3-security: release job must need guard"),
    ("validate runs always", RELEASE, "validate", FULL, "    if: always()\n",
     "validate: release job must run for exactly one validation profile"),
    ("guard loses its environment", RELEASE, "guard", "    environment: release\n", "",
     "guard: must keep the protected release environment"),
    ("caller is switched off", RELEASE, "s3-security", FULL, "    if: false\n",
     "s3-security: release job must run for exactly one validation profile"),
    ("lane checks out another repository", S3, None, LANE_REF, LANE_REF + "          repository: someone/else\n",
     "s3-security: checkout may not set repository"),
    ("lane has no checkout", S3, None, LANE_CHECKOUT, "", "s3-security: must first check out the commit it is given"),
    ("lane step ends in || true", S3, None, S3_RUN, S3_RUN.rstrip("\n") + " || true\n", HIDDEN),
    ("quoted if on a lane job", S3, None, S3_LANE, S3_LANE + '    "if": false\n', NOT_YAML),
    ("quoted secrets on a caller", RELEASE, "s3-security", S3_CALL, S3_CALL + '    "secrets": inherit\n', NOT_YAML),
    ("flow-mapping permissions on a lane job", S3, None, S3_LANE, S3_LANE + "    permissions: {contents: write}\n", NOT_YAML),
    ("environment on a lane job", S3, None, S3_LANE, S3_LANE + "    environment: release\n",
     "s3-security: shared lane job may not set environment"),
    ("secret in a lane", S3, None, S3_LINT, S3_LINT + "        env:\n          TOKEN: ${{ secrets.X }}\n",
     "shared lane may only switch literals on inputs.ci: ${{ secrets.X }}"),
    ("release ref with a suffix", RELEASE, "s3-security", "ref: ${{ inputs.target_ref }}", "ref: ${{ inputs.target_ref }}-x",
     "s3-security: release lane does not pass the release commit"),
    ("concurrency in a lane", S3, None, "\njobs:\n", "\nconcurrency:\n  group: ci\n\njobs:\n",
     "shared lane may not set concurrency"),
    ("inputs.ref in a lane command", S3, None, S3_RUN, "        run: cargo check ${{ inputs.ref }}\n",
     "shared lane may only switch literals on inputs.ci: ${{ inputs.ref }}"),
    ("ci: true from a release caller", RELEASE, "s3-security", "      ci: false\n", "      ci: true\n",
     "s3-security: release lane must select the release mode with ci: false"),
]
# The same weaknesses in another place or spelling.
VARIANTS = [
    ("concurrency on a lane job", S3, None, S3_LANE, S3_LANE + "    concurrency: ci\n",
     "s3-security: shared lane job may not set concurrency"),
    ("continue-on-error on a lane job", S3, None, S3_LANE, S3_LANE + "    continue-on-error: true\n",
     "s3-security: shared lane job may not set continue-on-error"),
    ("strategy on a caller", RELEASE, "s3-security", S3_CALL, S3_CALL + "    strategy:\n      max-parallel: 1\n",
     "s3-security: calling job may not set strategy"),
    ("lane job writes", S3, None, S3_LANE, S3_LANE + "    permissions:\n      id-token: write\n",
     "s3-security: shared lane must not hold write permissions"),
    ("lane declares secrets", S3, None, "\npermissions:\n",
     "    secrets:\n      TOKEN:\n        required: true\n\npermissions:\n", "shared lane must not declare secrets"),
    ("lane loses its ref input", AUDIT, None,
     "      ref:\n        description: Commit to check out; empty selects the calling event's commit\n"
     "        type: string\n        default: ''\n", "      ci:\n        type: boolean\n",
     "shared lane must take the inputs ref"),
    ("lane checks out late", S3, None, LANE_CHECKOUT, "      - run: cargo check\n" + LANE_CHECKOUT,
     "s3-security: must first check out the commit it is given"),
    ("ci switch hides a release failure", S3, None, "' --nextest' || ''", "' --nextest' || ' || true'", HIDDEN),
    ("ci switch hides a CI failure", S3, None, "' --nextest' || ''", "' --nextest || true' || ''", HIDDEN),
    ("lane changes the shell", S3, None, S3_LINT, S3_LINT + "        shell: bash {0}\n",
     "s3-security: verification step may not set shell"),
    ("a verification step runs always", AUDIT, None, "      - run: python3 scripts/test-dependency-audit.py\n",
     "      - if: always()\n        run: python3 scripts/test-dependency-audit.py\n", SKIPPED),
    ("a toolchain input hidden behind env", CI, "router-msrv", "        with:\n          toolchain: 1.97.1\n",
     "        env:\n          toolchain: 1.97.1\n        with:\n          toolchain: stable\n",
     "router-msrv: rust-toolchain selects floating toolchain stable"),
    ("a credential rule satisfied by a comment", CI, "router", "          persist-credentials: false\n",
     "          persist-credentials: true # persist-credentials: false\n", "checkout must disable persisted credentials"),
    ("a release matrix toolchain floats", RELEASE, "replay-scoped-positive", "['1.97.1', '1.98.1']", "['1.97.1', stable]",
     "matrix toolchain values are not numeric releases"),
    ("a new lane is not required", RELEASE, "validate", "  validate:\n",
     "  extra:\n" + FULL + "    needs: guard\n    permissions:\n      contents: read\n" + S3_CALL
     + "    with:\n      ref: ${{ inputs.target_ref }}\n      ci: false\n\n  validate:\n",
     "validate: does not need validation lane extra"),
    ("the scoped validator loses a lane", RELEASE, "replay-scoped-validate",
     "needs: [guard, replay-scoped-integrity, replay-scoped-positive]", "needs: [guard, replay-scoped-positive]",
     "replay-scoped-validate: does not need validation lane replay-scoped-integrity"),
    ("the validator is missing", RELEASE, "validate", "  validate:\n", "  validated:\n",
     "validate: release validation job is missing"),
    ("the validator reads no results", RELEASE, "validate", "${{ toJSON(needs) }}", "{}", NOT_YAML),
    ("the validator reads other results", RELEASE, "validate", "toJSON(needs)", "toJSON(needs.guard)",
     "validate: must read the result of every needed job"),
    ("the validator may fail", RELEASE, "validate", "    timeout-minutes: 10\n",
     "    timeout-minutes: 10\n    continue-on-error: true\n", "validate: must not tolerate a failed job"),
    ("the validator step may fail", RELEASE, "validate", "        env:\n", "        continue-on-error: true\n        env:\n",
     "validate: must not tolerate a failed step"),
    ("the validator step may be skipped", RELEASE, "validate", "        env:\n", "        if: false\n        env:\n",
     "validate: step may not set if"),
    ("the validator gains an environment", RELEASE, "validate", "    timeout-minutes: 10\n",
     "    timeout-minutes: 10\n    environment: release\n", "validate may not set environment"),
    ("the bundle does not wait for validation", RELEASE, "release-bundle", "      - validate\n", "",
     "release-bundle: must need validate"),
    ("the publisher does not wait for validation", RELEASE, "release", "      - validate\n", "", "release: must need validate"),
    ("guard changes environment", RELEASE, "guard", "environment: release", "environment: preview",
     "guard: must keep the protected release environment"),
    ("guard becomes conditional", RELEASE, "guard", "    environment: release\n", "    environment: release\n    if: always()\n",
     "guard may not set if"),
    ("a guard step may be skipped", RELEASE, "guard", "      - id: git-auth\n", "      - id: git-auth\n        if: false\n",
     "guard: step may not set if"),
    ("guard stops comparing HEAD with main", RELEASE, "guard",
     '          test "$(git rev-parse HEAD)" = "$(git rev-parse origin/main)"\n', "",
     GUARD_CHANGED),
    ("guard tolerates another commit", RELEASE, "guard", 'test "${GITHUB_SHA}" = "${TARGET_REF}"',
     'test "${GITHUB_SHA}" = "${TARGET_REF}" || true', GUARD_CHANGED),
    ("release gains a trigger", RELEASE, None, "on:\n  workflow_dispatch:\n", "on:\n  push:\n  workflow_dispatch:\n",
     "release must have workflow_dispatch as its only trigger"),
    ("release sets a default shell", RELEASE, None, "\njobs:\n", "\ndefaults:\n  run:\n    shell: bash {0}\n\njobs:\n",
     "release workflow may not set defaults"),
    ("inline release lane checks out main", RELEASE, "router", RELEASE_REF, "          ref: main\n",
     "router: must check out the commit it is given"),
    ("release bundle checks out another repository", RELEASE, "release-bundle", RELEASE_REF,
     RELEASE_REF + "          repository: someone/else\n", "release-bundle: checkout may not set repository"),
    ("inline release lane has no checkout", RELEASE, "ai-provider-matrix",
     f"      - uses: {CHECKOUT}\n        with:\n          persist-credentials: false\n{RELEASE_REF}", "",
     "ai-provider-matrix: must first check out the commit it is given"),
    ("inline release lane hides a failure", RELEASE, "router", ROUTER_TEST, ROUTER_TEST.rstrip("\n") + " || true\n", HIDDEN),
    ("inline release lane may be skipped", RELEASE, "router", "      - name: Verify router lanes\n",
     "      - name: Verify router lanes\n        if: false\n", SKIPPED),
    ("inline release lane gains an environment", RELEASE, "router", "    needs: guard\n",
     "    needs: guard\n    environment: release\n", "router: release lane may not set environment"),
    ("a matrix value hides a failure", RELEASE, "orm-security-portable", "authorized_page_context_binding\n",
     "authorized_page_context_binding || true\n", "orm-security-portable: matrix value is not plain text"),
    ("the shared PostgreSQL action hides a failure", POSTGRES_ACTION, None,
     "        set -euo pipefail\n", "        set -uo pipefail\n", HIDDEN),
    ("the shared PostgreSQL step may fail", POSTGRES_ACTION, None, "      shell: bash\n",
     "      shell: bash\n      continue-on-error: true\n", "local action: must not tolerate a failed step"),
    ("the PostgreSQL lane is bounded less", RELEASE, "owned-postgres-complete", "timeout-minutes: 120", "timeout-minutes: 350",
     "owned PostgreSQL caller must use the shared action"),
    ("a workflow has no jobs", ".github/workflows/fuzz.yml", None, "\njobs:\n", "\nwork:\n", "workflow has no jobs"),
]
# Every bypass in the review of PR #1502, and the same weaknesses elsewhere.
SECOND_REVIEW = [
    # Commands that bash and the checker could read differently.
    ("a comment swallows a tolerated failure", TLS, None, TLS_RUN,
     "        run: |\n          # note \\\n          scripts/check-ai-provider-tls.sh all || true\n", HIDDEN),
    ("a comment swallows an early exit", TLS, None, TLS_RUN,
     "        run: |\n          # note \\\n          exit 0\n          scripts/check-ai-provider-tls.sh all\n", HIDDEN),
    ("an inline lane uses an expression as a command", RELEASE, "router", ROUTER_TEST,
     ROUTER_TEST.rstrip("\n") + " ${{ '|| true' }}\n", "router: verification command uses an unreviewed expression"),
    # The guard.
    ("guard exits early", RELEASE, "guard", PROOF_START, "          exit 0\n" + PROOF_START, GUARD_CHANGED),
    ("guard tolerates failures", RELEASE, "guard", PROOF_START, "          set +e\n" + PROOF_START, GUARD_CHANGED),
    ("a guard proof never runs", RELEASE, "guard", PROOF_START,
     "          if false; then\n  " + PROOF_START + "          fi\n", GUARD_CHANGED),
    ("guard assumes the protection", RELEASE, "guard", PROOF_START, "          protection=true\n" + PROOF_START, GUARD_CHANGED),
    ("guard trusts the event commit", RELEASE, "guard", "          TARGET_REF: ${{ inputs.target_ref }}\n",
     "          TARGET_REF: ${{ github.sha }}\n", GUARD_CHANGED),
    ("guard accepts any release ID", RELEASE, "guard", '          [[ "${RELEASE_ID}" =~ ', '          : [[ "${RELEASE_ID}" =~ ',
     GUARD_CHANGED),
    ("guard skips the scoped approval", RELEASE, "guard",
     '              python3 scripts/check-release-approval.py "${RELEASE_APPROVAL}"\n', "", GUARD_CHANGED),
    ("guard gains a step", RELEASE, "guard", "      - id: git-auth\n", "      - run: 'true'\n      - id: git-auth\n", GUARD_CHANGED),
    ("guard has no checkout", RELEASE, "guard",
     f"      - uses: {CHECKOUT}\n        with:\n          persist-credentials: false\n{RELEASE_REF}          fetch-depth: 0\n", "",
     "guard: must first check out the commit it is given"),
    # Environment variables.
    ("BASH_ENV in a lane workflow", TLS, None, "\nenv:\n", "\nenv:\n  BASH_ENV: scripts/x.sh\n",
     "shared lane: may not set the variable BASH_ENV; reviewed names are in LANE_ENV in scripts/check-workflow-supply-chain.py"),
    ("BASH_ENV in a lane job", TLS, None, "    timeout-minutes: 45\n", "    timeout-minutes: 45\n    env:\n      BASH_ENV: scripts/x.sh\n",
     "ai-provider-tls: may not set the variable BASH_ENV"),
    ("BASH_ENV in a lane step", TLS, None, TLS_RUN, "        env:\n          BASH_ENV: scripts/x.sh\n" + TLS_RUN,
     "ai-provider-tls: may not set the variable BASH_ENV"),
    ("BASH_ENV before a lane command", TLS, None, "run: scripts/check", "run: BASH_ENV=scripts/x.sh scripts/check", HIDDEN),
    ("a test runner in a lane", TLS, None, "\nenv:\n", "\nenv:\n  CARGO_TARGET_X86_64_UNKNOWN_LINUX_GNU_RUNNER: 'true'\n",
     "may not set the variable CARGO_TARGET_X86_64_UNKNOWN_LINUX_GNU_RUNNER"),
    ("computed variables in a lane", TLS, None, TLS_RUN, "        env: computed\n" + TLS_RUN, "env must list its variables"),
    ("BASH_ENV in the release workflow", RELEASE, None, "\nenv:\n", "\nenv:\n  BASH_ENV: scripts/x.sh\n",
     "release workflow: may not set the variable BASH_ENV"),
    ("PATH in an inline release lane", RELEASE, "ai-harnesses", "    env:\n", "    env:\n      PATH: /tmp\n",
     "ai-harnesses: may not set the variable PATH"),
    ("BASH_ENV in an inline release step", RELEASE, "ai-graphql-naming", "        env:\n", "        env:\n          BASH_ENV: scripts/x.sh\n",
     "ai-graphql-naming: may not set the variable BASH_ENV"),
    ("BASH_ENV in the validator", RELEASE, "validate", "        env:\n", "        env:\n          BASH_ENV: scripts/x.sh\n",
     "validate: may not set the variable BASH_ENV; reviewed names are in RELEASE_STEP_ENV in"),
    ("BASH_ENV in the bundle job", RELEASE, "release-bundle", "        env:\n", "        env:\n          BASH_ENV: scripts/x.sh\n",
     "release-bundle: may not set the variable BASH_ENV"),
    ("BASH_ENV in a local action", POSTGRES_ACTION, None, "      env:\n", "      env:\n        BASH_ENV: scripts/x.sh\n",
     "local action: may not set the variable BASH_ENV"),
    # What the lanes without a qualified counterpart run.
    ("AI SQL Server parity runs SQLite", ".github/workflows/lane-ai-mssql-parity.yml", None, "lanes.sh ai-mssql\n", "lanes.sh ai-sqlite\n",
     "ai-mssql-parity: " + NOT_RUN + "scripts/run-owned-database-lanes.sh ai-mssql"),
    ("backend contracts lose mssql-rustls", CONTRACTS, None,
     "mssql mssql-rustls; do\n            cargo ${{", "mssql; do\n            cargo ${{", "orm-backend-contracts: " + NOT_RUN),
    ("the audit runs only its own tests", AUDIT, None, "run: python3 scripts/check-dependency-audit.py",
     "run: python3 scripts/test-dependency-audit.py", "dependency-audit: " + NOT_RUN + "python3 scripts/check-dependency-audit.py"),
    ("schema export is only named", ".github/workflows/lane-schema-export.yml", None, "run: scripts/check-schema-export.sh",
     "run: echo scripts/check-schema-export.sh", "schema-export: " + NOT_RUN + "scripts/check-schema-export.sh (LANE_COMMANDS in"),
    ("AI harnesses lose their suite", RELEASE, "ai-harnesses", "          cargo test -p graphql-orm-ai-harnesses --locked\n", "",
     "ai-harnesses: " + NOT_RUN),
    ("AI harnesses lose PascalCase", RELEASE, "ai-harnesses", "GRAPHQL_ORM_FIELD_CASE: PascalCase", "GRAPHQL_ORM_FIELD_CASE: camelCase",
     "ai-harnesses: full release validation does not test PascalCase names"),
    ("provider TLS checks one stack", TLS, None, "check-ai-provider-tls.sh all", "check-ai-provider-tls.sh ring",
     "ai-provider-tls: " + NOT_RUN),
    ("the PostgreSQL family is commented out", POSTGRES_ACTION, None, "        scripts/run-owned-database-lanes.sh postgres\n",
     "        # scripts/run-owned-database-lanes.sh postgres\n", "owned-postgres-complete: " + NOT_RUN),
    ("the legacy PostgreSQL family is gone", POSTGRES_ACTION, None, "        scripts/run-owned-database-lanes.sh postgres-legacy\n", "",
     "owned-postgres-complete: " + NOT_RUN),
    ("case features lose a target", CASES, None, " --test node_ids", "", "orm-case-features: " + NOT_RUN),
    ("case features lose snake_case", CASES, None, "      GRAPHQL_ORM_FIELD_CASE: snake_case\n", "",
     "orm-case-features: full release validation does not test snake_case names"),
    ("SQLite features lose change-journal", SQLITE, None, "sqlite,change-journal", "sqlite", "orm-sqlite-features: " + NOT_RUN),
    ("SQLite features lose PascalCase", SQLITE, None, "          GRAPHQL_ORM_ARGUMENT_CASE: PascalCase\n", "",
     "orm-sqlite-features: full release validation does not test PascalCase names"),
    ("an added lane is removed", RELEASE, "ai-provider-tls", "  ai-provider-tls:\n", "  other-lane:\n",
     "release validation lane is missing: ai-provider-tls"),
    # Local actions.
    ("a lane uses an unreviewed local action", TLS, None, TLS_RUN, "        uses: ./tools/anything\n",
     "ai-provider-tls: uses an unreviewed local action: ./tools/anything; reviewed ones are in LOCAL_ACTIONS in"),
    ("CI uses an unreviewed action directory", CI, "orm", "./.github/actions/ci-rust-test-tools", "./.github/actions/other",
     "orm: uses an unreviewed local action: ./.github/actions/other"),
    ("a local action uses an unreviewed one", POSTGRES_ACTION, None, "./.github/actions/reclaim-runner-disk", "./tools/anything",
     "uses an unreviewed local action: ./tools/anything"),
    ("the disk action changes its script", DISK_ACTION, None, "        df -h /\n", "        df -h /\n        exit 0\n",
     "setup script differs from the reviewed one"),
    ("the test tools change their script", TOOLS_ACTION, None, "nextest='cargo-nextest-0.9.152'", "nextest='cargo-nextest-0.9.1'",
     "setup script differs from the reviewed one"),
    ("the disk action may fail", DISK_ACTION, None, "    - shell: bash\n", "    - shell: bash\n      continue-on-error: true\n",
     "local action: must not tolerate a failed step"),
    ("the test tools may be skipped", TOOLS_ACTION, None, "    - shell: bash\n", "    - shell: bash\n      if: false\n", SKIPPED),
    ("a local action runs a program", DISK_ACTION, None, "  using: composite\n", "  using: node24\n", "local action must be composite"),
    ("a local action has another entry point", DISK_ACTION, None, "  using: composite\n", "  using: composite\n  main: x.js\n",
     "local action may not set main"),
    # The publisher's own steps.
    ("the publisher skips the bundle identity", RELEASE, "release", IDENTITY, IDENTITY + "        if: false\n", "release: step may not set if"),
    ("the publisher skips the checksums", RELEASE, "release", CHECKSUMS, CHECKSUMS + "        if: false\n", "release: step may not set if"),
    ("the publisher tolerates a wrong checksum", RELEASE, "release", SUMS, SUMS.rstrip("\n") + " || true\n", PUBLISHER_CHANGED),
    ("the publisher stops before the checksums", RELEASE, "release", SUMS, "          exit 0\n" + SUMS, PUBLISHER_CHANGED),
    ("the publisher expects any digest", RELEASE, "release", "EXPECTED_CHECKSUMS_SHA256: ${{ needs.release-bundle.outputs.checksums-sha256 }}",
     "EXPECTED_CHECKSUMS_SHA256: ${{ needs.release-bundle.outputs.artifact-digest }}", PUBLISHER_CHANGED),
    ("the publisher downloads another artifact", RELEASE, "release", "          merge-multiple: true\n",
     "          merge-multiple: true\n          pattern: other\n", PUBLISHER_CHANGED),
    ("the publisher changes verified files", RELEASE, "release", "      - name: Attest release assets\n",
     "      - run: touch release-dist/extra\n      - name: Attest release assets\n", PUBLISHER_CHANGED),
    ("the publisher changes attested files", RELEASE, "release", "      - name: Create annotated release tags\n",
     "      - run: touch release-dist/extra\n      - name: Create annotated release tags\n", PUBLISHER_CHANGED),
    ("the publisher changes its shell", RELEASE, "release", CHECKSUMS, CHECKSUMS + "        shell: bash {0}\n", "release: step may not set shell"),
    ("the publisher sets job variables", RELEASE, "release", "    timeout-minutes: 30\n",
     "    timeout-minutes: 30\n    env:\n      RELEASE_ID: other\n", "release: publisher may not set env"),
    ("the publisher runs something else before its steps", RELEASE, "release",
     f"      - uses: {CHECKOUT}\n        with:\n          persist-credentials: false\n{RELEASE_REF}          fetch-depth: 0\n",
     "      - run: touch extra\n", "release: must first check out the commit it is given"),
    ("the scoped publisher skips the checksums", RELEASE, "release-scoped", CHECKSUMS, CHECKSUMS + "        if: false\n",
     "release-scoped: step may not set if"),
    ("the scoped publisher tolerates a wrong checksum", RELEASE, "release-scoped", SUMS, SUMS.rstrip("\n") + " || true\n",
     "release-scoped: steps differ from the reviewed bundle verification"),
    ("a lane becomes a publisher", RELEASE, "router", "    needs: guard\n", "    needs: guard\n    permissions:\n      contents: write\n",
     "router: job with write permissions has no reviewed steps"),
    ("the bundle skips its checksums", RELEASE, "release-bundle", "      - name: Create checksums\n",
     "      - name: Create checksums\n        if: false\n", "release-bundle: step may not set if"),
    # Names that GitHub reads without regard to case.
    ("an upper-case toolchain input", CI, "router-msrv", "          toolchain: 1.97.1\n",
     "          toolchain: 1.97.1\n          Toolchain: nightly\n", "router-msrv: rust-toolchain selects floating toolchain nightly"),
    ("an upper-case toolchain action", CI, "router", f"uses: {TOOLCHAIN}", "uses: DTolnay/rust-toolchain@" + "a" * 40 + " # x",
     "router: rust-toolchain ref " + "a" * 40 + " selects no reviewed toolchain"),
    ("a nightly matrix entry", RELEASE, "replay-scoped-positive", MATRIX, MATRIX + "        include:\n          - toolchain: nightly\n",
     "matrix toolchain values are not numeric releases"),
    ("an upper-case nightly matrix entry", RELEASE, "replay-scoped-positive", MATRIX,
     MATRIX + "        include:\n          - Toolchain: nightly\n", "matrix toolchain values are not numeric releases"),
    ("a computed matrix entry", RELEASE, "replay-scoped-positive", MATRIX, MATRIX + "        include: ${{ fromJSON(vars.X) }}\n",
     "matrix toolchain values are not numeric releases"),
    ("an upper-case checkout action", CI, "router", f"uses: {CHECKOUT}\n        with:\n          persist-credentials: false\n",
     f"uses: {CHECKOUT.replace('actions/', 'Actions/')}\n", "checkout must disable persisted credentials"),
    ("an upper-case checkout input", CI, "router", "          persist-credentials: false\n",
     "          persist-credentials: false\n          Persist-Credentials: true\n",
     "router: input name must be lower-case: Persist-Credentials"),
    ("CI: true from a release caller", RELEASE, "s3-security", "      ci: false\n", "      ci: false\n      CI: true\n",
     "s3-security: input name must be lower-case: CI"),
    # The check itself.
    ("CI stops running the check", CI, "workspace-integrity", "          python3 scripts/check-workflow-supply-chain.py\n", "",
     "ci.yml: workspace-integrity: must run python3 scripts/check-workflow-supply-chain.py"),
    ("CI stops running the tests of the check", CI, "workspace-integrity", "          python3 scripts/test-workflow-supply-chain.py\n", "",
     "ci.yml: workspace-integrity: must run python3 scripts/test-workflow-supply-chain.py"),
    ("release stops running the check", RELEASE, "workspace-integrity", "          python3 scripts/check-workflow-supply-chain.py\n", "",
     "release.yml: workspace-integrity: must run python3 scripts/check-workflow-supply-chain.py"),
    ("CI tolerates a failed check", CI, "workspace-integrity", "python3 scripts/check-release-state.py\n",
     "python3 scripts/check-release-state.py || true\n", "workspace-integrity: " + HIDDEN),
    ("CI skips the check", CI, "workspace-integrity", "      - name: Check Git-only release metadata\n",
     "      - name: Check Git-only release metadata\n        if: false\n", "workspace-integrity: " + SKIPPED),
    ("CI skips the whole job", CI, "workspace-integrity", "    if: github.event_name != 'schedule'\n", "    if: false\n",
     "workspace-integrity: must run and pass for every change"),
    ("CI tolerates the whole job", CI, "workspace-integrity", "    timeout-minutes: 45\n",
     "    timeout-minutes: 45\n    continue-on-error: true\n", "workspace-integrity: must run and pass for every change"),
]
# The third review: constructs, values and steps that the rules above still let through.
THIRD_REVIEW = [
    ("an empty loop skips a lane", TLS, None, TLS_RUN,
     "        run: |\n          for x in  ; do\n          scripts/check-ai-provider-tls.sh all\n          done\n", HIDDEN),
    ("an open expansion holds a lane as text", TLS, None, TLS_RUN,
     "        run: |\n          echo ${x:-\n          scripts/check-ai-provider-tls.sh all\n          echo a}\n", HIDDEN),
    ("printf replaces PATH", TLS, None, TLS_RUN,
     "        run: |\n          printf -v PATH '%s' \"$PWD/scripts/fake:$PATH\"\n          scripts/check-ai-provider-tls.sh all\n", HIDDEN),
    ("ANSI-C quoting hides an operator", TLS, None, TLS_RUN,
     "        run: scripts/check-ai-provider-tls.sh all $'\\'' || true \\'\n", HIDDEN),
    ("a lane unsets its naming", CASES, None, "      - run: cargo ${{ inputs.ci && 'nextest run' || 'test' }} -p graphql-orm --locked "
     "--no-default-features --features sqlite --test write_assurance_contracts",
     "      - run: |\n          unset GRAPHQL_ORM_FIELD_CASE\n          cargo ${{ inputs.ci && 'nextest run' || 'test' }} -p graphql-orm --locked "
     "--no-default-features --features sqlite --test write_assurance_contracts", HIDDEN),
    ("rustdoc skips the doctests", TLS, None, "\nenv:\n", "\nenv:\n  RUSTDOCFLAGS: --no-run\n",
     "shared lane: RUSTDOCFLAGS may only deny lints: --no-run"),
    ("rustdoc skips the doctests of a release", RELEASE, None, "\nenv:\n", "\nenv:\n  RUSTDOCFLAGS: -D warnings --test-runtool true\n",
     "release workflow: RUSTDOCFLAGS may only deny lints: -D warnings --test-runtool true"),
    ("rustdoc loses its flags", TLS, None, "\nenv:\n", "\nenv:\n  RUSTDOCFLAGS:\n", "shared lane: RUSTDOCFLAGS may only deny lints"),
    ("a release caller leaves the mode open", RELEASE, "s3-security", "      ci: false\n", "",
     "s3-security: release lane must select the release mode with ci: false"),
    ("the scoped publisher pushes another ref", RELEASE, "release-scoped", "git push --atomic origin ",
     "git push --atomic origin HEAD:refs/heads/x ", SCOPED_FINAL),
    ("the scoped publisher verifies no tag", RELEASE, "release-scoped", "            --verify-tag \\\n", "", SCOPED_FINAL),
    ("the scoped publisher uploads another file", RELEASE, "release-scoped", "            target/scoped-dist/*\n",
     "            target/scoped-dist/* README.md\n", SCOPED_FINAL),
    ("the scoped publisher calls the API", RELEASE, "release-scoped", "          prerelease_flag=()\n",
     "          gh api -X DELETE repos/x\n          prerelease_flag=()\n", SCOPED_FINAL),
    ("the scoped publisher uses the other directory", RELEASE, "release-scoped", "            target/scoped-dist/*\n",
     "            release-dist/*\n", SCOPED_FINAL),
    ("the scoped tag step gains a variable", RELEASE, "release-scoped",
     "          RELEASE_ID: ${{ inputs.release_id }}\n        run: |\n          set -euo pipefail\n          git config user.name",
     "          RELEASE_ID: ${{ inputs.release_id }}\n          GH_TOKEN: ${{ github.token }}\n        run: |\n"
     "          set -euo pipefail\n          git config user.name", SCOPED_FINAL),
]
# Issue #1539: zero-test filters, bundle/scoped/runner/CI checker gaps and standalone fixtures.
ISSUE_1539 = [
    # Item 1: filtered cargo test and nextest --no-tests.
    ("CI runs a bare filtered cargo test", CI, "orm-backends",
     'cargo nextest run -p graphql-orm --locked --no-default-features --features "$backend" --test compile_ui chrono_fields_require_explicit_orm_support',
     'cargo test -p graphql-orm --locked --no-default-features --features "$backend" --test compile_ui chrono_fields_require_explicit_orm_support',
     "orm-backends: " + FILTERED_TEST_MSG),
    ("release runs a bare filtered cargo test", RELEASE, "orm-backends",
     "scripts/run-filtered-cargo-test.sh -p graphql-orm --locked --no-default-features --features postgres,change-journal --lib catalog_read_cancellation",
     "cargo test -p graphql-orm --locked --no-default-features --features postgres,change-journal --lib catalog_read_cancellation",
     "orm-backends: " + FILTERED_TEST_MSG),
    ("SQLite lane runs bare replay_positive cargo test", SQLITE, None,
     "scripts/run-filtered-cargo-test.sh -p graphql-orm --locked --no-default-features --features sqlite,owned-planning-replay --lib replay_positive",
     "cargo test -p graphql-orm --locked --no-default-features --features sqlite,owned-planning-replay --lib replay_positive",
     "orm-sqlite-features: " + FILTERED_TEST_MSG),
    ("backend contracts lane runs bare chrono cargo test", CONTRACTS, None,
     "scripts/run-filtered-cargo-test.sh -p graphql-orm --locked --no-default-features --features mssql,chrono --lib chrono",
     "cargo test -p graphql-orm --locked --no-default-features --features mssql,chrono --lib chrono",
     "orm-backend-contracts: " + FILTERED_TEST_MSG),
    ("shared lane release branch runs bare filtered cargo test", CASES, None,
     "${{ inputs.ci && 'cargo nextest run' || 'scripts/run-filtered-cargo-test.sh' }} -p graphql-orm --locked --no-default-features --features sqlite --test compile_ui record_version_ui",
     "cargo ${{ inputs.ci && 'nextest run' || 'test' }} -p graphql-orm --locked --no-default-features --features sqlite --test compile_ui record_version_ui",
     "orm-case-features: " + FILTERED_TEST_MSG),
    ("cargo test filters after --", RELEASE, "router", ROUTER_TEST,
     "          cargo test -p graphql-orm-router-protocol --locked -- protocol_test\n",
     "router: " + FILTERED_TEST_MSG),
    ("cargo test uses --skip after --", RELEASE, "router", ROUTER_TEST,
     "          cargo test -p graphql-orm-router-protocol --locked -- --skip slow\n",
     "router: " + FILTERED_TEST_MSG),
    ("cargo test with global flag before subcommand", CI, "router",
     "      - run: cargo nextest run -p graphql-orm-router-protocol --locked\n",
     "      - run: cargo --locked test -p graphql-orm-router-protocol --lib foo\n",
     "router: " + CARGO_SUBCMD_MSG),
    ("cargo t alias with filter in CI", CI, "router",
     "      - run: cargo nextest run -p graphql-orm-router-protocol --locked\n",
     "      - run: cargo t -p graphql-orm-router-protocol --lib foo\n",
     "router: " + CARGO_SUBCMD_MSG),
    ("cargo t alias with filter in a shared lane", SQLITE, None,
     "scripts/run-filtered-cargo-test.sh -p graphql-orm --locked --no-default-features --features sqlite,owned-planning-replay --lib replay_positive",
     "cargo t -p graphql-orm --locked --no-default-features --features sqlite,owned-planning-replay --lib replay_positive",
     "orm-sqlite-features: " + CARGO_SUBCMD_MSG),
    ("cargo test --timings hides a filter", SQLITE, None,
     "scripts/run-filtered-cargo-test.sh -p graphql-orm --locked --no-default-features --features sqlite,owned-planning-replay --lib replay_positive",
     "cargo test --timings replay_positive -p graphql-orm --locked --no-default-features --features sqlite,owned-planning-replay --lib",
     "orm-sqlite-features: " + FILTERED_TEST_MSG),
    ("cargo nextest r alias weakens --no-tests", CI, "orm-backends",
     "cargo nextest run -p graphql-orm --locked --no-default-features --features postgres --test compile_ui spatial_field_ui::",
     "cargo nextest r --no-tests pass -p graphql-orm --locked --no-default-features --features postgres --test compile_ui spatial_field_ui::",
     "orm-backends: cargo nextest must invoke `run` directly"),
    ("cargo nextest global flag hides --no-tests", CI, "orm-backends",
     "cargo nextest run -p graphql-orm --locked --no-default-features --features postgres --test compile_ui spatial_field_ui::",
     "cargo nextest --no-pager run --no-tests pass -p graphql-orm --locked --no-default-features --features postgres --test compile_ui spatial_field_ui::",
     "orm-backends: cargo nextest must invoke `run` directly"),
    ("time wrapper hides bare filtered cargo test", CI, "router",
     "      - run: cargo nextest run -p graphql-orm-router-protocol --locked\n",
     "      - run: time cargo test -p graphql-orm-router-protocol --lib foo\n",
     "router: " + FILTERED_TEST_MSG),
    ("timeout wrapper hides bare filtered cargo test", CI, "router",
     "      - run: cargo nextest run -p graphql-orm-router-protocol --locked\n",
     "      - run: timeout 60 cargo test -p graphql-orm-router-protocol --lib foo\n",
     "router: " + FILTERED_TEST_MSG),
    ("command wrapper hides bare filtered cargo test", CI, "router",
     "      - run: cargo nextest run -p graphql-orm-router-protocol --locked\n",
     "      - run: command cargo test -p graphql-orm-router-protocol --lib foo\n",
     "router: " + FILTERED_TEST_MSG),
    ("env -u wrapper hides bare filtered cargo test", CI, "router",
     "      - run: cargo nextest run -p graphql-orm-router-protocol --locked\n",
     "      - run: env -u FOO cargo test -p graphql-orm-router-protocol --lib foo\n",
     "router: " + FILTERED_TEST_MSG),
    ("bash -c hides bare filtered cargo test", CI, "router",
     "      - run: cargo nextest run -p graphql-orm-router-protocol --locked\n",
     '      - run: bash -c "cargo test -p graphql-orm-router-protocol --lib foo"\n',
     "router: workflow step may not run an indirect shell command"),
    ("echo to GITHUB_ENV sets NEXTEST_NO_TESTS", CI, "router",
     "      - run: cargo nextest run -p graphql-orm-router-protocol --locked\n",
     '      - run: echo NEXTEST_NO_TESTS=pass >> "$GITHUB_ENV"\n',
     "router: workflow step may not write GITHUB_ENV"),
    ("declare -x sets NEXTEST_NO_TESTS", CI, "router",
     "      - run: cargo nextest run -p graphql-orm-router-protocol --locked\n",
     "      - run: declare -x NEXTEST_NO_TESTS=pass\n",
     "router: may not set the variable NEXTEST_NO_TESTS"),
    ("quoted <<EOF does not skip following cargo test", CI, "router",
     "      - run: cargo nextest run -p graphql-orm-router-protocol --locked\n",
     '      - run: |\n          echo "<<EOF"\n          cargo test -p graphql-orm-router-protocol --lib foo\n',
     "router: " + FILTERED_TEST_MSG),
    ("CI --ignored run reverts to bare cargo test", CI, "orm-backends",
     "scripts/run-filtered-cargo-test.sh --manifest-path crates/graphql-orm/tests/fixtures/repository-aggregate-consumer/Cargo.toml --target-dir target/fixtures --locked --no-default-features --features postgres --test runtime_strings -- --ignored --test-threads=1",
     "cargo test --manifest-path crates/graphql-orm/tests/fixtures/repository-aggregate-consumer/Cargo.toml --target-dir target/fixtures --locked --no-default-features --features postgres --test runtime_strings -- --ignored --test-threads=1",
     "orm-backends: " + FILTERED_TEST_MSG),
    ("release --ignored run reverts to bare cargo test", RELEASE, "orm-backends",
     "scripts/run-filtered-cargo-test.sh -p graphql-orm --no-default-features --features postgres --test grouped_aggregates_postgres",
     "cargo test -p graphql-orm --no-default-features --features postgres --test grouped_aggregates_postgres",
     "orm-backends: " + FILTERED_TEST_MSG),
    ("sqlserver-security release --ignored run reverts to bare cargo test", MSSQL, None,
     "${{ inputs.ci && 'cargo nextest run --profile ci-mssql' || 'scripts/run-filtered-cargo-test.sh' }}",
     "cargo ${{ inputs.ci && 'nextest run --profile ci-mssql' || 'test' }}",
     "sqlserver-security: " + FILTERED_TEST_MSG),
    ("owned database script reverts filtered test to bare cargo test", OWNED_DB_SCRIPT, None,
     "  scripts/run-filtered-cargo-test.sh -p graphql-orm --locked --no-default-features --features postgres,change-journal \\\n"
     "    --lib catalog_read_cancellation",
     "  cargo test -p graphql-orm --locked --no-default-features --features postgres,change-journal \\\n"
     "    --lib catalog_read_cancellation",
     OWNED_DB_SCRIPT + ": " + FILTERED_TEST_MSG),
    ("owned database script reverts --ignored test to bare cargo test", OWNED_DB_SCRIPT, None,
     "  scripts/run-filtered-cargo-test.sh -p graphql-orm --locked --no-default-features --features postgres \\\n"
     "    --test static_related_filter -- --ignored --test-threads=1",
     "  cargo test -p graphql-orm --locked --no-default-features --features postgres \\\n"
     "    --test static_related_filter -- --ignored --test-threads=1",
     OWNED_DB_SCRIPT + ": " + FILTERED_TEST_MSG),
    ("AI provider script reverts filtered test to bare cargo test", AI_LANES_SCRIPT, None,
     '        scripts/run-filtered-cargo-test.sh -p graphql-orm-ai --no-default-features --features "${features}" --locked --lib "${filter}"',
     '        cargo test -p graphql-orm-ai --no-default-features --features "${features}" --locked --lib "${filter}"',
     AI_LANES_SCRIPT + ": " + FILTERED_TEST_MSG),
    ("self-checking security script drops nonzero pass assertion", "scripts/run-security-test-targets.sh", None,
     "^test result: ok\\. [1-9][0-9]* passed;",
     "^test result: ok\\.",
     "self-checking test runner is missing required check"),
    ("self-checking S3 script drops --no-tests fail", "scripts/run-owned-s3-security-tests.sh", None,
     "--no-tests fail",
     "--no-tests pass",
     "self-checking test runner is missing required check"),
    ("nextest weakens --no-tests to pass", CI, "orm-backends",
     "cargo nextest run -p graphql-orm --locked --no-default-features --features postgres --test compile_ui spatial_field_ui::",
     "cargo nextest run --no-tests pass -p graphql-orm --locked --no-default-features --features postgres --test compile_ui spatial_field_ui::",
     "orm-backends: cargo nextest run must not weaken --no-tests"),
    ("nextest weakens --no-tests=warn", CI, "orm-backends",
     "cargo nextest run -p graphql-orm --locked --no-default-features --features postgres --test compile_ui spatial_field_ui::",
     "cargo nextest run --no-tests=warn -p graphql-orm --locked --no-default-features --features postgres --test compile_ui spatial_field_ui::",
     "orm-backends: cargo nextest run must not weaken --no-tests"),
    ("CI sets NEXTEST_NO_TESTS in workflow env", CI, None, "\nenv:\n", "\nenv:\n  NEXTEST_NO_TESTS: pass\n",
     "CI workflow: may not set the variable NEXTEST_NO_TESTS; reviewed names are in CI_ENV"),
    ("CI sets NEXTEST_NO_TESTS inline", CI, "orm-backends",
     "cargo nextest run -p graphql-orm --locked --no-default-features --features postgres --test compile_ui spatial_field_ui::",
     "NEXTEST_NO_TESTS=pass cargo nextest run -p graphql-orm --locked --no-default-features --features postgres --test compile_ui spatial_field_ui::",
     "orm-backends: may not set the variable NEXTEST_NO_TESTS"),
    # Minor 4: newly pinned filtered lane command cannot be replaced.
    ("SQLite lane replaces spatial_field_ui with cargo --version", SQLITE, None,
     "${{ inputs.ci && 'cargo nextest run' || 'scripts/run-filtered-cargo-test.sh' }} -p graphql-orm --locked --features sqlite,spatial --test compile_ui spatial_field_ui::",
     "cargo --version",
     "orm-sqlite-features: " + NOT_RUN + "scripts/run-filtered-cargo-test.sh -p graphql-orm --locked --features sqlite,spatial --test compile_ui spatial_field_ui::"),
    # Item 2a: bundle jobs step lists and job keys.
    ("release-bundle sets container", RELEASE, "release-bundle", "    runs-on: ubuntu-latest\n",
     "    runs-on: ubuntu-latest\n    container: rust@sha256:" + "a" * 64 + "\n",
     "release-bundle: bundle may not set container"),
    ("release-bundle sets defaults", RELEASE, "release-bundle", "    runs-on: ubuntu-latest\n",
     "    runs-on: ubuntu-latest\n    defaults:\n      run:\n        shell: bash {0}\n",
     "release-bundle: bundle may not set defaults"),
    ("release-scoped-bundle sets container", RELEASE, "release-scoped-bundle", "    runs-on: ubuntu-latest\n",
     "    runs-on: ubuntu-latest\n    container: rust@sha256:" + "a" * 64 + "\n",
     "release-scoped-bundle: bundle may not set container"),
    ("release-scoped-bundle sets defaults", RELEASE, "release-scoped-bundle", "    runs-on: ubuntu-latest\n",
     "    runs-on: ubuntu-latest\n    defaults:\n      run:\n        shell: bash {0}\n",
     "release-scoped-bundle: bundle may not set defaults"),
    ("release-bundle restores a cache", RELEASE, "release-bundle", "      - name: Create checksums\n",
     f"      - uses: {CACHE}\n      - name: Create checksums\n",
     "release-bundle: " + BUNDLE_CHANGED),
    ("release-bundle alters Create checksums", RELEASE, "release-bundle", "          sha256sum -- * > SHA256SUMS\n",
     "          touch SHA256SUMS\n", "release-bundle: " + BUNDLE_CHANGED),
    ("release-bundle alters outputs", RELEASE, "release-bundle",
     "      checksums-sha256: ${{ steps.checksums.outputs.sha256 }}\n",
     "      checksums-sha256: fixed\n",
     "release-bundle: bundle outputs differ"),
    ("release-bundle alters fetch-depth", RELEASE, "release-bundle",
     "          fetch-depth: 0\n",
     "          fetch-depth: 1\n",
     "release-bundle: bundle checkout must set fetch-depth: 0"),
    ("release-bundle widens read permissions", RELEASE, "release-bundle",
     "    permissions:\n      contents: read\n",
     "    permissions:\n      contents: read\n      actions: read\n",
     "release-bundle: bundle job permissions must be contents: read only"),
    ("release-scoped-bundle alters evidence step", RELEASE, "release-scoped-bundle",
     "          python3 scripts/replay_release.py bundle",
     "          echo scripts/replay_release.py bundle",
     "release-scoped-bundle: " + BUNDLE_CHANGED),
    ("release concurrency allows cancel-in-progress", RELEASE, None,
     "  cancel-in-progress: false\n",
     "  cancel-in-progress: true\n",
     "release concurrency must set cancel-in-progress: false"),
    # Item 2b: replay-scoped-integrity commands and replay-scoped-validate script.
    ("replay-scoped-integrity drops its command", RELEASE, "replay-scoped-integrity",
     "        run: python3 scripts/run-replay-release-positive.py metadata --output target/release-evidence/replay-scoped-integrity\n",
     "        run: echo ok\n",
     "replay-scoped-integrity: scoped release validation does not run"),
    ("replay-scoped-positive drops its command", RELEASE, "replay-scoped-positive",
     '        run: python3 scripts/run-replay-release-positive.py "${REPLAY_TOOLCHAIN}" --output "target/release-evidence/replay-scoped-${REPLAY_TOOLCHAIN}"\n',
     "        run: echo ok\n",
     "replay-scoped-positive: scoped release validation does not run"),
    ("replay-scoped-validate weakens result check", RELEASE, "replay-scoped-validate",
     "any(lane['result'] != 'success' for lane in lanes.values())",
     "any(lane['result'] == 'failure' for lane in lanes.values())",
     SCOPED_VALIDATE_CHANGED),
    ("replay-scoped-validate drops a required gate from expected", RELEASE, "replay-scoped-validate",
     "expected = {'guard', 'replay-scoped-integrity', 'replay-scoped-positive'}",
     "expected = {'guard', 'replay-scoped-positive'}",
     SCOPED_VALIDATE_CHANGED),
    ("replay-scoped-validate alters bundle check", RELEASE, "replay-scoped-validate",
     "python3 scripts/replay_release.py bundle",
     "echo scripts/replay_release.py bundle",
     SCOPED_VALIDATE_CHANGED),
    # Item 2c: reject self-hosted runs-on labels.
    ("CI job uses self-hosted runner", CI, "router", "    runs-on: ubuntu-latest\n", "    runs-on: self-hosted\n",
     "router: " + RUNNER_MSG),
    ("CI job uses self-hosted runner list", CI, "router", "    runs-on: ubuntu-latest\n",
     "    runs-on: [self-hosted, linux]\n", "router: " + RUNNER_MSG),
    ("release job uses self-hosted runner", RELEASE, "router", "    runs-on: ubuntu-latest\n",
     "    runs-on: self-hosted\n", "router: " + RUNNER_MSG),
    ("shared lane uses custom runner label", S3, None, "    runs-on: ubuntu-latest\n",
     "    runs-on: custom-runner\n", "s3-security: " + RUNNER_MSG),
    ("workflow job uses runner group mapping", ".github/workflows/fuzz.yml", "bearer-fuzz",
     "    runs-on: ubuntu-latest\n", "    runs-on:\n      group: self-hosted-pool\n",
     "bearer-fuzz: " + RUNNER_MSG),
    # Item 2d & Minor 3 / Nits: ci.yml env allowlist, defaults, workspace-integrity keys, and exact triggers.
    ("CI sets BASH_ENV at workflow level", CI, None, "\nenv:\n", "\nenv:\n  BASH_ENV: scripts/x.sh\n",
     "CI workflow: may not set the variable BASH_ENV; reviewed names are in CI_ENV"),
    ("CI sets SHELLOPTS at workflow level", CI, None, "\nenv:\n", "\nenv:\n  SHELLOPTS: noexec\n",
     "CI workflow: may not set the variable SHELLOPTS; reviewed names are in CI_ENV"),
    ("CI sets PYTHONPATH at workflow level", CI, None, "\nenv:\n", "\nenv:\n  PYTHONPATH: /tmp\n",
     "CI workflow: may not set the variable PYTHONPATH; reviewed names are in CI_ENV"),
    ("CI sets BASH_ENV at job level", CI, "orm", "    timeout-minutes: 70\n",
     "    timeout-minutes: 70\n    env:\n      BASH_ENV: scripts/x.sh\n",
     "orm: may not set the variable BASH_ENV; reviewed names are in CI_ENV"),
    ("CI sets PATH at job level", CI, "orm", "    timeout-minutes: 70\n",
     "    timeout-minutes: 70\n    env:\n      PATH: /tmp\n",
     "orm: may not set the variable PATH; reviewed names are in CI_ENV"),
    ("CI sets BASH_ENV at step level", CI, "router",
     "      - run: cargo nextest run -p graphql-orm-router-protocol --locked\n",
     "      - run: cargo nextest run -p graphql-orm-router-protocol --locked\n        env:\n          BASH_ENV: scripts/x.sh\n",
     "router: may not set the variable BASH_ENV; reviewed names are in CI_ENV"),
    ("CI sets LD_PRELOAD at step level", CI, "router",
     "      - run: cargo nextest run -p graphql-orm-router-protocol --locked\n",
     "      - run: cargo nextest run -p graphql-orm-router-protocol --locked\n        env:\n          LD_PRELOAD: /tmp/x.so\n",
     "router: may not set the variable LD_PRELOAD; reviewed names are in CI_ENV"),
    ("CI sets BASH_ENV inline", CI, "router",
     "      - run: cargo nextest run -p graphql-orm-router-protocol --locked\n",
     "      - run: BASH_ENV=scripts/x.sh cargo nextest run -p graphql-orm-router-protocol --locked\n",
     "router: may not set the variable BASH_ENV"),
    ("CI sets SHELLOPTS inline", CI, "router",
     "      - run: cargo nextest run -p graphql-orm-router-protocol --locked\n",
     "      - run: SHELLOPTS=noexec cargo nextest run -p graphql-orm-router-protocol --locked\n",
     "router: may not set the variable SHELLOPTS"),
    ("CI sets workflow-level defaults", CI, None, "\njobs:\n",
     "\ndefaults:\n  run:\n    shell: bash {0}\n\njobs:\n",
     "CI workflow may not set defaults"),
    ("CI sets job-level defaults", CI, "workspace-integrity", "    timeout-minutes: 45\n",
     "    timeout-minutes: 45\n    defaults:\n      run:\n        shell: bash {0}\n",
     "workspace-integrity: job may not set defaults"),
    ("CI workspace-integrity sets container", CI, "workspace-integrity", "    timeout-minutes: 45\n",
     "    timeout-minutes: 45\n    container: rust@sha256:" + "a" * 64 + "\n",
     "workspace-integrity may not set container"),
    ("CI workspace-integrity sets needs", CI, "workspace-integrity", "    timeout-minutes: 45\n",
     "    timeout-minutes: 45\n    needs: owned-postgres-complete\n",
     "workspace-integrity may not set needs"),
    ("CI removes pull_request trigger", CI, None, "  pull_request:\n", "", CI_TRIGGERS_MSG),
    ("CI narrows pull_request trigger with paths", CI, None, "  pull_request:\n",
     "  pull_request:\n    paths:\n      - README.md\n", CI_TRIGGERS_MSG),
    ("CI adds pull_request_target trigger", CI, None, "  pull_request:\n",
     "  pull_request:\n  pull_request_target:\n", CI_TRIGGERS_MSG),
    ("CI drops push trigger", CI, None, "  push:\n    branches:\n      - main\n", "", CI_TRIGGERS_MSG),
    # Item 3: standalone-fixtures shared lane commands.
    ("standalone-fixtures drops backup adapter check", STANDALONE, None,
     "        run: bash scripts/check-backup-backend-fixture.sh\n",
     "        run: echo ok\n",
     "standalone-fixtures: " + NOT_RUN + "bash scripts/check-backup-backend-fixture.sh"),
    ("standalone-fixtures drops AI backup preflight test", STANDALONE, None,
     "          cargo test --manifest-path crates/graphql-orm/tests/fixtures/ai-backup-preflight/Cargo.toml --target-dir target/fixtures --locked\n",
     "",
     "standalone-fixtures: " + NOT_RUN + "cargo test --manifest-path crates/graphql-orm/tests/fixtures/ai-backup-preflight/Cargo.toml"),
    ("standalone-fixtures drops skill examples", STANDALONE, None,
     "        run: cargo test --manifest-path skills/verify/Cargo.toml --target-dir target/fixtures --locked\n",
     "        run: echo ok\n",
     "standalone-fixtures: " + NOT_RUN + "cargo test --manifest-path skills/verify/Cargo.toml"),
]

ISSUE_1539_FOLLOWUPS = [
    # Minor 1: nextest weakening options and unknown option error names the list to edit.
    ("nextest uses --no-run", CI, "orm-backends",
     "cargo nextest run -p graphql-orm --locked --no-default-features --features postgres --test compile_ui spatial_field_ui::",
     "cargo nextest run --no-run -p graphql-orm --locked --no-default-features --features postgres --test compile_ui spatial_field_ui::",
     "orm-backends: cargo nextest run must not use weakening option --no-run"),
    ("nextest uses --config-file", CI, "orm-backends",
     "cargo nextest run -p graphql-orm --locked --no-default-features --features postgres --test compile_ui spatial_field_ui::",
     "cargo nextest run --config-file evil.toml -p graphql-orm --locked --no-default-features --features postgres --test compile_ui spatial_field_ui::",
     "orm-backends: cargo nextest run must not use weakening option --config-file"),
    ("nextest uses --tool-config-file=", CI, "orm-backends",
     "cargo nextest run -p graphql-orm --locked --no-default-features --features postgres --test compile_ui spatial_field_ui::",
     "cargo nextest run --tool-config-file=evil.toml -p graphql-orm --locked --no-default-features --features postgres --test compile_ui spatial_field_ui::",
     "orm-backends: cargo nextest run must not use weakening option --tool-config-file"),
    ("nextest uses -- --list", CI, "orm-backends",
     "cargo nextest run -p graphql-orm --locked --no-default-features --features postgres --test compile_ui spatial_field_ui::",
     "cargo nextest run -p graphql-orm --locked --no-default-features --features postgres --test compile_ui spatial_field_ui:: -- --list",
     "orm-backends: cargo nextest run must not use weakening test option --list"),
    ("nextest unknown option names NEXTEST_ALLOWED_FLAGS", CI, "orm-backends",
     "cargo nextest run -p graphql-orm --locked --no-default-features --features postgres --test compile_ui spatial_field_ui::",
     "cargo nextest run --unreviewed-flag -p graphql-orm --locked --no-default-features --features postgres --test compile_ui spatial_field_ui::",
     "NEXTEST_ALLOWED_FLAGS / NEXTEST_ALLOWED_VALUE_OPTS in scripts/check-workflow-supply-chain.py"),
    ("nextest unknown after-dd option names NEXTEST_AFTER_DD_FLAGS", CI, "orm-backends",
     "cargo nextest run -p graphql-orm --locked --no-default-features --features postgres --test compile_ui spatial_field_ui::",
     "cargo nextest run -p graphql-orm --locked --no-default-features --features postgres --test compile_ui spatial_field_ui:: -- --unreviewed-opt",
     "NEXTEST_AFTER_DD_FLAGS / NEXTEST_AFTER_DD_VALUE_OPTS in scripts/check-workflow-supply-chain.py"),
    # Minor 2: cargo test inside quoted $(...) and backticks in ci.yml and called scripts, plus bash -ec and arithmetic <<.
    ("CI quoted $(cargo test --lib foo) is caught", CI, "router",
     "      - run: cargo nextest run -p graphql-orm-router-protocol --locked\n",
     '      - run: out="$(cargo test -p graphql-orm-router-protocol --lib foo)"\n',
     "router: " + FILTERED_TEST_MSG),
    ("CI backtick cargo test is caught", CI, "router",
     "      - run: cargo nextest run -p graphql-orm-router-protocol --locked\n",
     '      - run: out="`cargo test -p graphql-orm-router-protocol --lib foo`"\n',
     "router: " + FILTERED_TEST_MSG),
    ("CI bash -ec hides bare filtered cargo test", CI, "router",
     "      - run: cargo nextest run -p graphql-orm-router-protocol --locked\n",
     '      - run: bash -ec "cargo test -p graphql-orm-router-protocol --lib foo"\n',
     "router: workflow step may not run an indirect shell command"),
    ("CI arithmetic shift $((1<<2)) does not hide following cargo test", CI, "router",
     "      - run: cargo nextest run -p graphql-orm-router-protocol --locked\n",
     '      - run: |\n          echo $((1<<2))\n          cargo test -p graphql-orm-router-protocol --lib foo\n',
     "router: " + FILTERED_TEST_MSG),
    ("CI path-qualified cargo test is caught", CI, "router",
     "      - run: cargo nextest run -p graphql-orm-router-protocol --locked\n",
     "      - run: ~/.cargo/bin/cargo test -p graphql-orm-router-protocol --lib foo\n",
     "router: " + FILTERED_TEST_MSG),
    ("called script quoted $(cargo test --lib foo) is caught", OWNED_DB_SCRIPT, None,
     "  cargo test -p graphql-orm --locked --no-default-features --features sqlite --test dependent_delete_repro",
     '  out="$(cargo test -p graphql-orm --locked --no-default-features --features sqlite --lib foo)"',
     OWNED_DB_SCRIPT + ": " + FILTERED_TEST_MSG),
    ("called script backtick cargo test is caught", OWNED_DB_SCRIPT, None,
     "  cargo test -p graphql-orm --locked --no-default-features --features sqlite --test dependent_delete_repro",
     '  out="`cargo test -p graphql-orm --locked --no-default-features --features sqlite --lib foo`"',
     OWNED_DB_SCRIPT + ": " + FILTERED_TEST_MSG),
    # Minor 3: run_tests in check-ai-provider-lanes.sh and test-smb-vendor.sh cannot forward unchecked filters.
    ("SMB vendor script reverts to bare cargo test passthrough", SMB_VENDOR_SCRIPT, None,
     '"${repository_root}/scripts/run-filtered-cargo-test.sh" \\',
     'cargo test \\',
     SMB_VENDOR_SCRIPT + ": " + FILTERED_TEST_MSG),
    ("AI provider script passes filter to run_tests", AI_LANES_SCRIPT, None,
     '        run_tests "${features}"\n',
     '        run_tests "${features}" some_filter\n',
     AI_LANES_SCRIPT + ": run_tests may only receive reviewed format options"),
    # Minor 4: called-script shell-construct and variable rules, plus pinned self-checking scripts.
    ("called script uses eval", OWNED_DB_SCRIPT, None,
     "  cargo test -p graphql-orm --locked --no-default-features --features sqlite --test dependent_delete_repro",
     '  eval "cargo test -p graphql-orm --lib foo"',
     OWNED_DB_SCRIPT + ": script may not run an indirect shell command"),
    ("called script uses bash -c", OWNED_DB_SCRIPT, None,
     "  cargo test -p graphql-orm --locked --no-default-features --features sqlite --test dependent_delete_repro",
     '  bash -c "cargo test -p graphql-orm --lib foo"',
     OWNED_DB_SCRIPT + ": script may not run an indirect shell command"),
    ("called script uses bash -ec", OWNED_DB_SCRIPT, None,
     "  cargo test -p graphql-orm --locked --no-default-features --features sqlite --test dependent_delete_repro",
     '  bash -ec "cargo test -p graphql-orm --lib foo"',
     OWNED_DB_SCRIPT + ": script may not run an indirect shell command"),
    ("called script sets NEXTEST_NO_TESTS inline", OWNED_DB_SCRIPT, None,
     "  cargo test -p graphql-orm --locked --no-default-features --features sqlite --test dependent_delete_repro",
     "  NEXTEST_NO_TESTS=pass cargo nextest run -p graphql-orm --locked --no-default-features --features sqlite foo",
     OWNED_DB_SCRIPT + ": script may not set the variable NEXTEST_NO_TESTS"),
    ("called script exports BASH_ENV", OWNED_DB_SCRIPT, None,
     "  cargo test -p graphql-orm --locked --no-default-features --features sqlite --test dependent_delete_repro",
     "  export BASH_ENV=scripts/x.sh",
     OWNED_DB_SCRIPT + ": script may not set the variable BASH_ENV"),
    ("called script sets unreviewed CARGO_TARGET runner", OWNED_DB_SCRIPT, None,
     "  cargo test -p graphql-orm --locked --no-default-features --features sqlite --test dependent_delete_repro",
     "  CARGO_TARGET_X86_64_UNKNOWN_LINUX_GNU_RUNNER=true cargo test -p graphql-orm --locked --no-default-features --features sqlite --test dependent_delete_repro",
     OWNED_DB_SCRIPT + ": script may not set the variable CARGO_TARGET_X86_64_UNKNOWN_LINUX_GNU_RUNNER"),
    ("called script sets RUSTFLAGS outside fuzz script", OWNED_DB_SCRIPT, None,
     "  cargo test -p graphql-orm --locked --no-default-features --features sqlite --test dependent_delete_repro",
     "  RUSTFLAGS=--cfg=skip cargo test -p graphql-orm --locked --no-default-features --features sqlite --test dependent_delete_repro",
     OWNED_DB_SCRIPT + ": script may not set the variable RUSTFLAGS"),
    ("called script writes GITHUB_ENV", OWNED_DB_SCRIPT, None,
     "  cargo test -p graphql-orm --locked --no-default-features --features sqlite --test dependent_delete_repro",
     '  echo NEXTEST_NO_TESTS=pass >> "$GITHUB_ENV"',
     OWNED_DB_SCRIPT + ": script may not write GITHUB_ENV"),
    ("called script suppresses wrapper failure with || true", OWNED_DB_SCRIPT, None,
     "  scripts/run-filtered-cargo-test.sh -p graphql-orm --locked --no-default-features --features sqlite --test compile_ui dependent_delete_ui::",
     "  scripts/run-filtered-cargo-test.sh -p graphql-orm --locked --no-default-features --features sqlite --test compile_ui dependent_delete_ui:: || true",
     OWNED_DB_SCRIPT + ": script may not suppress test command failure"),
    ("called script removes set -euo pipefail", OWNED_DB_SCRIPT, None,
     "set -euo pipefail\n",
     "\n",
     OWNED_DB_SCRIPT + ": script must enable set -euo pipefail"),
    ("called script disables errexit with set +e", OWNED_DB_SCRIPT, None,
     "  cargo test -p graphql-orm --locked --no-default-features --features sqlite --test dependent_delete_repro",
     "  set +e\n  cargo test -p graphql-orm --locked --no-default-features --features sqlite --test dependent_delete_repro",
     OWNED_DB_SCRIPT + ": script may not disable errexit or pipefail"),
    ("called script sets unsafe RUSTDOCFLAGS", AI_LANES_SCRIPT, None,
     '      RUSTDOCFLAGS="-D warnings -D missing_docs" \\',
     '      RUSTDOCFLAGS="--no-run" \\',
     AI_LANES_SCRIPT + ": RUSTDOCFLAGS may only deny lints"),
    ("self-checking security script alters exit !found to exit 0", "scripts/run-security-test-targets.sh", None,
     "END { exit !found }",
     "END { exit 0 }",
     "differs from the reviewed one"),
    ("self-checking S3 script adds bare filtered cargo test", "scripts/run-owned-s3-security-tests.sh", None,
     "run_owned_test s3_multipart::owned_s3_passes_the_multipart_conformance_suite --ignored",
     "run_owned_test s3_multipart::owned_s3_passes_the_multipart_conformance_suite --ignored\ncargo test nothing_matches",
     "differs from the reviewed one"),
]

REVIEW_1560_FOLLOWUPS = [
    # Finding 1a: --partition is rejected as a weakening nextest option.
    ("CI nextest uses --partition", CI, "orm-backends",
     "cargo nextest run -p graphql-orm --locked --no-default-features --features postgres --test compile_ui spatial_field_ui::",
     "cargo nextest run --partition count:1/50 -p graphql-orm --locked --no-default-features --features postgres --test compile_ui spatial_field_ui::",
     "orm-backends: cargo nextest run must not use weakening option --partition"),
    ("called script nextest uses --partition=", OWNED_DB_SCRIPT, None,
     "  cargo test -p graphql-orm --locked --no-default-features --features sqlite --test dependent_delete_repro",
     "  cargo nextest run --partition=count:1/50 -p graphql-orm --locked --no-default-features --features sqlite --test dependent_delete_repro",
     OWNED_DB_SCRIPT + ": cargo nextest run must not use weakening option --partition"),
    # Finding 1b: $(command -v cargo) and dynamic/aliased cargo invocations are caught.
    ("CI $(command -v cargo) test is caught", CI, "router",
     "      - run: cargo nextest run -p graphql-orm-router-protocol --locked\n",
     "      - run: $(command -v cargo) test -p graphql-orm-router-protocol --lib foo\n",
     "router: test runner binary must be a literal"),
    ("CI quoted $(command -v cargo) test is caught", CI, "router",
     "      - run: cargo nextest run -p graphql-orm-router-protocol --locked\n",
     '      - run: |\n          "$(command -v cargo)" test -p graphql-orm-router-protocol --lib foo\n',
     "router: test runner binary must be a literal"),
    ("CI $(command -v cargo) nextest run --no-run is caught", CI, "router",
     "      - run: cargo nextest run -p graphql-orm-router-protocol --locked\n",
     "      - run: $(command -v cargo) nextest run --no-run -p graphql-orm-router-protocol\n",
     "router: test runner binary must be a literal"),
    ("called script $(command -v cargo) test is caught", OWNED_DB_SCRIPT, None,
     "  cargo test -p graphql-orm --locked --no-default-features --features sqlite --test dependent_delete_repro",
     "  $(command -v cargo) test -p graphql-orm --locked --no-default-features --features sqlite --lib foo",
     OWNED_DB_SCRIPT + ": test runner binary must be a literal"),
    ("CI variable cargo binary $c test is caught", CI, "router",
     "      - run: cargo nextest run -p graphql-orm-router-protocol --locked\n",
     "      - run: |\n          c=cargo\n          $c test -p graphql-orm-router-protocol --lib foo\n",
     "router: test runner binary must be a literal"),
    ("CI ${CARGO:-cargo} test is caught", CI, "router",
     "      - run: cargo nextest run -p graphql-orm-router-protocol --locked\n",
     '      - run: |\n          "${CARGO:-cargo}" test -p graphql-orm-router-protocol --lib foo\n',
     "router: test runner binary must be a literal"),
    ("CI direct cargo-nextest binary weakens --no-tests", CI, "router",
     "      - run: cargo nextest run -p graphql-orm-router-protocol --locked\n",
     "      - run: cargo-nextest nextest run --no-tests=pass -p graphql-orm-router-protocol\n",
     "router: cargo nextest run must not weaken --no-tests"),
    # Finding 2: failure suppression around test wrappers and shell constructs in called scripts.
    ("AI lanes run_tests || true is caught", AI_LANES_SCRIPT, None,
     '        run_tests "${features}"\n',
     '        run_tests "${features}" || true\n',
     AI_LANES_SCRIPT + ": script may not suppress test command failure (let set -e stop the script"),
    ("AI lanes ! run_tests is caught", AI_LANES_SCRIPT, None,
     '        run_tests "${features}"\n',
     '        ! run_tests "${features}"\n',
     AI_LANES_SCRIPT + ": script may not suppress test command failure"),
    ("AI lanes if ! run_tests is caught", AI_LANES_SCRIPT, None,
     '        run_tests "${features}"\n',
     '        if ! run_tests "${features}"; then echo failed; fi\n',
     AI_LANES_SCRIPT + ": script may not suppress test command failure"),
    ("AI lanes run_lib_filtered_tests || true is caught", AI_LANES_SCRIPT, None,
     '        run_lib_filtered_tests "${media_features}" tool_media\n',
     '        run_lib_filtered_tests "${media_features}" tool_media || true\n',
     AI_LANES_SCRIPT + ": script may not suppress test command failure"),
    ("owned DB run_dependent_deletes || true is caught", OWNED_DB_SCRIPT, None,
     "  dependent-deletes) run_dependent_deletes ;;",
     "  dependent-deletes) run_dependent_deletes || true ;;",
     OWNED_DB_SCRIPT + ": script may not suppress test command failure"),
    ("owned DB run_sqlite || : is caught", OWNED_DB_SCRIPT, None,
     "  sqlite) run_sqlite ;;",
     "  sqlite) run_sqlite || : ;;",
     OWNED_DB_SCRIPT + ": script may not suppress test command failure"),
    ("owned DB if run_sqlite is caught", OWNED_DB_SCRIPT, None,
     "  sqlite) run_sqlite ;;",
     "  sqlite) if run_sqlite; then :; fi ;;",
     OWNED_DB_SCRIPT + ": script may not suppress test command failure"),
    ("owned DB if cargo test is caught", OWNED_DB_SCRIPT, None,
     "  cargo test -p graphql-orm --locked --no-default-features --features sqlite --test dependent_delete_repro",
     "  if cargo test -p graphql-orm --locked --no-default-features --features sqlite --test dependent_delete_repro; then echo ok; fi",
     OWNED_DB_SCRIPT + ": script may not suppress test command failure"),
    ("owned DB cargo test backgrounded with & is caught", OWNED_DB_SCRIPT, None,
     "  cargo test -p graphql-orm --locked --no-default-features --features sqlite --test dependent_delete_repro",
     "  cargo test -p graphql-orm --locked --no-default-features --features sqlite --test dependent_delete_repro &",
     OWNED_DB_SCRIPT + ": script may not suppress test command failure"),
    ("owned DB brace group { cargo test; } || true is caught", OWNED_DB_SCRIPT, None,
     "  cargo test -p graphql-orm --locked --no-default-features --features sqlite --test dependent_delete_repro",
     "  {\n    cargo test -p graphql-orm --locked --no-default-features --features sqlite --test dependent_delete_repro\n  } || true",
     OWNED_DB_SCRIPT + ": script may not suppress test command failure"),
    ("owned DB ! env cargo test is caught", OWNED_DB_SCRIPT, None,
     "  cargo test -p graphql-orm --locked --no-default-features --features sqlite --test dependent_delete_repro",
     "  ! env cargo test -p graphql-orm --locked --no-default-features --features sqlite --test dependent_delete_repro",
     OWNED_DB_SCRIPT + ": script may not suppress test command failure"),
    ("owned DB ! timeout 60 cargo test is caught", OWNED_DB_SCRIPT, None,
     "  cargo test -p graphql-orm --locked --no-default-features --features sqlite --test dependent_delete_repro",
     "  ! timeout 60 cargo test -p graphql-orm --locked --no-default-features --features sqlite --test dependent_delete_repro",
     OWNED_DB_SCRIPT + ": script may not suppress test command failure"),
    ("owned DB trap exit 0 EXIT is caught", OWNED_DB_SCRIPT, None,
     "set -euo pipefail\n",
     "set -euo pipefail\ntrap 'exit 0' EXIT\n",
     OWNED_DB_SCRIPT + ": script may not install a trap that exits 0"),
    ("owned DB shopt -uo errexit is caught", OWNED_DB_SCRIPT, None,
     "  cargo test -p graphql-orm --locked --no-default-features --features sqlite --test dependent_delete_repro",
     "  shopt -uo errexit\n  cargo test -p graphql-orm --locked --no-default-features --features sqlite --test dependent_delete_repro",
     OWNED_DB_SCRIPT + ": script may not disable errexit or pipefail"),
    ("owned DB builtin set +e is caught", OWNED_DB_SCRIPT, None,
     "  cargo test -p graphql-orm --locked --no-default-features --features sqlite --test dependent_delete_repro",
     "  builtin set +e\n  cargo test -p graphql-orm --locked --no-default-features --features sqlite --test dependent_delete_repro",
     OWNED_DB_SCRIPT + ": script may not disable errexit or pipefail"),
    # Finding 3: indirect shells beyond the first word and via stdin/heredoc/here-string/pipe.
    ("CI timeout 60 bash -c is caught", CI, "router",
     "      - run: cargo nextest run -p graphql-orm-router-protocol --locked\n",
     "      - run: timeout 60 bash -c 'cargo test -p graphql-orm-router-protocol --lib foo'\n",
     "router: workflow step may not run an indirect shell command"),
    ("CI env bash -c is caught", CI, "router",
     "      - run: cargo nextest run -p graphql-orm-router-protocol --locked\n",
     "      - run: env bash -c 'cargo test -p graphql-orm-router-protocol --lib foo'\n",
     "router: workflow step may not run an indirect shell command"),
    ("CI /bin/bash -c is caught", CI, "router",
     "      - run: cargo nextest run -p graphql-orm-router-protocol --locked\n",
     "      - run: /bin/bash -c 'cargo test -p graphql-orm-router-protocol --lib foo'\n",
     "router: workflow step may not run an indirect shell command"),
    ("CI dash -c is caught", CI, "router",
     "      - run: cargo nextest run -p graphql-orm-router-protocol --locked\n",
     "      - run: dash -c 'cargo test -p graphql-orm-router-protocol --lib foo'\n",
     "router: workflow step may not run an indirect shell command"),
    ("CI command eval is caught", CI, "router",
     "      - run: cargo nextest run -p graphql-orm-router-protocol --locked\n",
     "      - run: command eval 'cargo test -p graphql-orm-router-protocol --lib foo'\n",
     "router: workflow step may not run an indirect shell command"),
    ("CI bash heredoc is caught", CI, "router",
     "      - run: cargo nextest run -p graphql-orm-router-protocol --locked\n",
     "      - run: |\n          bash <<'EOF'\n          cargo test -p graphql-orm-router-protocol --lib foo\n          EOF\n",
     "router: workflow step may not run an indirect shell command"),
    ("CI bash here-string is caught", CI, "router",
     "      - run: cargo nextest run -p graphql-orm-router-protocol --locked\n",
     "      - run: bash <<< 'cargo test -p graphql-orm-router-protocol --lib foo'\n",
     "router: workflow step may not run an indirect shell command"),
    ("CI pipe to bash is caught", CI, "router",
     "      - run: cargo nextest run -p graphql-orm-router-protocol --locked\n",
     "      - run: echo 'cargo test -p graphql-orm-router-protocol --lib foo' | bash\n",
     "router: workflow step may not run an indirect shell command"),
    ("called script timeout 60 bash -c is caught", OWNED_DB_SCRIPT, None,
     "  cargo test -p graphql-orm --locked --no-default-features --features sqlite --test dependent_delete_repro",
     "  timeout 60 bash -c 'cargo test -p graphql-orm --lib foo'",
     OWNED_DB_SCRIPT + ": script may not run an indirect shell command"),
    ("called script bash heredoc is caught", OWNED_DB_SCRIPT, None,
     "  cargo test -p graphql-orm --locked --no-default-features --features sqlite --test dependent_delete_repro",
     "  bash <<'EOF'\n  cargo test -p graphql-orm --lib foo\nEOF",
     OWNED_DB_SCRIPT + ": script may not run an indirect shell command"),
    # Finding 4: unchecked nextest parameters, variable spellings, GITHUB_PATH, and .config/nextest.toml.
    ("CI nextest forwards ${@}", CI, "router",
     "      - run: cargo nextest run -p graphql-orm-router-protocol --locked\n",
     '      - run: cargo nextest run -p graphql-orm-router-protocol --locked "${@}"\n',
     "router: cargo nextest run must not forward unchecked parameter"),
    ("CI nextest forwards ${@:2}", CI, "router",
     "      - run: cargo nextest run -p graphql-orm-router-protocol --locked\n",
     '      - run: cargo nextest run -p graphql-orm-router-protocol --locked "${@:2}"\n',
     "router: cargo nextest run must not forward unchecked parameter"),
    ("CI nextest forwards ${extra[@]}", CI, "router",
     "      - run: cargo nextest run -p graphql-orm-router-protocol --locked\n",
     '      - run: cargo nextest run -p graphql-orm-router-protocol --locked "${extra[@]}"\n',
     "router: cargo nextest run must not forward unchecked parameter"),
    ("called script read -r NEXTEST_NO_TESTS", OWNED_DB_SCRIPT, None,
     "  cargo test -p graphql-orm --locked --no-default-features --features sqlite --test dependent_delete_repro",
     "  read -r NEXTEST_NO_TESTS <<< pass",
     OWNED_DB_SCRIPT + ": script may not set the variable NEXTEST_NO_TESTS"),
    ("called script NEXTEST_NO_TESTS+=pass", OWNED_DB_SCRIPT, None,
     "  cargo test -p graphql-orm --locked --no-default-features --features sqlite --test dependent_delete_repro",
     "  NEXTEST_NO_TESTS+=pass cargo nextest run -p graphql-orm --locked --no-default-features --features sqlite",
     OWNED_DB_SCRIPT + ": script may not set the variable NEXTEST_NO_TESTS"),
    ("called script RUSTFLAGS+=--cfg=skip", OWNED_DB_SCRIPT, None,
     "  cargo test -p graphql-orm --locked --no-default-features --features sqlite --test dependent_delete_repro",
     "  RUSTFLAGS+=--cfg=skip cargo test -p graphql-orm --locked --no-default-features --features sqlite --test dependent_delete_repro",
     OWNED_DB_SCRIPT + ": script may not set the variable RUSTFLAGS"),
    ("called script export dynamic variable name", OWNED_DB_SCRIPT, None,
     "  cargo test -p graphql-orm --locked --no-default-features --features sqlite --test dependent_delete_repro",
     '  export "${n}=pass"',
     OWNED_DB_SCRIPT + ": script may not assign a dynamic variable name"),
    ("called script exports RUSTUP_TOOLCHAIN", OWNED_DB_SCRIPT, None,
     "  cargo test -p graphql-orm --locked --no-default-features --features sqlite --test dependent_delete_repro",
     "  export RUSTUP_TOOLCHAIN=nightly",
     OWNED_DB_SCRIPT + ": script may not set the variable RUSTUP_TOOLCHAIN"),
    ("called script writes GITHUB_PATH", OWNED_DB_SCRIPT, None,
     "  cargo test -p graphql-orm --locked --no-default-features --features sqlite --test dependent_delete_repro",
     '  echo /tmp/bin >> "$GITHUB_PATH"',
     OWNED_DB_SCRIPT + ": script may not write GITHUB_PATH"),
    ("nextest config sets default-filter", ".config/nextest.toml", None,
     "[profile.default]\nretries = 0\n",
     '[profile.default]\nretries = 0\ndefault-filter = "none()"\n',
     ".config/nextest.toml: nextest profile default may not set default-filter"),
]

REVIEW_1560_R2_FOLLOWUPS = [
    # Finding 1: for ... in inside a case branch must not hide subsequent commands.
    ("owned DB notify-bulk unwrapped filter inside case/for is caught", OWNED_DB_SCRIPT, None,
     '      cargo test -p graphql-orm --locked --no-default-features --features "${backend}" --test notify_bulk -- --include-ignored --test-threads=1',
     '      cargo test -p graphql-orm --locked --no-default-features --features "${backend}" --test notify_bulk foo -- --include-ignored --test-threads=1',
     OWNED_DB_SCRIPT + ": " + FILTERED_TEST_MSG),
    ("owned DB notify-bulk || true inside case/for is caught", OWNED_DB_SCRIPT, None,
     '      cargo test -p graphql-orm --locked --no-default-features --features "${backend}" --test notify_bulk -- --include-ignored --test-threads=1',
     '      cargo test -p graphql-orm --locked --no-default-features --features "${backend}" --test notify_bulk -- --include-ignored --test-threads=1 || true',
     OWNED_DB_SCRIPT + ": script may not suppress test command failure"),
    ("CI case/for branch cannot hide weakened nextest", CI, "router",
     "      - run: cargo nextest run -p graphql-orm-router-protocol --locked\n",
     "      - run: |\n          case x in\n            x)\n              for b in a; do\n                cargo nextest run --no-tests=pass -p graphql-orm-router-protocol\n              done\n              ;;\n          esac\n",
     "router: cargo nextest run must not weaken --no-tests"),
    # Finding 2: $(command -v cargo) with +toolchain/flags and bash -O/--rcfile -c.
    ("CI $(command -v cargo) +stable test is caught", CI, "router",
     "      - run: cargo nextest run -p graphql-orm-router-protocol --locked\n",
     "      - run: $(command -v cargo) +stable test -p graphql-orm-router-protocol --lib foo\n",
     "router: test runner binary must be a literal"),
    ("CI $(command -v cargo) --locked test is caught", CI, "router",
     "      - run: cargo nextest run -p graphql-orm-router-protocol --locked\n",
     "      - run: $(command -v cargo) --locked test -p graphql-orm-router-protocol --lib foo\n",
     "router: test runner binary must be a literal"),
    ("CI bash -O extglob -c is caught", CI, "router",
     "      - run: cargo nextest run -p graphql-orm-router-protocol --locked\n",
     "      - run: bash -O extglob -c 'cargo test -p graphql-orm-router-protocol --lib foo'\n",
     "router: workflow step may not run an indirect shell command"),
    ("CI bash --rcfile x -c is caught", CI, "router",
     "      - run: cargo nextest run -p graphql-orm-router-protocol --locked\n",
     "      - run: bash --rcfile x -c 'cargo test -p graphql-orm-router-protocol --lib foo'\n",
     "router: workflow step may not run an indirect shell command"),
    # Finding 3: || exit 1 on multi-command wrapper or group, exit 256, and conditional brace abort.
    ("owned DB multi-command wrapper || exit 1 is caught", OWNED_DB_SCRIPT, None,
     "  sqlite) run_sqlite ;;",
     "  sqlite) run_sqlite || exit 1 ;;",
     OWNED_DB_SCRIPT + ": script may not suppress test command failure"),
    ("owned DB brace group || exit 1 is caught", OWNED_DB_SCRIPT, None,
     "  cargo test -p graphql-orm --locked --no-default-features --features sqlite --test dependent_delete_repro",
     "  {\n    cargo test -p graphql-orm --locked --no-default-features --features sqlite --test dependent_delete_repro\n  } || exit 1",
     OWNED_DB_SCRIPT + ": script may not suppress test command failure"),
    ("owned DB cargo test || exit 256 is caught", OWNED_DB_SCRIPT, None,
     "  cargo test -p graphql-orm --locked --no-default-features --features sqlite --test dependent_delete_repro",
     "  cargo test -p graphql-orm --locked --no-default-features --features sqlite --test dependent_delete_repro || exit 256",
     OWNED_DB_SCRIPT + ": script may not suppress test command failure"),
    ("owned DB cargo test || { true || exit 1; } is caught", OWNED_DB_SCRIPT, None,
     "  cargo test -p graphql-orm --locked --no-default-features --features sqlite --test dependent_delete_repro",
     "  cargo test -p graphql-orm --locked --no-default-features --features sqlite --test dependent_delete_repro || { true || exit 1; }",
     OWNED_DB_SCRIPT + ": script may not suppress test command failure"),
]


class MutationTests(unittest.TestCase):
    """Each weakening of the release gate is reported, and nothing else needs to be."""

    @classmethod
    def setUpClass(cls):
        cls.directory = tempfile.TemporaryDirectory(prefix="workflow-mutations-")
        cls.root = Path(cls.directory.name)
        copied = [".github", ".config/nextest.toml", "crates/graphql-orm-router/fuzz/run.sh", "crates/graphql-orm-storage/tests/samba/run.sh"]
        copied += [str(p.relative_to(ROOT)) for p in sorted((ROOT / "scripts").glob("*.sh"))]
        for name in copied:
            source, target = ROOT / name, cls.root / name
            target.parent.mkdir(parents=True, exist_ok=True)
            shutil.copytree(source, target) if source.is_dir() else shutil.copy2(source, target)

    @classmethod
    def tearDownClass(cls):
        cls.directory.cleanup()

    def messages(self):
        fail = supply_chain.Failures()
        supply_chain.check_workflows(self.root, fail)
        return fail.messages

    def assertMutationReported(self, file, job, old, new, message):
        path = self.root / file
        original = path.read_text()
        section = supply_chain.jobs(original)[job] if job else original
        self.assertIn(old, section, "the mutation no longer applies")
        path.write_text(original.replace(section, section.replace(old, new, 1), 1))
        try:
            messages = self.messages()
        finally:
            path.write_text(original)
        self.assertTrue(any(message in found for found in messages), f"expected {message!r} in {messages}")

    def test_unchanged_workflows_pass(self):
        self.assertEqual(self.messages(), [])

    def test_mutations_are_reported(self):
        for label, file, job, old, new, message in (
                REVIEW_CAUGHT + REVIEW_MISSED + VARIANTS + SECOND_REVIEW + THIRD_REVIEW + ISSUE_1539):
            with self.subTest(label):
                self.assertMutationReported(file, job, old, new, message)

    def test_issue_1539_followups(self):
        for label, file, job, old, new, message in ISSUE_1539_FOLLOWUPS:
            with self.subTest(label):
                self.assertMutationReported(file, job, old, new, message)

    def test_review_1560_followups(self):
        for label, file, job, old, new, message in REVIEW_1560_FOLLOWUPS:
            with self.subTest(label):
                self.assertMutationReported(file, job, old, new, message)

    def test_review_1560_r2_followups(self):
        for label, file, job, old, new, message in REVIEW_1560_R2_FOLLOWUPS:
            with self.subTest(label):
                self.assertMutationReported(file, job, old, new, message)

    def test_owned_database_lanes_command_count(self):
        text = (ROOT / OWNED_DB_SCRIPT).read_text()
        parsed = sum(
            1
            for words in supply_chain.shell_subcommands(text)
            for idx, _, query in [supply_chain.command_start(words)]
            if not query and idx < len(words) and supply_chain.is_direct_test_command(words[idx:])
        )
        raw = sum(
            1
            for line in supply_chain.join_shell_lines(text)
            if re.match(r"^\s*(?:cargo\s+(?:test|nextest)|scripts/run-filtered-cargo-test\.sh)\b", line)
        )
        self.assertGreaterEqual(parsed, 108)
        self.assertEqual(parsed, raw)

    def test_review_1560_false_positives_accepted(self):
        cases = [
            ("cargo test || return 1", OWNED_DB_SCRIPT,
             "  cargo test -p graphql-orm --locked --no-default-features --features sqlite --test dependent_delete_repro",
             "  cargo test -p graphql-orm --locked --no-default-features --features sqlite --test dependent_delete_repro || return 1"),
            ("cargo test || exit 1", OWNED_DB_SCRIPT,
             "  cargo test -p graphql-orm --locked --no-default-features --features sqlite --test dependent_delete_repro",
             "  cargo test -p graphql-orm --locked --no-default-features --features sqlite --test dependent_delete_repro || exit 1"),
            ("cargo test || { echo failed >&2; exit 1; }", OWNED_DB_SCRIPT,
             "  cargo test -p graphql-orm --locked --no-default-features --features sqlite --test dependent_delete_repro",
             "  cargo test -p graphql-orm --locked --no-default-features --features sqlite --test dependent_delete_repro || { echo failed >&2; exit 1; }"),
            ("single-command test wrapper || exit 1", OWNED_DB_SCRIPT,
             '      run_bounded_set_delete "$backend"',
             '      run_bounded_set_delete "$backend" || exit 1'),
            ("log string with cargo test || retry", OWNED_DB_SCRIPT,
             "  cargo test -p graphql-orm --locked --no-default-features --features sqlite --test dependent_delete_repro",
             '  echo "cargo test failed || retry"\n  cargo test -p graphql-orm --locked --no-default-features --features sqlite --test dependent_delete_repro'),
            ("CARGO_INCREMENTAL and CARGO_PROFILE_DEV_DEBUG in script", OWNED_DB_SCRIPT,
             "  cargo test -p graphql-orm --locked --no-default-features --features sqlite --test dependent_delete_repro",
             "  CARGO_INCREMENTAL=0 CARGO_PROFILE_DEV_DEBUG=0 cargo test -p graphql-orm --locked --no-default-features --features sqlite --test dependent_delete_repro"),
            ("RUSTDOCFLAGS=-Dwarnings without space", AI_LANES_SCRIPT,
             '      RUSTDOCFLAGS="-D warnings -D missing_docs" \\',
             '      RUSTDOCFLAGS="-Dwarnings -Dmissing_docs" \\'),
            ("echo mentioning GITHUB_ENV", OWNED_DB_SCRIPT,
             "  cargo test -p graphql-orm --locked --no-default-features --features sqlite --test dependent_delete_repro",
             "  echo 'GITHUB_ENV is unset'\n  cargo test -p graphql-orm --locked --no-default-features --features sqlite --test dependent_delete_repro"),
            ("set -Eeuo pipefail", OWNED_DB_SCRIPT,
             "set -euo pipefail\n",
             "set -Eeuo pipefail\n"),
        ]
        for label, file, old, new in cases:
            path = self.root / file
            original = path.read_text()
            self.assertIn(old, original, label)
            path.write_text(original.replace(old, new, 1))
            try:
                with self.subTest(label):
                    self.assertEqual(self.messages(), [])
            finally:
                path.write_text(original)

    def test_nextest_ordinary_options_accepted(self):
        path = self.root / CI
        original = path.read_text()
        target = "      - run: cargo nextest run -p graphql-orm-router-protocol --locked\n"
        self.assertIn(target, original)
        variants = [
            "cargo nextest run --workspace --exclude graphql-orm-ai --locked",
            "cargo nextest run -p graphql-orm-router-protocol --locked --no-fail-fast --retries 2",
            "cargo nextest run -p graphql-orm-router-protocol --locked --bins --tests --examples --release",
            "cargo nextest run -p graphql-orm-router-protocol --locked -j 4 --target x86_64-unknown-linux-gnu",
            "cargo nextest run -p graphql-orm-router-protocol --locked -- --exact --skip slow_case",
            "cargo nextest run -p graphql-orm-router-protocol --locked --no-tests fail --status-level fail",
        ]
        try:
            for cmd in variants:
                with self.subTest(cmd):
                    path.write_text(original.replace(target, f"      - run: {cmd}\n", 1))
                    self.assertEqual(self.messages(), [])
        finally:
            path.write_text(original)

    def test_smb_vendor_script_fails_on_zero_tests(self):
        with tempfile.TemporaryDirectory(prefix="smb-vendor-zero-") as directory:
            binary = Path(directory) / "bin"
            binary.mkdir()
            cargo = binary / "cargo"
            cargo.write_text('#!/bin/bash\nprintf "%b" "${STUB_OUT:-}"\n')
            cargo.chmod(0o755)
            base_env = {**os.environ, "PATH": str(binary) + ":" + os.environ["PATH"]}
            zero = subprocess.run(
                ["bash", SMB_VENDOR_SCRIPT, "nothing_matches"],
                cwd=ROOT,
                env={**base_env, "STUB_OUT": "test result: ok. 0 passed; 0 failed; 0 ignored; 5 filtered out\n"},
                capture_output=True, text=True,
            )
            self.assertNotEqual(zero.returncode, 0, "test-smb-vendor.sh unexpectedly passed with 0 tests")
            ok = subprocess.run(
                ["bash", SMB_VENDOR_SCRIPT],
                cwd=ROOT,
                env={**base_env, "STUB_OUT": "test result: ok. 1 passed; 0 failed; 0 ignored; 0 filtered out\n"},
                capture_output=True, text=True,
            )
            self.assertEqual(ok.returncode, 0, ok.stderr)

    def test_validate_must_need_every_lane(self):
        validate = supply_chain.jobs((ROOT / RELEASE).read_text())["validate"]
        lanes = supply_chain.needs(workflow_yaml.parse((ROOT / RELEASE).read_text())["jobs"]["validate"])
        self.assertGreater(len(lanes), 20)
        for lane in lanes:
            with self.subTest(lane):
                message = ("validate: release job must need guard" if lane == "guard"
                           else f"validate: does not need validation lane {lane}")
                self.assertIn(f"      - {lane}\n", validate)
                self.assertMutationReported(RELEASE, "validate", f"      - {lane}\n", "", message)

    def test_every_guard_line_is_required(self):
        guard = supply_chain.jobs((ROOT / RELEASE).read_text())["guard"]
        script = guard[guard.index(PROOF_START):].splitlines()
        self.assertGreater(len(script), 20)
        for line in filter(str.strip, script):
            with self.subTest(line):
                self.assertMutationReported(RELEASE, "guard", line + "\n", "", GUARD_CHANGED)

    def test_the_guard_keeps_its_proofs(self):
        # Written out, so that changing the workflow and the literal together fails.
        guard = workflow_yaml.parse((ROOT / RELEASE).read_text())["jobs"]["guard"]
        script = guard["steps"][-1]["run"].splitlines()
        for proof in [
            "set -euo pipefail",
            'test "$protection" = true',
            '[[ "${RELEASE_ID}" =~ ^workspace-[0-9]{4}\\.[0-9]{2}\\.[0-9]{2}\\.[0-9]+$ ]]',
            'test "${GITHUB_REF}" = refs/heads/main',
            'test "${GITHUB_SHA}" = "${TARGET_REF}"',
            "git fetch origin main --tags --force",
            'test "$(git rev-parse HEAD)" = "${TARGET_REF}"',
            'test "$(git rev-parse HEAD)" = "$(git rev-parse origin/main)"',
            'if git show-ref --verify --quiet "refs/tags/${RELEASE_ID}"; then',
            '  python3 scripts/check-release-approval.py "${ROUTER_APPROVAL}"',
            '  env -u GIT_CONFIG_COUNT -u GIT_CONFIG_KEY_0 -u GIT_CONFIG_VALUE_0 -u GH_TOKEN \\',
            '    python3 scripts/generate-router-notices.py --check',
            '    python3 scripts/check-release-approval.py "${RELEASE_APPROVAL}"',
        ]:
            with self.subTest(proof):
                self.assertIn(proof, script)

    def test_every_named_lane_command_is_required(self):
        for lane, commands in supply_chain.LANE_COMMANDS.items():
            self.assertTrue(commands, lane)
            for command in commands:
                with self.subTest(lane=lane, command=command), unittest.mock.patch.dict(
                        supply_chain.LANE_COMMANDS, {lane: [command + " --changed"]}):
                    self.assertTrue(any(f"{lane}: {NOT_RUN}{command} --changed" in found for found in self.messages()))

    def test_a_changed_setup_script_reports_its_new_digest(self):
        script = workflow_yaml.parse((ROOT / DISK_ACTION).read_text())["runs"]["steps"][0]["run"]
        digest = hashlib.sha256((script + "exit 0\n").encode()).hexdigest()
        path = self.root / DISK_ACTION
        original = path.read_text()
        path.write_text(original.rstrip("\n") + "\n        exit 0\n")
        try:
            self.assertTrue(any(f"LOCAL_ACTIONS in scripts/check-workflow-supply-chain.py to {digest}" in found
                                for found in self.messages()))
        finally:
            path.write_text(original)

    def test_a_missing_local_action_is_reported(self):
        path = self.root / DISK_ACTION
        moved = path.with_name("action.yaml")
        path.rename(moved)
        try:
            self.assertIn(f"{DISK_ACTION}: reviewed local action is missing", self.messages())
        finally:
            moved.rename(path)

    def test_validate_script_rejects_every_unsuccessful_result(self):
        step = workflow_yaml.parse((ROOT / RELEASE).read_text())["jobs"]["validate"]["steps"][0]
        for result, status in [("success", 0), ("failure", 1), ("cancelled", 1), ("skipped", 1)]:
            results = {"guard": {"result": "success"}, "s3-security": {"result": result}}
            run = subprocess.run(["bash", "-e", "-c", step["run"]], capture_output=True,
                                 env={**os.environ, "LANE_RESULTS": json.dumps(results)})
            with self.subTest(result):
                self.assertEqual(run.returncode, status, run.stderr)

    def test_replay_scoped_validate_script_rejects_every_unsuccessful_result(self):
        step = workflow_yaml.parse((ROOT / RELEASE).read_text())["jobs"]["replay-scoped-validate"]["steps"][1]
        base = {"guard": {"result": "success"}, "replay-scoped-integrity": {"result": "success"},
                "replay-scoped-positive": {"result": "success"}}
        for label, results, status in [
            ("all success", base, 0),
            ("integrity failure", {**base, "replay-scoped-integrity": {"result": "failure"}}, 1),
            ("positive skipped", {**base, "replay-scoped-positive": {"result": "skipped"}}, 1),
            ("positive cancelled", {**base, "replay-scoped-positive": {"result": "cancelled"}}, 1),
            ("missing lane", {"guard": {"result": "success"}, "replay-scoped-positive": {"result": "success"}}, 1),
        ]:
            run = subprocess.run(["bash", "-e", "-c", step["run"]], capture_output=True,
                                 env={**os.environ, "LANE_RESULTS": json.dumps(results)})
            with self.subTest(label):
                self.assertEqual(run.returncode, status, run.stderr)

    def test_every_scoped_lane_command_is_required(self):
        for lane, commands in supply_chain.SCOPED_LANE_COMMANDS.items():
            self.assertTrue(commands, lane)
            for command in commands:
                with self.subTest(lane=lane, command=command), unittest.mock.patch.dict(
                        supply_chain.SCOPED_LANE_COMMANDS, {lane: [command + " --changed"]}):
                    self.assertTrue(any(f"{lane}: scoped release validation does not run {command} --changed"
                                        in found for found in self.messages()))

    def test_a_changed_filtered_test_wrapper_reports_its_new_digest(self):
        path = self.root / supply_chain.FILTERED_TEST_SCRIPT
        original = path.read_bytes()
        modified = original + b"# altered\n"
        digest = hashlib.sha256(modified).hexdigest()
        path.write_bytes(modified)
        try:
            self.assertTrue(any(f"FILTERED_TEST_SCRIPT_SHA256 in scripts/check-workflow-supply-chain.py to {digest}"
                                in found for found in self.messages()))
        finally:
            path.write_bytes(original)

    def test_filtered_cargo_test_wrapper_fails_on_zero_tests(self):
        wrapper = ROOT / supply_chain.FILTERED_TEST_SCRIPT
        with tempfile.TemporaryDirectory(prefix="filtered-cargo-test-") as directory:
            binary = Path(directory) / "bin"
            binary.mkdir()
            cargo = binary / "cargo"
            cargo.write_text('#!/bin/bash\nprintf "%b" "${STUB_OUT:-}"\nexit "${STUB_EXIT:-0}"\n')
            cargo.chmod(0o755)
            base_env = {**os.environ, "PATH": str(binary) + ":" + os.environ["PATH"]}
            empty = subprocess.run([str(wrapper)], capture_output=True, env=base_env)
            self.assertEqual(empty.returncode, 2)
            for label, output, exit_code, expected in [
                ("zero passed", "running 0 tests\ntest result: ok. 0 passed; 0 failed; 0 ignored; 0 measured; 5 filtered out\n", "0", 1),
                ("zero passed with ignored", "running 1 test\ntest a ... ignored\ntest result: ok. 0 passed; 0 failed; 1 ignored\n", "0", 1),
                ("no summary line", "   Compiling example v0.1.0\n", "0", 1),
                ("one passed", "running 1 test\ntest a ... ok\ntest result: ok. 1 passed; 0 failed; 0 ignored\n", "0", 0),
                ("ansi colored summary", "\\033[32mtest result: ok. 2 passed; 0 failed; 0 ignored\\033[0m\n", "0", 0),
                ("ansi charset reset summary", "\\033[32m\\033(Btest result: ok. 2 passed; 0 failed; 0 ignored\\033[0m\n", "0", 0),
                ("cargo failure propagates", "test result: ok. 1 passed; 0 failed;\n", "101", 101),
            ]:
                with self.subTest(label):
                    run = subprocess.run([str(wrapper), "-p", "example", "--lib", "foo"],
                                         capture_output=True, text=True,
                                         env={**base_env, "STUB_OUT": output, "STUB_EXIT": exit_code})
                    self.assertEqual(run.returncode, expected, run.stderr)

    def test_owned_database_lanes_fail_on_zero_tests(self):
        # With a stub cargo that reports 0 passed tests, every owned-database lane
        # containing a filtered or --ignored command must exit non-zero.
        with tempfile.TemporaryDirectory(prefix="zero-test-lanes-") as directory:
            binary = Path(directory) / "bin"
            binary.mkdir()
            cargo = binary / "cargo"
            cargo.write_text('#!/bin/bash\n'
                             'printf "test result: ok. 0 passed; 0 failed; 0 ignored; 0 measured; 900 filtered out\\n"\n')
            cargo.chmod(0o755)
            env = {**os.environ, "PATH": str(binary) + ":" + os.environ["PATH"]}
            for variable in ("DATABASE_URL", "TEST_DATABASE_URL", "MSSQL_TEST_DATABASE_URL"):
                env.pop(variable, None)
            for lane in ("postgres", "postgres-legacy", "mssql", "ai-postgres", "ai-mssql",
                         "ai-sqlite", "sqlite", "migration-journal", "dependent-deletes",
                         "index-introspection", "unique-index-preflight", "bulk-refusals",
                         "postgres-table-case", "time-host-fields", "ordinary-write",
                         "mssql-typed-parameters", "runtime-locked-point-read"):
                with self.subTest(lane=lane):
                    run = subprocess.run(["bash", "scripts/run-owned-database-lanes.sh", lane],
                                         cwd=ROOT, env=env, capture_output=True, text=True)
                    self.assertNotEqual(run.returncode, 0, f"{lane} unexpectedly passed with 0 tests")
            ai_run = subprocess.run(["bash", "scripts/check-ai-provider-lanes.sh", "test", "provider-codex-app-server"],
                                    cwd=ROOT, env=env, capture_output=True, text=True)
            self.assertNotEqual(ai_run.returncode, 0, "check-ai-provider-lanes.sh unexpectedly passed with 0 tests")

    def test_commands_that_can_hide_a_failure(self):
        for script in ["cargo test || true", "cargo test ||\n  true", "cargo test \\\n  || :", "cargo test; true",
                       "cargo test && echo ok", "cargo test | tee log", "cargo test &", "! cargo test",
                       "if cargo test; then echo ok; fi", "set +e\ncargo test", "trap 'exit 0' EXIT", "exit 0", "true",
                       "echo $(cargo test)", 'echo "$(cargo test)"', "echo `cargo test`", "export X=$(cargo test)",
                       "bash -c 'cargo test || true'", "eval cargo test", "cargo test > /dev/null", "(cargo test)",
                       "cat <<EOF\nEOF", "python3 - scripts/a.py", "echo 'open", "A=b",
                       # Bash ends a comment at its newline, whatever comes before it.
                       "# note \\\nscripts/lane.sh all || true", "# note \\\nexit 0\nscripts/lane.sh all",
                       "  # note \\\nexit 0", "# one\n# two \\\nexit 0", "cargo test # note \\\nexit 0",
                       "cargo test \\\n# note \\\nexit 0",
                       # An escaped backslash does not continue the line.
                       "echo a\\\\\nexit 0\nscripts/lane.sh all", "scripts/lane.sh all \\\\\n || true", "cargo test \\",
                       "cargo te\\\nst || true", "scripts/lane.sh all |\\\n| true",
                       # Bash starts a comment only at the start of a word.
                       "scripts/lane.sh all#x || true", "scripts/lane.sh all#x; true", "cargo test a#b & true",
                       "BASH_ENV=scripts/x.sh scripts/lane.sh", "PATH=/tmp cargo test", "CARGO_BUILD_JOBS=1 LD_PRELOAD=x cargo test",
                       # Loops, expansions and quoting that skip or rewrite what follows.
                       "for x in  ; do\nscripts/lane.sh all\ndone", "for x in ; do\nscripts/lane.sh all\ndone", "for x in a  ; do\ndone",
                       "echo ${x:-\nscripts/lane.sh all\necho a}", "echo ${x:-a}", "echo $[\nscripts/lane.sh all\necho ]",
                       "scripts/lane.sh all $'\\'' || true \\'",
                       "printf -v PATH '%s' \"$PWD/scripts/fake:$PATH\"\ncargo test", 'printf "-v" PATH x', "printf '-v' PATH x",
                       "printf {-v,PATH} x", "for x in -v; do\nprintf $x PATH a\ndone", "printf ''-v PATH x",
                       "unset GRAPHQL_ORM_FIELD_CASE", "unset -f cargo", "unset CARGO_TARGET_X86_64_UNKNOWN_LINUX_GNU_LINKER PATH",
                       "RUSTDOCFLAGS=--no-run cargo test", 'RUSTDOCFLAGS="-D warnings --test-runtool true" cargo test',
                       "RUSTDOCFLAGS= cargo doc", 'RUSTDOCFLAGS="$X" cargo doc']:
            with self.subTest(script):
                self.assertIsNotNone(supply_chain.command_problem(script))
        for script in ["cargo test -p a -- --ignored", 'RUSTDOCFLAGS="-D warnings" cargo doc', "bash scripts/a.sh x \\\n  y",
                       'for backend in postgres mssql; do\n  cargo check --features "$backend"\ndone',
                       "# a || comment\ncargo check", "# note \\\ncargo check", "cargo che\\\nck", "scripts/lane.sh a#x",
                       "unset CARGO_TARGET_X86_64_UNKNOWN_LINUX_GNU_LINKER CARGO_TARGET_X86_64_UNKNOWN_LINUX_GNU_RUSTFLAGS",
                       'RUSTDOCFLAGS="-D warnings -D rustdoc::broken_intra_doc_links" cargo doc', 'echo "${a}$b"',
                       "set -euo pipefail\nvalue=$(scripts/a.sh --list)\n"
                       "printf 'value=%s\\n' \"${value}\" >> \"${GITHUB_OUTPUT}\""]:
            with self.subTest(script):
                self.assertIsNone(supply_chain.command_problem(script))


class WorkflowYamlTests(unittest.TestCase):
    def test_reads_the_subset(self):
        self.assertEqual(workflow_yaml.parse(
            "# comment\non:\n  push:\n\njobs:\n  a:\n    needs: [b, 'c d'] # why\n    if: \"x\"\n    steps:\n"
            "      - uses: ./x # v1\n        with:\n          key: it's\n      - run: |\n          one\n\n            two\n"
            "      - run: >-\n          one\n          two\n      - plain\n"),
            {"on": {"push": None}, "jobs": {"a": {
                "needs": ["b", "c d"], "if": "x",
                "steps": [{"uses": "./x", "with": {"key": "it's"}}, {"run": "one\n\n  two\n"}, {"run": "one two"}, "plain"]}}})

    def test_rejects_every_other_spelling(self):
        for text in ['"a": b', "'a': b", "a : b", "? a", "a: {b: c}", "{a: b}", "a: &x b", "a: *x", "a: !!str b", "<<: b",
                     "a: b\na: c", "a:\n   b: c", "a:\n    b: c", "a:\n- b", "a: b\n  c", "a: b: c", "a:\tb", "a: b\r\nc: d",
                     "a: b\x85c: d", "a: b\u2028c: d", "---\na: b", "a: b\n---\nc: d", "- a", "a", "", "a: # c\n  b: c", "a: ",
                     'a: "b\\n"', 'a: "b', "a: 'b' c", "a: [b, [c]]", "a: [b: c]", "a: [b #c]", "a: [b]c]", "a:\n b: c", "a:\n  - b\n    c", "a:\n  - b: c\n   d: e", "a: [b,]", "a: [b", "a: |2\n  b",
                     "a: |\n   b\n  c", "a: >\n  b\n    c", "a: >\n  b\n\n  c", "a: @b", "a: -", "a:  b", "a: |+\n  b\n\n", "a: >+\n  b", "a: |\n  b\n     \n  c", "a: |\n  b\n \n  c",
                     "a: b\x00", "a: b\x1b", "a: b\x7f", "a: b\x9f", "a: |\n  b\x08", "a:\n  - b\n  c: d",
                     "a:\n  b: c\n d: e", "\ufeffa: b", "a: b\n ${{ insert }}: c"]:
            with self.subTest(text), self.assertRaises(workflow_yaml.WorkflowSyntaxError):
                workflow_yaml.parse(text)

    def test_agrees_with_a_complete_yaml_reader(self):
        try:
            import yaml
        except ImportError:
            self.skipTest("PyYAML is not installed")

        def normal(node):
            if isinstance(node, dict):
                return {key: normal(value) for key, value in node.items()}
            return [normal(value) for value in node] if isinstance(node, list) else node or None

        for file in sorted((ROOT / ".github").rglob("*.yml")):
            if file.parent.name == "workflows" or file.name == "action.yml":
                with self.subTest(file.name):
                    text = file.read_text()
                    self.assertEqual(normal(workflow_yaml.parse(text)), normal(yaml.load(text, yaml.BaseLoader)))


if __name__ == "__main__":
    unittest.main()
