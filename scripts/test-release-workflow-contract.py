#!/usr/bin/env python3
"""Require the complete reviewed tag-hardening block, including all commands."""
import importlib.util
from pathlib import Path
import shutil
import tempfile
import unittest
from unittest import mock

spec = importlib.util.spec_from_file_location('replay_check', Path(__file__).with_name('check-replay-release-positive.py'))
contract = importlib.util.module_from_spec(spec)
spec.loader.exec_module(contract)


class ContractTests(unittest.TestCase):
    def test_orm_setup_requires_only_the_reviewed_source_component(self):
        previous = '    steps:\n      - uses: toolchain@reviewed\n        with:\n          components: clippy\n      - name: Tests\n'
        current = '    steps:\n      - uses: toolchain@reviewed\n        with:\n          components: clippy,rust-src\n      - name: Tests\n'
        contract.check_orm_setup(current, previous)
        for mutation in [previous, current.replace('reviewed', 'other'), current.replace('      - name:', '      - run: other_command\n      - name:')]:
            with self.assertRaises(SystemExit):
                contract.check_orm_setup(mutation, previous)

    def test_workspace_msrv_expansion_is_exact(self):
        previous = ('  router-msrv:\n    name: Router minimum supported Rust version\n'
                    '          toolchain: 1.90.0\n'
                    '      - name: Verify router minimum supported Rust version\n'
                    '        run: |\n'
                    '          cargo test -p graphql-orm-router-protocol --locked\n'
                    '          cargo test -p graphql-orm-router --locked\n')
        current = ('  router-msrv:\n    name: Workspace minimum supported Rust version\n'
                   '          toolchain: 1.97.1\n'
                   '      - name: Verify workspace minimum supported Rust version\n'
                   '        run: |\n          scripts/check-msrv.sh\n')
        contract.check_msrv_expansion(current, previous, Path(__file__).with_name('check-msrv.sh').read_text())
        for mutation in [current.replace('1.97.1', 'stable'), current + '          other_command\n',
                         current.replace('scripts/check-msrv.sh', 'true')]:
            with self.assertRaises(SystemExit):
                contract.check_msrv_expansion(mutation, previous, contract.MSRV_SCRIPT)
        for mutation in [contract.MSRV_SCRIPT.replace('cargo check --workspace --all-targets --locked', 'true'),
                         contract.MSRV_SCRIPT + 'other_command\n']:
            with self.assertRaises(SystemExit):
                contract.check_msrv_expansion(current, previous, mutation)

    def test_only_the_exact_block_is_normalized(self):
        expected = contract.TAG_HARDENING.replace('BUNDLE_DIR', 'release-dist')
        suffix = '          tags_to_push=()\n'
        contract.check_tag_hardening(expected + suffix, 'release-dist')
        for mutation in [expected.replace('git fetch origin main --tags --force', ':'),
                         expected + '          malicious_command\n',
                         expected.replace('test "${package_tags}" = "${expected_tags}"', ':'),
                         expected.replace('exit 1', 'exit 0')]:
            with self.assertRaises(SystemExit):
                contract.check_tag_hardening(mutation + suffix, 'release-dist')

    def test_a_qualified_lane_cannot_lose_or_replace_a_command(self):
        # A changed lane stops the check before its slower manifest comparison.
        for file, old, new, message in [
            ('lane-s3-security.yml', '        run: bash scripts/run-owned-s3-security-tests.sh',
             '        run: bash scripts/other.sh', 'full profile changed: s3-security'),
            ('lane-s3-security.yml', ' --lib --test storage_core', ' --lib', 'reviewed lane change is missing: s3-security'),
            ('lane-orm-security-sqlite.yml', 'current_authority hook_request_authority_agql', 'current_authority',
             'reviewed lane change is missing: orm-security-sqlite'),
            ('release.yml', 'bounded_protected_scans authorized_page_context_binding', 'bounded_protected_scans',
             'reviewed lane change is missing: orm-security-portable'),
            ('release.yml', ' --test runtime_graphql_formats', '', 'ORM lane commands changed by the split'),
            ('release.yml', '      - ai-provider-tls\n', '', 'validation must need every full lane'),
            ('release.yml', '  ai-provider-tls:\n', '  other-lane:\n', 'full lane is missing from release.yml: ai-provider-tls'),
            ('release.yml', 'select(.value.result != "success")', 'select(.value.result == "failure")',
             'full profile changed: validate'),
        ]:
            with self.subTest(message=message, new=new), tempfile.TemporaryDirectory() as directory:
                root = Path(directory)
                for name in ['scripts', 'docs', 'crates']:
                    (root / name).symlink_to(contract.ROOT / name)
                shutil.copytree(contract.ROOT / '.github', root / '.github')
                path = root / '.github/workflows' / file
                text = path.read_text()
                self.assertIn(old, text)
                path.write_text(text.replace(old, new, 1))
                with mock.patch.object(contract, 'ROOT', root), self.assertRaises(SystemExit) as stopped:
                    contract.main()
                self.assertIn(message, str(stopped.exception))

    def test_every_added_lane_names_its_commands(self):
        with mock.patch.object(contract, 'ADDED_FULL_JOBS', contract.ADDED_FULL_JOBS[:-1]), \
                self.assertRaises(SystemExit) as stopped:
            contract.main()
        self.assertIn('LANE_COMMANDS', str(stopped.exception))

    def test_ci_runs_the_supply_chain_check_and_its_tests(self):
        # This file is a separate CI command, so it reports the loss of both others.
        workflow = contract.load_supply_chain().workflow_yaml.parse((contract.ROOT / '.github/workflows/ci.yml').read_text())
        job = workflow['jobs']['workspace-integrity']
        commands = [line for step in job['steps'] if 'if' not in step for line in (step.get('run') or '').splitlines()]
        for command in ['python3 scripts/check-workflow-supply-chain.py', 'python3 scripts/test-workflow-supply-chain.py']:
            self.assertIn(command, commands)


if __name__ == '__main__':
    unittest.main()
