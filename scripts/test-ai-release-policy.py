#!/usr/bin/env python3
"""Exercise the graphql-orm-ai persistence schema-version release-policy gate."""
from pathlib import Path
import subprocess
import tempfile
import unittest

SCRIPT = (
    Path(__file__).resolve().parents[1]
    / 'crates/graphql-orm-ai/scripts/check-release-policy.sh'
)


class AiReleasePolicy(unittest.TestCase):
    def setUp(self):
        self.temp = tempfile.TemporaryDirectory()
        self.addCleanup(self.temp.cleanup)
        self.root = Path(self.temp.name)
        self.git('init', '-q')
        self.git('config', 'user.email', 'fixture@example.invalid')
        self.git('config', 'user.name', 'Fixture')
        self.write(
            'crates/graphql-orm-ai/scripts/check-release-policy.sh',
            SCRIPT.read_text(),
        )
        (self.root / 'crates/graphql-orm-ai/scripts/check-release-policy.sh').chmod(0o755)

    def git(self, *args):
        return subprocess.check_output(['git', *args], cwd=self.root, text=True)

    def write(self, path, content):
        target = self.root / path
        target.parent.mkdir(parents=True, exist_ok=True)
        target.write_text(content)

    def commit(self):
        self.git('add', '.')
        self.git(
            '-c',
            'core.hooksPath=/dev/null',
            'commit',
            '--no-gpg-sign',
            '-qm',
            'fixture [skip ci]',
        )
        return self.git('rev-parse', 'HEAD').strip()

    def write_crate_metadata(self, version, note):
        self.write(
            'crates/graphql-orm-ai/Cargo.toml',
            f'[package]\nname = "graphql-orm-ai"\nversion = "{version}"\n',
        )
        for name in ['README.md', 'CHANGELOG.md', 'MIGRATION.md']:
            self.write(f'crates/graphql-orm-ai/{name}', f'{note}\n')

    def init_post_split_baseline(self, schema_version='0.90.0'):
        self.write_crate_metadata('0.243.0', 'baseline')
        self.write('crates/graphql-orm-ai/src/lib.rs', 'mod persistence;\n')
        self.write(
            'crates/graphql-orm-ai/src/persistence.rs',
            'mod policies;\nmod schema_module;\npub use schema_module::AI_SCHEMA_MODULE_VERSION;\n',
        )
        self.write(
            'crates/graphql-orm-ai/src/persistence/policies.rs',
            '// baseline policy entity\n',
        )
        if schema_version is None:
            self.write(
                'crates/graphql-orm-ai/src/persistence/schema_module.rs',
                '// schema module without version constant\n',
            )
        else:
            self.write(
                'crates/graphql-orm-ai/src/persistence/schema_module.rs',
                f'pub const AI_SCHEMA_MODULE_VERSION: &str = "{schema_version}";\n',
            )
        return self.commit()

    def policy(self, base):
        self.commit()
        return subprocess.run(
            ['bash', 'crates/graphql-orm-ai/scripts/check-release-policy.sh', base],
            cwd=self.root,
            capture_output=True,
            text=True,
        )

    def test_only_companion_declarations_are_schema_neutral(self):
        self.init_post_split_baseline()
        path = 'crates/graphql-orm-ai/src/persistence/sessions.rs'
        table = '        table = "graphql_orm_ai_sessions",\n'
        self.write(path, table)
        base = self.commit()
        self.write_crate_metadata('0.244.0', 'companion')
        companion = '        changed_companions = [crate::projections::AiSessionSummary],\n'
        self.write(path, table + companion)
        result = self.policy(base)
        self.assertEqual(result.returncode, 0, result.stderr)
        self.write(path, table + companion + '    pub new_column: i64,\n')
        result = self.policy(base)
        self.assertEqual(result.returncode, 1)
        self.assertIn('persistence changes require a new schema-module version', result.stderr)

    def test_post_split_submodule_edit_without_schema_bump_fails(self):
        base = self.init_post_split_baseline('0.90.0')
        self.write_crate_metadata('0.244.0', 'updated')
        self.write(
            'crates/graphql-orm-ai/src/persistence/policies.rs',
            '// renamed policy column\n',
        )
        result = self.policy(base)
        self.assertEqual(result.returncode, 1)
        self.assertIn(
            'persistence changes require a new schema-module version',
            result.stderr,
        )

    def test_post_split_submodule_edit_with_schema_bump_passes(self):
        base = self.init_post_split_baseline('0.90.0')
        self.write_crate_metadata('0.244.0', 'updated')
        self.write(
            'crates/graphql-orm-ai/src/persistence/policies.rs',
            '// renamed policy column\n',
        )
        self.write(
            'crates/graphql-orm-ai/src/persistence/schema_module.rs',
            'pub const AI_SCHEMA_MODULE_VERSION: &str = "0.91.0";\n',
        )
        result = self.policy(base)
        self.assertEqual(result.returncode, 0, result.stderr)

    def test_pre_split_base_to_post_split_head_with_schema_bump_passes(self):
        self.write_crate_metadata('0.200.0', 'pre-split qualified baseline')
        self.write('crates/graphql-orm-ai/src/lib.rs', 'mod persistence;\n')
        self.write(
            'crates/graphql-orm-ai/src/persistence.rs',
            'pub const AI_SCHEMA_MODULE_VERSION: &str = "0.72.0";\n',
        )
        base = self.commit()

        self.write_crate_metadata('0.244.0', 'post-split head')
        self.write(
            'crates/graphql-orm-ai/src/persistence.rs',
            'mod schema_module;\npub use schema_module::AI_SCHEMA_MODULE_VERSION;\n',
        )
        self.write(
            'crates/graphql-orm-ai/src/persistence/schema_module.rs',
            'pub const AI_SCHEMA_MODULE_VERSION: &str = "0.90.0";\n',
        )
        result = self.policy(base)
        self.assertEqual(result.returncode, 0, result.stderr)

    def test_pre_split_base_to_post_split_head_same_schema_version_fails(self):
        self.write_crate_metadata('0.243.0', 'pre-split baseline')
        self.write('crates/graphql-orm-ai/src/lib.rs', 'mod persistence;\n')
        self.write(
            'crates/graphql-orm-ai/src/persistence.rs',
            'pub const AI_SCHEMA_MODULE_VERSION: &str = "0.90.0";\n',
        )
        base = self.commit()

        self.write_crate_metadata('0.244.0', 'post-split head without schema bump')
        self.write(
            'crates/graphql-orm-ai/src/persistence.rs',
            'mod schema_module;\npub use schema_module::AI_SCHEMA_MODULE_VERSION;\n',
        )
        self.write(
            'crates/graphql-orm-ai/src/persistence/schema_module.rs',
            'pub const AI_SCHEMA_MODULE_VERSION: &str = "0.90.0";\n',
        )
        result = self.policy(base)
        self.assertEqual(result.returncode, 1)
        self.assertIn(
            'persistence changes require a new schema-module version',
            result.stderr,
        )

    def test_post_split_edit_missing_current_schema_version_fails_closed(self):
        base = self.init_post_split_baseline('0.90.0')
        self.write_crate_metadata('0.244.0', 'removed current version')
        self.write(
            'crates/graphql-orm-ai/src/persistence/policies.rs',
            '// renamed policy column\n',
        )
        self.write(
            'crates/graphql-orm-ai/src/persistence/schema_module.rs',
            '// AI_SCHEMA_MODULE_VERSION removed\n',
        )
        result = self.policy(base)
        self.assertEqual(result.returncode, 1)
        self.assertIn('current AI_SCHEMA_MODULE_VERSION unreadable', result.stderr)

    def test_edit_missing_baseline_schema_version_fails_closed(self):
        base = self.init_post_split_baseline(schema_version=None)
        self.write_crate_metadata('0.244.0', 'added schema version')
        self.write(
            'crates/graphql-orm-ai/src/persistence/policies.rs',
            '// renamed policy column\n',
        )
        self.write(
            'crates/graphql-orm-ai/src/persistence/schema_module.rs',
            'pub const AI_SCHEMA_MODULE_VERSION: &str = "0.91.0";\n',
        )
        result = self.policy(base)
        self.assertEqual(result.returncode, 1)
        self.assertIn('baseline AI_SCHEMA_MODULE_VERSION unreadable', result.stderr)
        self.assertNotIn(
            'persistence changes require a new schema-module version',
            result.stderr,
        )

    def test_unrelated_edit_without_schema_version_passes(self):
        base = self.init_post_split_baseline(schema_version=None)
        self.write_crate_metadata('0.244.0', 'non-persistence change')
        self.write(
            'crates/graphql-orm-ai/src/lib.rs',
            'mod persistence;\npub fn unrelated() {}\n',
        )
        result = self.policy(base)
        self.assertEqual(result.returncode, 0, result.stderr)

    def test_pre_split_head_fallback_enforces_schema_bump(self):
        self.write_crate_metadata('0.243.0', 'pre-split baseline')
        self.write('crates/graphql-orm-ai/src/lib.rs', 'mod persistence;\n')
        self.write(
            'crates/graphql-orm-ai/src/persistence.rs',
            'pub const AI_SCHEMA_MODULE_VERSION: &str = "0.90.0";\n',
        )
        base = self.commit()

        self.write_crate_metadata('0.244.0', 'pre-split edit without bump')
        self.write(
            'crates/graphql-orm-ai/src/persistence.rs',
            '// edited entity\npub const AI_SCHEMA_MODULE_VERSION: &str = "0.90.0";\n',
        )
        result = self.policy(base)
        self.assertEqual(result.returncode, 1)
        self.assertIn(
            'persistence changes require a new schema-module version',
            result.stderr,
        )

        self.write(
            'crates/graphql-orm-ai/src/persistence.rs',
            '// edited entity\npub const AI_SCHEMA_MODULE_VERSION: &str = "0.91.0";\n',
        )
        result = self.policy(base)
        self.assertEqual(result.returncode, 0, result.stderr)

    def test_similar_prefix_non_persistence_file_does_not_trigger_gate(self):
        base = self.init_post_split_baseline(schema_version='0.90.0')
        self.write_crate_metadata('0.244.0', 'edit persisted_state.rs')
        self.write(
            'crates/graphql-orm-ai/src/persisted_state.rs',
            'pub fn unrelated_state() {}\n',
        )
        result = self.policy(base)
        self.assertEqual(result.returncode, 0, result.stderr)

    def test_commented_schema_version_is_ignored(self):
        base = self.init_post_split_baseline('0.90.0')
        self.write_crate_metadata('0.244.0', 'commented version constant')
        self.write(
            'crates/graphql-orm-ai/src/persistence/policies.rs',
            '// renamed policy column\n',
        )
        self.write(
            'crates/graphql-orm-ai/src/persistence/schema_module.rs',
            '// pub const AI_SCHEMA_MODULE_VERSION: &str = "0.91.0";\n'
            'pub const AI_SCHEMA_MODULE_VERSION: &str = "0.90.0";\n',
        )
        result = self.policy(base)
        self.assertEqual(result.returncode, 1)
        self.assertIn(
            'persistence changes require a new schema-module version',
            result.stderr,
        )

    def test_duplicate_schema_version_fails_closed(self):
        base = self.init_post_split_baseline('0.90.0')
        self.write_crate_metadata('0.244.0', 'duplicate version constant')
        self.write(
            'crates/graphql-orm-ai/src/persistence/policies.rs',
            '// renamed policy column\n',
        )
        self.write(
            'crates/graphql-orm-ai/src/persistence/schema_module.rs',
            'pub const AI_SCHEMA_MODULE_VERSION: &str = "0.90.0";\n'
            'pub const AI_SCHEMA_MODULE_VERSION: &str = "0.91.0";\n',
        )
        result = self.policy(base)
        self.assertEqual(result.returncode, 1)
        self.assertIn('current AI_SCHEMA_MODULE_VERSION unreadable', result.stderr)


if __name__ == '__main__':
    unittest.main()
