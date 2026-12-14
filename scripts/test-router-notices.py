#!/usr/bin/env python3
"""Regression tests for router notice review bindings and safe collection."""
import hashlib
import importlib.util
import io
import json
from pathlib import Path
import tempfile
import unittest
from unittest.mock import patch

spec = importlib.util.spec_from_file_location('router_notices', Path(__file__).with_name('generate-router-notices.py'))
notices = importlib.util.module_from_spec(spec)
spec.loader.exec_module(notices)


class RouterNoticeTests(unittest.TestCase):
    def setUp(self):
        self.temp = tempfile.TemporaryDirectory()
        self.addCleanup(self.temp.cleanup)
        self.root = Path(self.temp.name)
        (self.root / 'LICENSE').write_text('Workspace MIT license fixture\n')
        self.router_dir = self.root / 'crates/graphql-orm-router'
        self.router_dir.mkdir(parents=True)
        (self.router_dir / 'Cargo.toml').write_text('[package]\nname="graphql-orm-router"\nversion="0.37.4"\n')
        self.crate = self.root / 'fixture'
        self.crate.mkdir()
        (self.crate / 'Cargo.toml').write_text('[package]\nname="fixture"\nversion="1.0.0"\n')
        (self.crate / 'LICENSE').write_text('Exact upstream license fixture\n')
        self.archive = b'exact locked registry archive fixture'
        self.archive_sha = hashlib.sha256(self.archive).hexdigest()
        self.registry_source = 'registry+https://github.com/rust-lang/crates.io-index'
        self.router_id = f'path+file://{self.router_dir}#0.37.4'
        self.fixture_id = f'registry+https://github.com/rust-lang/crates.io-index#fixture@1.0.0'
        self.write_lock()
        self.cargo = self.root / 'cargo'
        cache = self.cargo / 'registry/cache/test'
        cache.mkdir(parents=True)
        (cache / 'fixture-1.0.0.crate').write_bytes(self.archive)
        self.metadata = {
            'packages': [
                {
                    'id': self.router_id,
                    'name': 'graphql-orm-router',
                    'version': '0.37.4',
                    'license': 'MIT',
                    'license_file': None,
                    'source': None,
                    'manifest_path': str(self.router_dir / 'Cargo.toml'),
                },
                {
                    'id': self.fixture_id,
                    'name': 'fixture',
                    'version': '1.0.0',
                    'license': 'MIT',
                    'license_file': None,
                    'source': self.registry_source,
                    'manifest_path': str(self.crate / 'Cargo.toml'),
                },
            ],
            'resolve': {
                'nodes': [
                    {
                        'id': self.router_id,
                        'features': ['auth-agql', 'default'],
                        'deps': [
                            {
                                'pkg': self.fixture_id,
                                'dep_kinds': [{'kind': None, 'target': None}],
                            }
                        ],
                    },
                    {
                        'id': self.fixture_id,
                        'features': [],
                        'deps': [],
                    },
                ],
                'root': None,
            },
        }
        self.sbom = {'components': [{'name': 'fixture', 'version': '1.0.0'}]}
        self.review = self.make_review()
        self.output = self.root / 'output'

    def write_lock(self, router_version='0.37.4', fixture_version='1.0.0',
                   fixture_source=..., fixture_checksum=..., extra=''):
        source = self.registry_source if fixture_source is ... else fixture_source
        checksum = self.archive_sha if fixture_checksum is ... else fixture_checksum
        lines = [
            'version = 4',
            '',
            '[[package]]',
            'name = "graphql-orm-router"',
            f'version = "{router_version}"',
            '',
            '[[package]]',
            'name = "fixture"',
            f'version = "{fixture_version}"',
        ]
        if source is not None:
            lines.append(f'source = "{source}"')
        if checksum is not None:
            lines.append(f'checksum = "{checksum}"')
        if extra:
            lines.append('')
            lines.append(extra.strip())
        (self.root / 'Cargo.lock').write_text('\n'.join(lines) + '\n')

    def make_review(self):
        base = {
            'formatVersion': 2,
            'target': 'x86_64-unknown-linux-gnu',
            'features': ['auth-agql'],
            'supplements': [],
            'sourceOnlyNoticePackages': [],
        }
        dep_sha, comp_sha = notices.compute_review_digests(self.root, self.metadata, base)
        return {
            **base,
            'routerDependenciesSha256': dep_sha,
            'componentsSha256': comp_sha,
        }

    def generate(self):
        return notices.generate(self.root, self.metadata, self.sbom, self.review, self.output, self.cargo)

    def test_collects_exact_notice_with_portable_inventory(self):
        result = self.generate()
        record = result['packages'][0]['notices'][0]
        self.assertEqual((self.output / record['path']).read_bytes(), (self.crate / 'LICENSE').read_bytes())
        self.assertNotIn(str(self.root), json.dumps(result))
        self.assertEqual(result['routerDependenciesSha256'], self.review['routerDependenciesSha256'])
        self.assertEqual(result['cargoLockSha256'], notices.sha256((self.root / 'Cargo.lock').read_bytes()))

    def test_unrelated_workspace_lockfile_change_stays_valid(self):
        unrelated_dir = self.root / 'crates/graphql-orm'
        unrelated_dir.mkdir(parents=True)
        (unrelated_dir / 'Cargo.toml').write_text('[package]\nname="graphql-orm"\nversion="0.332.0"\n')
        unrelated_id = f'path+file://{unrelated_dir}#0.332.0'
        self.write_lock(extra='[[package]]\nname = "graphql-orm"\nversion = "0.332.0"\n')
        self.metadata['packages'].append({
            'id': unrelated_id,
            'name': 'graphql-orm',
            'version': '0.332.0',
            'license': 'MIT',
            'license_file': None,
            'source': None,
            'manifest_path': str(unrelated_dir / 'Cargo.toml'),
        })
        self.metadata['resolve']['nodes'].append({'id': unrelated_id, 'features': [], 'deps': []})
        notices.validate_review(self.root, self.metadata, self.review)
        result = self.generate()
        self.assertEqual(len(result['packages']), 1)

    def test_router_code_only_version_bump_stays_valid(self):
        new_router_id = f'path+file://{self.router_dir}#0.37.5'
        self.write_lock(router_version='0.37.5')
        self.metadata['packages'][0]['id'] = new_router_id
        self.metadata['packages'][0]['version'] = '0.37.5'
        self.metadata['resolve']['nodes'][0]['id'] = new_router_id
        notices.validate_review(self.root, self.metadata, self.review)
        self.generate()

    def test_router_dev_only_dependency_does_not_invalidate_review(self):
        dev_dir = self.root / 'dev-only'
        dev_dir.mkdir()
        (dev_dir / 'Cargo.toml').write_text('[package]\nname="dev-only"\nversion="0.1.0"\n')
        dev_id = f'{self.registry_source}#dev-only@0.1.0'
        self.write_lock(
            extra=f'[[package]]\nname = "dev-only"\nversion = "0.1.0"\nsource = "{self.registry_source}"\nchecksum = "{"a" * 64}"\n'
        )
        self.metadata['packages'].append({
            'id': dev_id,
            'name': 'dev-only',
            'version': '0.1.0',
            'license': 'MIT',
            'license_file': None,
            'source': self.registry_source,
            'manifest_path': str(dev_dir / 'Cargo.toml'),
        })
        self.metadata['resolve']['nodes'][0]['deps'].append({
            'pkg': dev_id,
            'dep_kinds': [{'kind': 'dev', 'target': None}],
        })
        self.metadata['resolve']['nodes'].append({'id': dev_id, 'features': [], 'deps': []})
        notices.validate_review(self.root, self.metadata, self.review)

    def test_rejects_changed_router_dependency_checksum_before_collection(self):
        self.write_lock(fixture_checksum='f' * 64)
        with self.assertRaisesRegex(ValueError, 'resolved dependency set'):
            self.generate()
        self.assertFalse(self.output.exists())

    def test_rejects_changed_router_dependency_source_before_collection(self):
        git_source = 'git+https://github.com/example/fixture.git#' + ('1' * 40)
        self.write_lock(fixture_source=git_source, fixture_checksum=None)
        self.metadata['packages'][1]['source'] = git_source
        with self.assertRaisesRegex(ValueError, 'resolved dependency set'):
            self.generate()
        self.assertFalse(self.output.exists())

    def test_rejects_changed_git_commit_pin_for_same_version(self):
        git_v1 = 'git+https://github.com/example/fixture.git?tag=v1.0.0#' + ('1' * 40)
        git_v2 = 'git+https://github.com/example/fixture.git?tag=v1.0.0#' + ('2' * 40)
        self.write_lock(fixture_source=git_v1, fixture_checksum=None)
        self.metadata['packages'][1]['source'] = git_v1
        self.review = self.make_review()
        notices.validate_review(self.root, self.metadata, self.review)
        self.write_lock(fixture_source=git_v2, fixture_checksum=None)
        self.metadata['packages'][1]['source'] = git_v2
        with self.assertRaisesRegex(ValueError, 'resolved dependency set'):
            notices.validate_review(self.root, self.metadata, self.review)

    def test_rejects_changed_router_dependency_version_before_collection(self):
        new_id = f'{self.registry_source}#fixture@1.0.1'
        self.write_lock(fixture_version='1.0.1')
        self.metadata['packages'][1]['id'] = new_id
        self.metadata['packages'][1]['version'] = '1.0.1'
        self.metadata['resolve']['nodes'][0]['deps'][0]['pkg'] = new_id
        self.metadata['resolve']['nodes'][1]['id'] = new_id
        self.sbom['components'][0]['version'] = '1.0.1'
        with self.assertRaisesRegex(ValueError, 'resolved dependency set'):
            self.generate()
        self.assertFalse(self.output.exists())

    def test_rejects_changed_router_dependency_license_before_collection(self):
        self.metadata['packages'][1]['license'] = 'GPL-3.0-only'
        with self.assertRaisesRegex(ValueError, 'resolved dependency set'):
            self.generate()
        self.assertFalse(self.output.exists())

    def test_rejects_changed_root_license_or_workspace_license(self):
        self.metadata['packages'][0]['license'] = 'Apache-2.0'
        with self.assertRaisesRegex(ValueError, 'resolved dependency set'):
            notices.validate_review(self.root, self.metadata, self.review)
        self.metadata['packages'][0]['license'] = 'MIT'
        (self.root / 'LICENSE').write_text('Changed workspace license\n')
        with self.assertRaisesRegex(ValueError, 'resolved dependency set'):
            notices.validate_review(self.root, self.metadata, self.review)

    def test_rejects_wrong_sbom_component_set(self):
        self.sbom['components'].append({'name': 'extra', 'version': '1.0.0'})
        with self.assertRaisesRegex(ValueError, 'component set'):
            self.generate()

    def test_rejects_duplicate_sbom_identity(self):
        with self.assertRaisesRegex(ValueError, 'duplicate'):
            notices.component_digest(self.sbom['components'] * 2)

    def test_rejects_missing_required_router_feature(self):
        self.metadata['resolve']['nodes'][0]['features'] = ['default']
        with self.assertRaisesRegex(ValueError, 'required router features'):
            notices.validate_review(self.root, self.metadata, self.review)

    def test_rejects_legacy_format_version(self):
        self.review['formatVersion'] = 1
        with self.assertRaisesRegex(ValueError, 'unsupported router notice review format'):
            notices.validate_review(self.root, self.metadata, self.review)

    def test_rejects_stale_supplement_or_source_only_entries(self):
        self.review['supplements'] = [{
            'name': 'unused',
            'version': '0.1.0',
            'notices': [{'url': 'https://example.invalid/LICENSE', 'sha256': 'a' * 64}],
        }]
        with self.assertRaisesRegex(ValueError, 'stale supplement'):
            notices.validate_review(self.root, self.metadata, self.review)
        self.review['supplements'] = []
        self.review['sourceOnlyNoticePackages'] = [{'name': 'unused', 'version': '0.1.0'}]
        with self.assertRaisesRegex(ValueError, 'stale source-only'):
            notices.validate_review(self.root, self.metadata, self.review)
        self.review['supplements'] = None
        with self.assertRaisesRegex(ValueError, 'supplements must be a list'):
            notices.validate_review(self.root, self.metadata, self.review)
        self.review['supplements'] = []
        self.review['sourceOnlyNoticePackages'] = None
        with self.assertRaisesRegex(ValueError, 'sourceOnlyNoticePackages must be a list'):
            notices.validate_review(self.root, self.metadata, self.review)

    def test_missing_notice_requires_reviewed_source_only_entry(self):
        (self.crate / 'LICENSE').unlink()
        with self.assertRaisesRegex(ValueError, 'without notice'):
            notices.validate_review(self.root, self.metadata, self.review)
        with self.assertRaisesRegex(ValueError, 'without notice'):
            self.generate()

    def test_source_only_entry_includes_exact_archive_and_disposition(self):
        (self.crate / 'LICENSE').unlink()
        self.review['sourceOnlyNoticePackages'] = [{'name': 'fixture', 'version': '1.0.0'}]
        row = self.generate()['packages'][0]
        self.assertEqual((self.output / row['sourceArchive']['path']).read_bytes(), self.archive)
        self.assertIn('owner review required', row['noticeDisposition'])

    def test_mpl_always_includes_locked_source_archive(self):
        self.metadata['packages'][1]['license'] = 'MPL-2.0'
        self.review = self.make_review()
        row = self.generate()['packages'][0]
        self.assertTrue(row['notices'])
        self.assertEqual(row['sourceArchive']['sha256'], self.archive_sha)

    def test_tampered_cache_cannot_replace_locked_archive(self):
        self.metadata['packages'][1]['license'] = 'MPL-2.0'
        self.review = self.make_review()
        (self.cargo / 'registry/cache/test/fixture-1.0.0.crate').write_bytes(b'tampered')
        with patch.object(notices, 'checked_download', return_value=self.archive) as download:
            row = self.generate()['packages'][0]
        download.assert_called_once_with('https://static.crates.io/crates/fixture/fixture-1.0.0.crate', self.archive_sha)
        self.assertEqual((self.output / row['sourceArchive']['path']).read_bytes(), self.archive)

    def test_download_requires_exact_hash_and_https(self):
        data = b'upstream notice'
        with patch.object(notices.urllib.request, 'urlopen', return_value=io.BytesIO(data)):
            self.assertEqual(notices.checked_download('https://example.invalid/LICENSE', notices.sha256(data)), data)
        with patch.object(notices.urllib.request, 'urlopen', return_value=io.BytesIO(data)):
            with self.assertRaisesRegex(ValueError, 'digest mismatch'):
                notices.checked_download('https://example.invalid/LICENSE', '0' * 64)
        with self.assertRaisesRegex(ValueError, 'HTTPS'):
            notices.checked_download('http://example.invalid/LICENSE', '0' * 64)

    def test_check_rejects_malformed_supplement_without_network(self):
        self.review['supplements'] = [{
            'name': 'fixture',
            'version': '1.0.0',
            'notices': [{'url': 'http://example.invalid/LICENSE', 'sha256': 'a' * 64}],
        }]
        with self.assertRaisesRegex(ValueError, 'HTTPS'):
            notices.validate_review(self.root, self.metadata, self.review)
        self.review['supplements'][0]['notices'][0] = {
            'url': 'https://example.invalid/LICENSE',
            'sha256': 'not-a-sha',
        }
        with self.assertRaisesRegex(ValueError, 'sha256'):
            notices.validate_review(self.root, self.metadata, self.review)

    def test_rejects_notice_symlink_outside_package(self):
        (self.crate / 'LICENSE').unlink()
        outside = self.root / 'outside'
        outside.write_text('must not copy')
        (self.crate / 'LICENSE').symlink_to(outside)
        with self.assertRaisesRegex(ValueError, 'escapes'):
            self.generate()

    def test_rejects_missing_license_declaration(self):
        self.metadata['packages'][1]['license'] = None
        with self.assertRaisesRegex(ValueError, 'license declaration'):
            self.generate()

    def test_rust_standard_library_notices_are_copied_from_matching_sysroot(self):
        sysroot = self.root / 'rust'
        source = sysroot / 'share/doc/rust/COPYRIGHT-library.html'
        source.parent.mkdir(parents=True)
        source.write_text('exact Rust library notice fixture')
        self.output.mkdir()
        result = notices.collect_rust_notices(sysroot, self.output, 'rustc fixture\n')
        self.assertEqual((self.output / result['notices'][0]['path']).read_bytes(), source.read_bytes())
        self.assertEqual(result['compiler'], 'rustc fixture')
        source.unlink()
        with self.assertRaisesRegex(ValueError, 'compiler installation'):
            notices.collect_rust_notices(sysroot, self.output, 'rustc fixture\n')

    def test_rejects_unsafe_names_and_unreviewed_profiles(self):
        for name, version in [('../escape', '1.0.0'), ('fixture', '../escape')]:
            with self.assertRaises(ValueError):
                notices.package_name(name, version)
        self.review['features'] = []
        with self.assertRaisesRegex(ValueError, 'artifact profile'):
            self.generate()

    def test_cli_check_mode_reuses_validate_review_and_rejects_stale_review(self):
        review_path = self.root / 'review.json'
        review_path.write_text(json.dumps(self.review))
        metadata_path = self.root / 'metadata.json'
        metadata_path.write_text(json.dumps(self.metadata))
        sbom_path = self.root / 'sbom.json'
        sbom_path.write_text(json.dumps(self.sbom))
        argv = ['generate-router-notices.py', '--check', '--root', str(self.root),
                '--review', str(review_path), '--metadata', str(metadata_path), '--sbom', str(sbom_path)]
        with patch('sys.argv', argv), patch('sys.stdout', new=io.StringIO()) as out:
            notices.main()
        self.assertIn('Verified router notice review for 1 router dependency components', out.getvalue())
        argv_auto = ['generate-router-notices.py', '--check', '--root', str(self.root), '--review', str(review_path)]
        with patch('sys.argv', argv_auto), patch.object(notices, 'load_router_metadata', return_value=self.metadata) as load_meta, \
                patch('sys.stdout', new=io.StringIO()):
            notices.main()
        load_meta.assert_called_once_with(self.root, 'x86_64-unknown-linux-gnu', ['auth-agql'])
        self.metadata['packages'][1]['license'] = 'GPL-3.0-only'
        metadata_path.write_text(json.dumps(self.metadata))
        with patch('sys.argv', argv), self.assertRaisesRegex(ValueError, 'resolved dependency set'):
            notices.main()


if __name__ == '__main__':
    unittest.main()
