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
                    'links': None,
                    'targets': [],
                    'source': None,
                    'manifest_path': str(self.router_dir / 'Cargo.toml'),
                },
                {
                    'id': self.fixture_id,
                    'name': 'fixture',
                    'version': '1.0.0',
                    'license': 'MIT',
                    'license_file': None,
                    'links': None,
                    'targets': [],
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

    def add_registry_dep(self, name, version, parent_node_index, dep_kinds, license_expr='MIT'):
        dep_dir = self.root / f'{name}-{version}'
        dep_dir.mkdir(parents=True, exist_ok=True)
        (dep_dir / 'Cargo.toml').write_text(f'[package]\nname="{name}"\nversion="{version}"\n')
        (dep_dir / 'LICENSE').write_text(f'License for {name} {version}\n')
        dep_sha = hashlib.sha256(f'{name}-{version}'.encode()).hexdigest()
        dep_id = f'{self.registry_source}#{name}@{version}'
        self.metadata['packages'].append({
            'id': dep_id,
            'name': name,
            'version': version,
            'license': license_expr,
            'license_file': None,
            'links': None,
            'targets': [],
            'source': self.registry_source,
            'manifest_path': str(dep_dir / 'Cargo.toml'),
        })
        self.metadata['resolve']['nodes'][parent_node_index]['deps'].append({
            'pkg': dep_id,
            'dep_kinds': dep_kinds,
        })
        self.metadata['resolve']['nodes'].append({'id': dep_id, 'features': [], 'deps': []})
        return dep_id, dep_sha, dep_dir

    def make_review(self):
        base = {
            'formatVersion': 2,
            'target': 'x86_64-unknown-linux-gnu',
            'features': ['auth-agql'],
            'supplements': [],
            'sourceOnlyNoticePackages': [],
            'nonCargoBuildContentPackages': [],
        }
        return notices.build_review_record(self.root, self.metadata, base)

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
            'links': None,
            'targets': [],
            'source': None,
            'manifest_path': str(unrelated_dir / 'Cargo.toml'),
        })
        self.metadata['resolve']['nodes'].append({'id': unrelated_id, 'features': [], 'deps': []})
        notices.validate_review(self.root, self.metadata, self.review)
        result = self.generate()
        self.assertEqual(len(result['packages']), 1)

    def test_router_code_only_version_bump_stays_valid(self):
        new_router_id = f'path+file://{self.router_dir}#0.37.6'
        self.write_lock(router_version='0.37.6')
        self.metadata['packages'][0]['id'] = new_router_id
        self.metadata['packages'][0]['version'] = '0.37.6'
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
            'links': None,
            'targets': [],
            'source': self.registry_source,
            'manifest_path': str(dev_dir / 'Cargo.toml'),
        })
        self.metadata['resolve']['nodes'][0]['deps'].append({
            'pkg': dev_id,
            'dep_kinds': [{'kind': 'dev', 'target': None}],
        })
        self.metadata['resolve']['nodes'].append({'id': dev_id, 'features': [], 'deps': []})
        notices.validate_review(self.root, self.metadata, self.review)

    # M1 regressions: root crate local notices, links, and build scripts.
    def test_rejects_root_local_notice_file_even_after_digest_update(self):
        vendored = self.router_dir / 'vendor/foo/LICENSE'
        vendored.parent.mkdir(parents=True)
        vendored.write_text('GPL-3.0 text\n')
        with self.assertRaisesRegex(ValueError, r'(?s)resolved dependency set.*root localNotices'):
            notices.validate_review(self.root, self.metadata, self.review)
        with self.assertRaisesRegex(ValueError, 'resolved dependency set'):
            self.generate()
        self.assertFalse(self.output.exists())
        refreshed = self.make_review()
        with self.assertRaisesRegex(ValueError, 'root router crate contains unreviewed local notice files'):
            notices.validate_review(self.root, self.metadata, refreshed)

    def test_rejects_root_links_addition_or_change(self):
        self.metadata['packages'][0]['links'] = 'foo'
        with self.assertRaisesRegex(ValueError, r'(?s)resolved dependency set.*root links'):
            notices.validate_review(self.root, self.metadata, self.review)

    def test_rejects_root_build_script_addition_and_modification(self):
        build_rs = self.router_dir / 'build.rs'
        build_rs.write_text('fn main() { println!("cargo:rustc-link-lib=static=foo"); }\n')
        self.metadata['packages'][0]['targets'] = [{
            'kind': ['custom-build'],
            'name': 'build-script-build',
            'src_path': str(build_rs),
        }]
        with self.assertRaisesRegex(ValueError, r'(?s)resolved dependency set.*root hasBuildScript'):
            notices.validate_review(self.root, self.metadata, self.review)
        self.review = self.make_review()
        notices.validate_review(self.root, self.metadata, self.review)
        build_rs.write_text('fn main() { println!("cargo:rustc-link-lib=static=bar"); }\n')
        with self.assertRaisesRegex(ValueError, r'(?s)resolved dependency set.*root buildScripts'):
            notices.validate_review(self.root, self.metadata, self.review)

    def test_rejects_root_build_script_escaping_package_directory(self):
        outside = self.root / 'outside-build.rs'
        outside.write_text('fn main() {}\n')
        build_rs = self.router_dir / 'build.rs'
        build_rs.symlink_to(outside)
        self.metadata['packages'][0]['targets'] = [{
            'kind': ['custom-build'],
            'name': 'build-script-build',
            'src_path': str(build_rs),
        }]
        with self.assertRaisesRegex(ValueError, 'build script escapes'):
            notices.validate_review(self.root, self.metadata, self.review)

    # L1 regressions: all 7 previously undetected graph-walk / field-binding faults.
    def test_follows_transitive_dependencies_not_only_direct(self):
        _, trans_sha, _ = self.add_registry_dep(
            'transitive', '0.4.0', parent_node_index=1, dep_kinds=[{'kind': None, 'target': None}]
        )
        self.write_lock(
            extra=(
                '[[package]]\nname = "transitive"\nversion = "0.4.0"\n'
                f'source = "{self.registry_source}"\nchecksum = "{trans_sha}"\n'
            )
        )
        self.sbom['components'].append({'name': 'transitive', 'version': '0.4.0'})
        self.review = self.make_review()
        result = self.generate()
        self.assertEqual([p['name'] for p in result['packages']], ['fixture', 'transitive'])
        self.metadata['packages'][2]['license'] = 'GPL-3.0-only'
        with self.assertRaisesRegex(ValueError, 'transitive 0.4.0'):
            notices.validate_review(self.root, self.metadata, self.review)

    def test_includes_build_dependencies(self):
        _, build_sha, _ = self.add_registry_dep(
            'build-helper', '0.2.0', parent_node_index=1, dep_kinds=[{'kind': 'build', 'target': None}]
        )
        self.write_lock(
            extra=(
                '[[package]]\nname = "build-helper"\nversion = "0.2.0"\n'
                f'source = "{self.registry_source}"\nchecksum = "{build_sha}"\n'
            )
        )
        self.sbom['components'].append({'name': 'build-helper', 'version': '0.2.0'})
        self.review = self.make_review()
        result = self.generate()
        self.assertEqual([p['name'] for p in result['packages']], ['build-helper', 'fixture'])
        self.metadata['packages'][2]['license'] = 'Apache-2.0'
        with self.assertRaisesRegex(ValueError, 'build-helper 0.2.0'):
            notices.validate_review(self.root, self.metadata, self.review)

    def test_includes_dependency_that_is_both_dev_and_normal(self):
        self.metadata['resolve']['nodes'][0]['deps'][0]['dep_kinds'] = [
            {'kind': 'dev', 'target': None},
            {'kind': None, 'target': None},
        ]
        self.review = self.make_review()
        result = self.generate()
        self.assertEqual([p['name'] for p in result['packages']], ['fixture'])
        self.metadata['packages'][1]['license'] = 'GPL-3.0-only'
        with self.assertRaisesRegex(ValueError, 'fixture 1.0.0'):
            notices.validate_review(self.root, self.metadata, self.review)

    def test_rejects_changed_dependency_license_file(self):
        self.metadata['packages'][1]['license_file'] = 'LICENSE'
        with self.assertRaisesRegex(ValueError, r'(?s)resolved dependency set.*fixture 1.0.0.*licenseFile'):
            notices.validate_review(self.root, self.metadata, self.review)

    def test_rejects_changed_workspace_dependency_local_notices(self):
        proto_dir = self.root / 'crates/graphql-orm-router-protocol'
        proto_dir.mkdir(parents=True)
        (proto_dir / 'Cargo.toml').write_text('[package]\nname="graphql-orm-router-protocol"\nversion="0.7.0"\n')
        proto_id = f'path+file://{proto_dir}#0.7.0'
        self.write_lock(extra='[[package]]\nname = "graphql-orm-router-protocol"\nversion = "0.7.0"\n')
        self.metadata['packages'].append({
            'id': proto_id,
            'name': 'graphql-orm-router-protocol',
            'version': '0.7.0',
            'license': 'MIT',
            'license_file': None,
            'links': None,
            'targets': [],
            'source': None,
            'manifest_path': str(proto_dir / 'Cargo.toml'),
        })
        self.metadata['resolve']['nodes'][0]['deps'].append({
            'pkg': proto_id,
            'dep_kinds': [{'kind': None, 'target': None}],
        })
        self.metadata['resolve']['nodes'].append({'id': proto_id, 'features': [], 'deps': []})
        self.sbom['components'].append({'name': 'graphql-orm-router-protocol', 'version': '0.7.0'})
        self.review = self.make_review()
        notices.validate_review(self.root, self.metadata, self.review)

        notice_path = proto_dir / 'NOTICE'
        notice_path.write_text('Initial protocol notice\n')
        with self.assertRaisesRegex(ValueError, 'graphql-orm-router-protocol 0.7.0.*localNotices'):
            notices.validate_review(self.root, self.metadata, self.review)

        self.review = self.make_review()
        notices.validate_review(self.root, self.metadata, self.review)
        notice_path.write_text('Modified protocol notice\n')
        with self.assertRaisesRegex(ValueError, 'graphql-orm-router-protocol 0.7.0.*localNotices'):
            notices.validate_review(self.root, self.metadata, self.review)

    def test_rejects_unpinned_git_source(self):
        for bad_source in [
            'git+https://github.com/example/fixture.git?tag=v1.0.0',
            'git+https://github.com/example/fixture.git#deadbeef',
        ]:
            self.write_lock(fixture_source=bad_source, fixture_checksum=None)
            self.metadata['packages'][1]['source'] = bad_source
            with self.assertRaisesRegex(ValueError, 'unpinned git dependency source'):
                notices.validate_review(self.root, self.metadata, self.review)

    def test_rejects_missing_or_malformed_registry_checksum(self):
        for bad_checksum in [None, 'short-not-sha256']:
            self.write_lock(fixture_checksum=bad_checksum)
            with self.assertRaisesRegex(ValueError, 'no locked registry archive checksum'):
                notices.validate_review(self.root, self.metadata, self.review)

    # Existing & L2/L3 regressions.
    def test_rejects_changed_router_dependency_checksum_before_collection(self):
        self.write_lock(fixture_checksum='f' * 64)
        with self.assertRaisesRegex(ValueError, r'(?s)resolved dependency set.*fixture 1.0.0.*checksum'):
            self.generate()
        self.assertFalse(self.output.exists())

    def test_rejects_changed_router_dependency_source_before_collection(self):
        git_source = 'git+https://github.com/example/fixture.git#' + ('1' * 40)
        self.write_lock(fixture_source=git_source, fixture_checksum=None)
        self.metadata['packages'][1]['source'] = git_source
        with self.assertRaisesRegex(ValueError, r'(?s)resolved dependency set.*fixture 1.0.0.*source'):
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
        with self.assertRaisesRegex(ValueError, r'(?s)resolved dependency set.*fixture 1.0.0.*source'):
            notices.validate_review(self.root, self.metadata, self.review)

    def test_rejects_changed_router_dependency_version_and_names_diff_and_digests(self):
        old_dep_sha = self.review['routerDependenciesSha256']
        old_comp_sha = self.review['componentsSha256']
        new_id = f'{self.registry_source}#fixture@1.0.1'
        self.write_lock(fixture_version='1.0.1')
        self.metadata['packages'][1]['id'] = new_id
        self.metadata['packages'][1]['version'] = '1.0.1'
        self.metadata['resolve']['nodes'][0]['deps'][0]['pkg'] = new_id
        self.metadata['resolve']['nodes'][1]['id'] = new_id
        self.sbom['components'][0]['version'] = '1.0.1'
        new_dep_sha, new_comp_sha = notices.compute_review_digests(self.root, self.metadata, self.review)
        with self.assertRaises(ValueError) as ctx:
            self.generate()
        message = str(ctx.exception)
        self.assertIn(old_dep_sha, message)
        self.assertIn(new_dep_sha, message)
        self.assertIn(old_comp_sha, message)
        self.assertIn(new_comp_sha, message)
        self.assertIn('+ fixture 1.0.1', message)
        self.assertIn('- fixture 1.0.0', message)
        self.assertIn('--refresh', message)
        self.assertFalse(self.output.exists())

    def test_rejects_changed_router_dependency_license_before_collection(self):
        self.metadata['packages'][1]['license'] = 'GPL-3.0-only'
        with self.assertRaisesRegex(ValueError, r'(?s)resolved dependency set.*fixture 1.0.0.*license'):
            self.generate()
        self.assertFalse(self.output.exists())

    def test_rejects_changed_root_license_or_workspace_license(self):
        self.metadata['packages'][0]['license'] = 'Apache-2.0'
        with self.assertRaisesRegex(ValueError, r'(?s)resolved dependency set.*root license'):
            notices.validate_review(self.root, self.metadata, self.review)
        self.metadata['packages'][0]['license'] = 'MIT'
        (self.root / 'LICENSE').write_text('Changed workspace license\n')
        with self.assertRaisesRegex(ValueError, r'(?s)resolved dependency set.*root workspaceLicenseSha256'):
            notices.validate_review(self.root, self.metadata, self.review)

    def test_rejects_inconsistent_recorded_snapshot_and_digest(self):
        tampered_pkg = json.loads(json.dumps(self.review))
        tampered_pkg['resolvedPackages'][0]['license'] = 'Apache-2.0'
        with self.assertRaisesRegex(ValueError, 'recorded review snapshot does not match'):
            notices.validate_review(self.root, self.metadata, tampered_pkg)

        tampered_comp = json.loads(json.dumps(self.review))
        tampered_comp['componentsSha256'] = '0' * 64
        with self.assertRaisesRegex(ValueError, 'recorded review snapshot does not match'):
            notices.validate_review(self.root, self.metadata, tampered_comp)

        missing_root = json.loads(json.dumps(self.review))
        del missing_root['resolvedRoot']
        with self.assertRaisesRegex(ValueError, 'missing recorded resolvedRoot/resolvedPackages snapshot'):
            notices.validate_review(self.root, self.metadata, missing_root)

        missing_pkgs = json.loads(json.dumps(self.review))
        del missing_pkgs['resolvedPackages']
        with self.assertRaisesRegex(ValueError, 'missing recorded resolvedRoot/resolvedPackages snapshot'):
            notices.validate_review(self.root, self.metadata, missing_pkgs)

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

    def test_rejects_source_only_entry_when_package_ships_notices(self):
        self.review['sourceOnlyNoticePackages'] = [{'name': 'fixture', 'version': '1.0.0'}]
        with self.assertRaisesRegex(ValueError, 'package ships license text'):
            notices.validate_review(self.root, self.metadata, self.review)
        (self.crate / 'LICENSE').unlink()
        self.review['supplements'] = [{
            'name': 'fixture',
            'version': '1.0.0',
            'notices': [{'url': 'https://example.invalid/LICENSE', 'sha256': 'a' * 64}],
        }]
        with self.assertRaisesRegex(ValueError, 'package ships license text'):
            notices.validate_review(self.root, self.metadata, self.review)

    def test_missing_notice_requires_reviewed_source_only_entry(self):
        (self.crate / 'LICENSE').unlink()
        with self.assertRaisesRegex(ValueError, 'without license text'):
            notices.validate_review(self.root, self.metadata, self.review)
        with self.assertRaisesRegex(ValueError, 'without license text'):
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
        review_path.write_text(notices.format_review_json(self.review))
        metadata_path = self.root / 'metadata.json'
        metadata_path.write_text(json.dumps(self.metadata))
        sbom_path = self.root / 'sbom.json'
        sbom_path.write_text(json.dumps(self.sbom))
        shipped = {
            ('graphql-orm-router', '0.37.4'): {frozenset(['auth-agql'])},
            ('fixture', '1.0.0'): {frozenset()},
        }
        argv = ['generate-router-notices.py', '--check', '--root', str(self.root),
                '--review', str(review_path), '--metadata', str(metadata_path), '--sbom', str(sbom_path)]
        with patch('sys.argv', argv), \
                patch.object(notices, 'load_shipped_features', return_value=shipped) as load_feats, \
                patch('sys.stdout', new=io.StringIO()) as out:
            notices.main()
        load_feats.assert_called_once_with(self.root, 'x86_64-unknown-linux-gnu', ['auth-agql'])
        self.assertIn('Verified router notice review for 1 router dependency components', out.getvalue())
        argv_auto = ['generate-router-notices.py', '--check', '--root', str(self.root), '--review', str(review_path)]
        with patch('sys.argv', argv_auto), \
                patch.object(notices, 'load_router_metadata', return_value=self.metadata) as load_meta, \
                patch.object(notices, 'load_shipped_features', return_value=shipped) as load_feats_auto, \
                patch('sys.stdout', new=io.StringIO()):
            notices.main()
        load_meta.assert_called_once_with(self.root, 'x86_64-unknown-linux-gnu', ['auth-agql'])
        load_feats_auto.assert_called_once_with(self.root, 'x86_64-unknown-linux-gnu', ['auth-agql'])
        self.metadata['packages'][1]['license'] = 'GPL-3.0-only'
        metadata_path.write_text(json.dumps(self.metadata))
        with patch('sys.argv', argv), \
                patch.object(notices, 'load_shipped_features', return_value=shipped), \
                self.assertRaisesRegex(ValueError, r'(?s)resolved dependency set.*fixture 1.0.0'):
            notices.main()

    def test_cli_refresh_updates_review_and_refuses_unreviewed_missing_notice(self):
        review_path = self.root / 'review.json'
        review_path.write_text(notices.format_review_json(self.review))
        metadata_path = self.root / 'metadata.json'
        new_id = f'{self.registry_source}#fixture@1.0.1'
        self.write_lock(fixture_version='1.0.1')
        self.metadata['packages'][1]['id'] = new_id
        self.metadata['packages'][1]['version'] = '1.0.1'
        self.metadata['resolve']['nodes'][0]['deps'][0]['pkg'] = new_id
        self.metadata['resolve']['nodes'][1]['id'] = new_id
        metadata_path.write_text(json.dumps(self.metadata))
        shipped = {
            ('graphql-orm-router', '0.37.4'): {frozenset(['auth-agql'])},
            ('fixture', '1.0.1'): {frozenset()},
        }

        argv_refresh = ['generate-router-notices.py', '--refresh', '--root', str(self.root),
                        '--review', str(review_path), '--metadata', str(metadata_path)]
        with patch('sys.argv', argv_refresh), \
                patch.object(notices, 'load_shipped_features', return_value=shipped), \
                patch('sys.stdout', new=io.StringIO()) as out:
            notices.main()
        self.assertIn('+ fixture 1.0.1', out.getvalue())
        self.assertIn('- fixture 1.0.0', out.getvalue())

        argv_check = ['generate-router-notices.py', '--check', '--root', str(self.root),
                      '--review', str(review_path), '--metadata', str(metadata_path)]
        with patch('sys.argv', argv_check), \
                patch.object(notices, 'load_shipped_features', return_value=shipped), \
                patch('sys.stdout', new=io.StringIO()) as out:
            notices.main()
        self.assertIn('Verified router notice review for 1 router dependency components', out.getvalue())

        # Refresh refuses to write when a dependency has no license text and no disposition.
        before_bytes = review_path.read_bytes()
        (self.crate / 'LICENSE').unlink()
        with patch('sys.argv', argv_refresh), \
                patch.object(notices, 'load_shipped_features', return_value=shipped), \
                self.assertRaisesRegex(ValueError, 'without license text'):
            notices.main()
        self.assertEqual(review_path.read_bytes(), before_bytes)

    # #1567 item 1 regressions: wider notice filenames, code exclusions, symlinked dirs, dangling symlinks.
    def test_matches_wider_notice_names_and_excludes_source_files(self):
        expected_included = [
            'NOTICES.md',
            'vendor/a/THIRD-PARTY-NOTICES.txt',
            'ThirdPartyNotices.txt',
            '3rd-party-notices.txt',
            'THIRD-PARTY.md',
            'COPYRIGHTS',
            'GPL-3.0.txt',
            'GPLv3',
            'LGPL-2.1.txt',
            'AGPLv3.md',
            'MPL-2.0.txt',
            'COPYING3',
            'LICENSE2',
            'EULA.txt',
            'PATENTS',
            'AUTHORS.md',
            'ACKNOWLEDGEMENTS.md',
            'ACKNOWLEDGMENTS.txt',
            'CREDITS.md',
            'CONTRIBUTORS.md',
            'ATTRIBUTIONS.txt',
            'LEGAL',
            'notices/embedded.txt',
        ]
        expected_excluded = [
            'scripts/check_licenses.sh',
            'license-tool.toml',
            'tests/test_third_party.rs',
            '.github/workflows/remove_waiting_author.yml',
            'src/license.c',
            'src/license.h',
            'src/notice.json',
            'scripts/license.py',
            '.git/LICENSE',
        ]
        for rel_name in expected_included:
            path = self.crate / rel_name
            path.parent.mkdir(parents=True, exist_ok=True)
            path.write_text(f'Notice content for {rel_name}\n')
        for excluded_rel in expected_excluded:
            path = self.crate / excluded_rel
            path.parent.mkdir(parents=True, exist_ok=True)
            path.write_text('non-notice source or config\n')

        collected = {str(p.relative_to(self.crate)) for p in notices.collect_local_notices(self.crate)}
        for rel_name in ['LICENSE', *expected_included]:
            self.assertIn(rel_name, collected)
        for excluded_rel in expected_excluded:
            self.assertNotIn(excluded_rel, collected)

        # Root crate refuses wider notice names too (e.g. THIRD-PARTY-NOTICES.txt and ACKNOWLEDGEMENTS.md).
        for root_rel in ['vendor/a/THIRD-PARTY-NOTICES.txt', 'ACKNOWLEDGEMENTS.md']:
            root_notice = self.router_dir / root_rel
            root_notice.parent.mkdir(parents=True, exist_ok=True)
            root_notice.write_text('Third-party notice\n')
            with self.assertRaisesRegex(ValueError, r'(?s)resolved dependency set.*root localNotices'):
                notices.validate_review(self.root, self.metadata, self.review)
            refreshed = self.make_review()
            with self.assertRaisesRegex(ValueError, 'root router crate contains unreviewed local notice files'):
                notices.validate_review(self.root, self.metadata, refreshed)
            root_notice.unlink()

    def test_collects_non_code_license_and_notice_extensions(self):
        retained = [
            'LICENSE.xml',
            'LICENSE.yaml',
            'LICENSE.js',
            'NOTICE.proto',
            'licenses/foo.yml',
        ]
        for rel_name in retained:
            path = self.crate / rel_name
            path.parent.mkdir(parents=True, exist_ok=True)
            path.write_text(f'Retained notice {rel_name}\n')
        collected = {str(p.relative_to(self.crate)) for p in notices.collect_local_notices(self.crate)}
        for rel_name in retained:
            self.assertIn(rel_name, collected)

        # Root crate refuses LICENSE.xml rather than silently skipping it.
        (self.router_dir / 'LICENSE.xml').write_text('<license>MIT</license>\n')
        with self.assertRaisesRegex(ValueError, r'(?s)resolved dependency set.*root localNotices'):
            notices.validate_review(self.root, self.metadata, self.review)

    def test_ordinary_author_and_third_party_files_are_not_matched(self):
        ordinary = [
            'tests/fixtures/author.graphql',
            'tests/fixtures/author.md',
            'tests/fixtures/AUTHORS.graphql',
            'src/third_party_data.csv',
            'third_party_test.csv',
            'third_party.graphql',
            '.github/workflows/remove_waiting_author.yml',
        ]
        for rel_name in ordinary:
            for base in (self.crate, self.router_dir):
                path = base / rel_name
                path.parent.mkdir(parents=True, exist_ok=True)
                path.write_text('ordinary fixture\n')
        collected = {str(p.relative_to(self.crate)) for p in notices.collect_local_notices(self.crate)}
        self.assertEqual(collected, {'LICENSE'})
        # Root crate passes validation when only ordinary fixtures exist.
        notices.validate_review(self.root, self.metadata, self.review)

    def test_strict_license_text_distinguished_from_non_license_notices(self):
        (self.crate / 'LICENSE').unlink()
        non_license_files = [
            'AUTHORS',
            'AUTHORS.md',
            'PATENTS',
            'ACKNOWLEDGEMENTS.md',
            'NOTICE',
            'COPYRIGHT',
            'THIRD-PARTY-NOTICES.txt',
            'LICENSE-THIRD-PARTY',
            'LICENSE-3rdparty.csv',
            'LICENSES.csv',
            'LICENSE-dependencies.md',
            'DEPENDENCY-LICENSES.txt',
            'LICENSE-bundled.html',
            'license-header.txt',
            'licenses/THIRD-PARTY.txt',
            'licenses/AUTHORS',
            'licenses/NOTICE',
            'examples/LICENSE-CC0',
            'tests/fixtures/LICENSE',
            'notices/embedded.txt',
        ]
        for rel_name in non_license_files:
            path = self.crate / rel_name
            path.parent.mkdir(parents=True, exist_ok=True)
            path.write_text(f'Non-license file {rel_name}\n')
            with self.subTest(non_license=rel_name):
                with self.assertRaisesRegex(ValueError, 'without license text'):
                    notices.validate_review(self.root, self.metadata, self.review)
            path.unlink()

        # Source-only disposition remains valid when a crate gains AUTHORS (or NOTICE / ACKNOWLEDGEMENTS.md),
        # and bundle generation packages the attribution file while preserving sourceArchive & noticeDisposition.
        (self.crate / 'AUTHORS').write_text('Upstream Authors\n')
        self.review['sourceOnlyNoticePackages'] = [{'name': 'fixture', 'version': '1.0.0'}]
        notices.validate_review(self.root, self.metadata, self.review)
        row = self.generate()['packages'][0]
        self.assertEqual([n['path'] for n in row['notices']], ['notices/fixture-1.0.0/AUTHORS'])
        self.assertEqual(row['sourceArchive']['sha256'], self.archive_sha)
        self.assertIn('owner review required', row['noticeDisposition'])

        # Supplement covers a crate that ships only NOTICE or examples/LICENSE-CC0 (e.g. libdd-common / cadence),
        # and both local and upstream files are packaged.
        (self.crate / 'AUTHORS').unlink()
        (self.crate / 'NOTICE').write_text('Upstream NOTICE only\n')
        self.review['sourceOnlyNoticePackages'] = []
        upstream_license = b'Apache License 2.0 text\n'
        upstream_sha = notices.sha256(upstream_license)
        self.review['supplements'] = [{
            'name': 'fixture',
            'version': '1.0.0',
            'notices': [{'url': 'https://example.invalid/LICENSE', 'sha256': upstream_sha}],
        }]
        notices.validate_review(self.root, self.metadata, self.review)
        self.output = self.root / 'out-supplement'
        with patch.object(notices, 'checked_download', return_value=upstream_license):
            supp_row = self.generate()['packages'][0]
        self.assertEqual(
            [n['path'] for n in supp_row['notices']],
            ['notices/fixture-1.0.0/NOTICE', f'notices/fixture-1.0.0/UPSTREAM-{upstream_sha}.txt'],
        )
        self.assertNotIn('noticeDisposition', supp_row)

        # Real crate-level license files satisfy strict validation and mark source-only entries stale.
        (self.crate / 'NOTICE').unlink()
        self.review['supplements'] = []
        for valid_rel in ['LICENSE', 'COPYING3', 'MIT-LICENSE', 'LICENSES/MIT.txt']:
            path = self.crate / valid_rel
            path.parent.mkdir(parents=True, exist_ok=True)
            path.write_text('MIT License text\n')
            with self.subTest(valid_license=valid_rel):
                self.review['sourceOnlyNoticePackages'] = []
                notices.validate_review(self.root, self.metadata, self.review)
                self.review['sourceOnlyNoticePackages'] = [{'name': 'fixture', 'version': '1.0.0'}]
                with self.assertRaisesRegex(ValueError, 'package ships license text'):
                    notices.validate_review(self.root, self.metadata, self.review)
            path.unlink()

        # Explicit Cargo license_file also satisfies strict validation.
        custom = self.crate / 'docs/CUSTOM-LIC'
        custom.parent.mkdir(parents=True, exist_ok=True)
        custom.write_text('Custom license text\n')
        self.metadata['packages'][1]['license_file'] = 'docs/CUSTOM-LIC'
        self.review = self.make_review()
        notices.validate_review(self.root, self.metadata, self.review)

    def test_rejects_intra_package_notice_symlink(self):
        (self.crate / 'LICENSE').unlink()
        (self.crate / 'README.md').write_text('in-package target\n')
        (self.crate / 'LICENSE').symlink_to(self.crate / 'README.md')
        with self.assertRaisesRegex(ValueError, 'escapes'):
            notices.validate_review(self.root, self.metadata, self.review)

    def test_parent_directory_named_licenses_outside_package_does_not_match_ordinary_files(self):
        outer = self.root / 'licenses/pkg'
        outer.mkdir(parents=True)
        (outer / 'README.md').write_text('ordinary readme\n')
        (outer / 'LICENSE').write_text('real license\n')
        collected = {str(p.relative_to(outer)) for p in notices.collect_local_notices(outer)}
        self.assertEqual(collected, {'LICENSE'})

    def test_rejects_symlinked_directory_and_dangling_notice_symlink(self):
        outside_dir = self.root / 'outside-third-party'
        outside_dir.mkdir()
        (outside_dir / 'LICENSE').write_text('GPL-3.0 text\n')
        link_dir = self.router_dir / 'vendor'
        link_dir.symlink_to(outside_dir)
        with self.assertRaisesRegex(ValueError, 'symlinked directory'):
            notices.validate_review(self.root, self.metadata, self.review)
        link_dir.unlink()

        dep_link_dir = self.crate / 'vendor'
        dep_link_dir.symlink_to(outside_dir)
        with self.assertRaisesRegex(ValueError, 'symlinked directory'):
            notices.validate_review(self.root, self.metadata, self.review)
        dep_link_dir.unlink()

        dangling = self.router_dir / 'LICENSE'
        dangling.symlink_to(self.root / 'does-not-exist')
        with self.assertRaisesRegex(ValueError, 'escapes'):
            notices.validate_review(self.root, self.metadata, self.review)
        dangling.unlink()

        (self.crate / 'LICENSE').unlink()
        (self.crate / 'LICENSE').symlink_to(self.root / 'does-not-exist')
        with self.assertRaisesRegex(ValueError, 'escapes'):
            notices.validate_review(self.root, self.metadata, self.review)

    # #1567 item 2 regression: workspace dependency crates bind links and build scripts like the router crate.
    def test_binds_links_and_build_scripts_for_workspace_dependencies(self):
        proto_dir = self.root / 'crates/graphql-orm-router-protocol'
        proto_dir.mkdir(parents=True)
        (proto_dir / 'Cargo.toml').write_text('[package]\nname="graphql-orm-router-protocol"\nversion="0.7.0"\n')
        proto_id = f'path+file://{proto_dir}#0.7.0'
        self.write_lock(extra='[[package]]\nname = "graphql-orm-router-protocol"\nversion = "0.7.0"\n')
        proto_pkg = {
            'id': proto_id,
            'name': 'graphql-orm-router-protocol',
            'version': '0.7.0',
            'license': 'MIT',
            'license_file': None,
            'links': None,
            'targets': [],
            'source': None,
            'manifest_path': str(proto_dir / 'Cargo.toml'),
        }
        self.metadata['packages'].append(proto_pkg)
        self.metadata['resolve']['nodes'][0]['deps'].append({
            'pkg': proto_id,
            'dep_kinds': [{'kind': None, 'target': None}],
        })
        self.metadata['resolve']['nodes'].append({'id': proto_id, 'features': [], 'deps': []})
        self.sbom['components'].append({'name': 'graphql-orm-router-protocol', 'version': '0.7.0'})
        self.review = self.make_review()
        notices.validate_review(self.root, self.metadata, self.review)

        proto_pkg['links'] = 'proto_native'
        with self.assertRaisesRegex(ValueError, r'(?s)resolved dependency set.*graphql-orm-router-protocol 0.7.0.*links'):
            notices.validate_review(self.root, self.metadata, self.review)
        proto_pkg['links'] = None

        build_rs = proto_dir / 'build.rs'
        build_rs.write_text('fn main() { println!("cargo:rustc-link-lib=static=proto"); }\n')
        proto_pkg['targets'] = [{
            'kind': ['custom-build'],
            'name': 'build-script-build',
            'src_path': str(build_rs),
        }]
        with self.assertRaisesRegex(ValueError, r'(?s)resolved dependency set.*graphql-orm-router-protocol 0.7.0.*hasBuildScript'):
            notices.validate_review(self.root, self.metadata, self.review)
        self.review = self.make_review()
        notices.validate_review(self.root, self.metadata, self.review)

        build_rs.write_text('fn main() { println!("cargo:rustc-link-lib=static=other"); }\n')
        with self.assertRaisesRegex(ValueError, r'(?s)resolved dependency set.*graphql-orm-router-protocol 0.7.0.*buildScripts'):
            notices.validate_review(self.root, self.metadata, self.review)

        build_rs.unlink()
        outside = self.root / 'outside-proto-build.rs'
        outside.write_text('fn main() {}\n')
        build_rs.symlink_to(outside)
        with self.assertRaisesRegex(ValueError, 'build script escapes'):
            notices.validate_review(self.root, self.metadata, self.review)

    # #1567 item 4 regression: --refresh keeps supplements & source-only dispositions and validates before writing.
    def test_cli_refresh_preserves_dispositions_and_validates_sbom_before_writing(self):
        _, no_notice_sha, no_notice_dir = self.add_registry_dep(
            'no-notice', '0.1.0', parent_node_index=0, dep_kinds=[{'kind': None, 'target': None}]
        )
        (no_notice_dir / 'LICENSE').unlink()
        self.write_lock(
            extra=(
                '[[package]]\nname = "no-notice"\nversion = "0.1.0"\n'
                f'source = "{self.registry_source}"\nchecksum = "{no_notice_sha}"\n'
            )
        )
        self.sbom['components'].append({'name': 'no-notice', 'version': '0.1.0'})

        # Intentional supplement on fixture (which also ships LICENSE, like opentelemetry-proto)
        # plus source-only disposition on no-notice (which ships no notice).
        supplements = [{
            'name': 'fixture',
            'version': '1.0.0',
            'notices': [{'url': 'https://example.invalid/UPSTREAM-LICENSE', 'sha256': 'a' * 64}],
        }]
        source_only = [{'name': 'no-notice', 'version': '0.1.0'}]
        base = {
            'formatVersion': 2,
            'target': 'x86_64-unknown-linux-gnu',
            'features': ['auth-agql'],
            'supplements': supplements,
            'sourceOnlyNoticePackages': source_only,
            'nonCargoBuildContentPackages': [],
        }
        initial_review = notices.build_review_record(self.root, self.metadata, base)
        review_path = self.root / 'review.json'
        review_path.write_text(notices.format_review_json(initial_review))

        # Add a third dependency and refresh with a matching SBOM.
        _, extra_sha, _ = self.add_registry_dep(
            'extra-dep', '0.3.0', parent_node_index=0, dep_kinds=[{'kind': None, 'target': None}]
        )
        self.write_lock(
            extra=(
                '[[package]]\nname = "no-notice"\nversion = "0.1.0"\n'
                f'source = "{self.registry_source}"\nchecksum = "{no_notice_sha}"\n\n'
                '[[package]]\nname = "extra-dep"\nversion = "0.3.0"\n'
                f'source = "{self.registry_source}"\nchecksum = "{extra_sha}"\n'
            )
        )
        self.sbom['components'].append({'name': 'extra-dep', 'version': '0.3.0'})
        metadata_path = self.root / 'metadata.json'
        metadata_path.write_text(json.dumps(self.metadata))
        sbom_path = self.root / 'sbom.json'
        sbom_path.write_text(json.dumps(self.sbom))

        # Mismatched SBOM must be refused before writing.
        shipped = {
            ('graphql-orm-router', '0.37.4'): {frozenset(['auth-agql'])},
            ('fixture', '1.0.0'): {frozenset()},
            ('no-notice', '0.1.0'): {frozenset()},
            ('extra-dep', '0.3.0'): {frozenset()},
        }
        bad_sbom_path = self.root / 'bad-sbom.json'
        bad_sbom_path.write_text(json.dumps({'components': [{'name': 'fixture', 'version': '1.0.0'}]}))
        before_bytes = review_path.read_bytes()
        argv_bad_sbom = [
            'generate-router-notices.py', '--refresh', '--root', str(self.root),
            '--review', str(review_path), '--metadata', str(metadata_path), '--sbom', str(bad_sbom_path),
        ]
        with patch('sys.argv', argv_bad_sbom), \
                patch.object(notices, 'load_shipped_features', return_value=shipped), \
                self.assertRaisesRegex(ValueError, 'SBOM component set'):
            notices.main()
        self.assertEqual(review_path.read_bytes(), before_bytes)

        # Valid refresh preserves supplements and sourceOnlyNoticePackages intact.
        argv_refresh = [
            'generate-router-notices.py', '--refresh', '--root', str(self.root),
            '--review', str(review_path), '--metadata', str(metadata_path), '--sbom', str(sbom_path),
        ]
        with patch('sys.argv', argv_refresh), \
                patch.object(notices, 'load_shipped_features', return_value=shipped), \
                patch('sys.stdout', new=io.StringIO()):
            notices.main()
        refreshed = json.loads(review_path.read_text())
        self.assertEqual(refreshed['supplements'], supplements)
        self.assertEqual(refreshed['sourceOnlyNoticePackages'], source_only)

        # Subsequent --check passes with preserved dispositions.
        argv_check = [
            'generate-router-notices.py', '--check', '--root', str(self.root),
            '--review', str(review_path), '--metadata', str(metadata_path), '--sbom', str(sbom_path),
        ]
        with patch('sys.argv', argv_check), \
                patch.object(notices, 'load_shipped_features', return_value=shipped), \
                patch('sys.stdout', new=io.StringIO()) as out:
            notices.main()
        self.assertIn('Verified router notice review for 3 router dependency components', out.getvalue())

        # Refresh refuses to write if a source-only crate now ships license text or root has a notice.
        valid_bytes = review_path.read_bytes()
        (no_notice_dir / 'LICENSE').write_text('Upstream added a license\n')
        with patch('sys.argv', argv_refresh), \
                patch.object(notices, 'load_shipped_features', return_value=shipped), \
                self.assertRaisesRegex(ValueError, 'package ships license text'):
            notices.main()
        self.assertEqual(review_path.read_bytes(), valid_bytes)
        (no_notice_dir / 'LICENSE').unlink()

        root_notice = self.router_dir / 'THIRD-PARTY-NOTICES.txt'
        root_notice.write_text('Vendored notice\n')
        with patch('sys.argv', argv_refresh), \
                patch.object(notices, 'load_shipped_features', return_value=shipped), \
                self.assertRaisesRegex(ValueError, 'root router crate contains unreviewed local notice files'):
            notices.main()
        self.assertEqual(review_path.read_bytes(), valid_bytes)

    # #1578 regressions: non-Cargo manifests and build-script download/package-manager detection.
    def test_rejects_unrecorded_npm_manifest_and_accepts_reviewed_disposition(self):
        (self.crate / 'package.json').write_text('{"name":"fixture"}\n')
        (self.crate / 'package-lock.json').write_text('{"lockfileVersion":3}\n')
        with self.assertRaisesRegex(ValueError, r'(?s)unreviewed package\(s\) with non-Cargo.*fixture 1\.0\.0.*package-lock\.json.*package\.json'):
            notices.validate_review(self.root, self.metadata, self.review)

        # Missing or non-list field is rejected.
        missing_field = json.loads(json.dumps(self.review))
        del missing_field['nonCargoBuildContentPackages']
        with self.assertRaisesRegex(ValueError, 'nonCargoBuildContentPackages must be a list'):
            notices.validate_review(self.root, self.metadata, missing_field)

        # Recording matching manifests with a disposition passes validation.
        self.review['nonCargoBuildContentPackages'] = [{
            'name': 'fixture',
            'version': '1.0.0',
            'manifests': ['package-lock.json', 'package.json'],
            'buildScriptSignals': [],
            'disposition': 'Upstream CI manifests unused by build.',
        }]
        notices.validate_review(self.root, self.metadata, self.review)

        # Adding another manifest invalidates the recorded entry.
        (self.crate / 'sub').mkdir()
        (self.crate / 'sub/yarn.lock').write_text('# yarn\n')
        with self.assertRaisesRegex(ValueError, r'(?s)differs from scanned package fixture 1\.0\.0.*sub/yarn\.lock'):
            notices.validate_review(self.root, self.metadata, self.review)
        (self.crate / 'sub/yarn.lock').unlink()

        # Blank disposition or stale entries are rejected.
        self.review['nonCargoBuildContentPackages'][0]['disposition'] = '   '
        with self.assertRaisesRegex(ValueError, 'requires a disposition'):
            notices.validate_review(self.root, self.metadata, self.review)
        self.review['nonCargoBuildContentPackages'][0]['disposition'] = 'Reviewed.'
        (self.crate / 'package.json').unlink()
        (self.crate / 'package-lock.json').unlink()
        with self.assertRaisesRegex(ValueError, 'no detected manifests or signals'):
            notices.validate_review(self.root, self.metadata, self.review)

    def test_detects_build_script_package_manager_downloader_and_feature_guards(self):
        build_rs = self.crate / 'build.rs'
        # Comment-only mentions must not trigger false positives.
        build_rs.write_text('// Never runs npm install or curl https://example.invalid\nfn main() {}\n')
        self.metadata['packages'][1]['targets'] = [{
            'kind': ['custom-build'],
            'name': 'build-script-build',
            'src_path': str(build_rs),
        }]
        notices.validate_review(self.root, self.metadata, self.review)

        # Real Command::new("npm") triggers detection.
        build_rs.write_text('use std::process::Command;\nfn main() { let _ = Command::new("npm").arg("install"); }\n')
        with self.assertRaisesRegex(ValueError, r'(?s)unreviewed package\(s\) with non-Cargo.*fixture 1\.0\.0.*build\.rs: Command::new\("npm"\)'):
            notices.validate_review(self.root, self.metadata, self.review)

        # Feature guards enforce requiredFeatures and forbiddenFeatures.
        self.review['nonCargoBuildContentPackages'] = [{
            'name': 'fixture',
            'version': '1.0.0',
            'manifests': [],
            'buildScriptSignals': ['build.rs: Command::new("npm")'],
            'requiredFeatures': ['skip-npm'],
            'forbiddenFeatures': ['generate'],
            'disposition': 'skip-npm returns early before invoking npm.',
        }]
        with self.assertRaisesRegex(ValueError, "required features not enabled: \\['skip-npm'\\]"):
            notices.validate_review(self.root, self.metadata, self.review)

        self.metadata['resolve']['nodes'][1]['features'] = ['skip-npm', 'generate']
        with self.assertRaisesRegex(ValueError, "forbidden features enabled: \\['generate'\\]"):
            notices.validate_review(self.root, self.metadata, self.review)

        self.metadata['resolve']['nodes'][1]['features'] = ['skip-npm']
        notices.validate_review(self.root, self.metadata, self.review)

        # Helper file under build/ and network API calls are also scanned.
        helper_dir = self.crate / 'build'
        helper_dir.mkdir()
        (helper_dir / 'fetch.rs').write_text('pub fn f() { let _ = std::net::TcpStream::connect("127.0.0.1:80"); }\n')
        with self.assertRaisesRegex(ValueError, r'(?s)differs from scanned package fixture 1\.0\.0.*build/fetch\.rs: TcpStream::connect'):
            notices.validate_review(self.root, self.metadata, self.review)

    def test_detects_network_build_dependency_and_root_crate_non_cargo_inputs(self):
        _, net_sha, _ = self.add_registry_dep(
            'reqwest', '0.13.0', parent_node_index=1, dep_kinds=[{'kind': 'build', 'target': None}]
        )
        self.write_lock(
            extra=(
                '[[package]]\nname = "reqwest"\nversion = "0.13.0"\n'
                f'source = "{self.registry_source}"\nchecksum = "{net_sha}"\n'
            )
        )
        self.review = self.make_review()
        with self.assertRaisesRegex(ValueError, r'(?s)unreviewed package\(s\) with non-Cargo.*fixture 1\.0\.0.*build-dependency: reqwest'):
            notices.validate_review(self.root, self.metadata, self.review)

        # Root crate shipping package.json is refused outright.
        self.metadata['resolve']['nodes'][1]['deps'] = []
        self.review = self.make_review()
        (self.router_dir / 'package.json').write_text('{"name":"router"}\n')
        with self.assertRaisesRegex(ValueError, 'root router crate contains unreviewed non-Cargo build inputs'):
            notices.validate_review(self.root, self.metadata, self.review)

    # M3 regressions: build-script mod/#[path]/include! traversal and Rust char literals.
    def test_build_script_scan_follows_root_mod_path_attr_and_include(self):
        build_rs = self.crate / 'build.rs'
        build_rs.write_text(
            'mod fetch;\n'
            '#[path = "src/tables.rs"]\n'
            'mod tables;\n'
            'fn main() { fetch::run(); tables::run(); }\n'
        )
        (self.crate / 'fetch.rs').write_text(
            'mod nested;\n'
            'pub fn run() { nested::dl(); }\n'
        )
        (self.crate / 'fetch').mkdir()
        (self.crate / 'fetch/nested.rs').write_text(
            'use std::process::Command;\n'
            'pub fn dl() { let _ = Command::new("npm"); }\n'
        )
        (self.crate / 'src').mkdir()
        (self.crate / 'src/tables.rs').write_text(
            'include!("dl_inc.rs");\n'
        )
        (self.crate / 'src/dl_inc.rs').write_text(
            'pub fn run() { let _ = std::net::TcpStream::connect("127.0.0.1:80"); }\n'
        )
        self.metadata['packages'][1]['targets'] = [{
            'kind': ['custom-build'],
            'name': 'build-script-build',
            'src_path': str(build_rs),
        }]
        with self.assertRaisesRegex(
            ValueError,
            r'(?s)unreviewed package\(s\) with non-Cargo.*fetch/nested\.rs: Command::new\("npm"\).*src/dl_inc\.rs: TcpStream::connect',
        ):
            notices.validate_review(self.root, self.metadata, self.review)

        # #[path] escaping the crate directory is rejected.
        outside = self.root / 'outside.rs'
        outside.write_text('pub fn bad() {}\n')
        build_rs.write_text('#[path = "../outside.rs"]\nmod bad;\nfn main() {}\n')
        with self.assertRaisesRegex(ValueError, 'escapes package source'):
            notices.validate_review(self.root, self.metadata, self.review)

    def test_build_script_comment_stripper_handles_char_literals_lifetimes_and_nested_comments(self):
        build_rs = self.crate / 'build.rs'
        build_rs.write_text(
            "fn f<'a>(s: &'a str) -> &'a str { s }\n"
            "fn main() {\n"
            "    /* outer /* nested // comment */ still comment */\n"
            "    let q = '\"'; let bq = b'\"'; let u = \"https://x\"; std::process::Command::new(\"npm\");\n"
            "    let _ = (q, bq, u, f(\"ok\"));\n"
            "}\n"
        )
        self.metadata['packages'][1]['targets'] = [{
            'kind': ['custom-build'],
            'name': 'build-script-build',
            'src_path': str(build_rs),
        }]
        with self.assertRaisesRegex(ValueError, r'(?s)build\.rs: Command::new\("npm"\)'):
            notices.validate_review(self.root, self.metadata, self.review)

        # Nested block comment containing Command::new("npm") must not trigger false positive.
        build_rs.write_text(
            'fn main() {\n'
            '    /* outer /* inner */ std::process::Command::new("npm"); */\n'
            '    let esc = \'\\\'\'; let hex = \'\\x22\'; let uni = \'\\u{22}\'; let _ = (esc, hex, uni);\n'
            '}\n'
        )
        notices.validate_review(self.root, self.metadata, self.review)

    # M4 regressions: feature guards use shipped-build cargo tree features, not workspace unification.
    def test_parse_cargo_tree_features_and_shipped_feature_guards(self):
        parsed = notices.parse_cargo_tree_features(
            'graphql-orm-router v0.37.7 (/ws/crates/graphql-orm-router) | auth-agql,default\n'
            'fixture v1.0.0 | \n'
            'fixture v1.0.0 | skip-npm (*)\n'
            'other v2.0.0 (https://example.invalid/repo?tag=v2#abcdef) | a,b\n'
        )
        self.assertEqual(parsed[('graphql-orm-router', '0.37.7')], {frozenset(['auth-agql', 'default'])})
        self.assertEqual(parsed[('fixture', '1.0.0')], {frozenset(), frozenset(['skip-npm'])})
        self.assertEqual(parsed[('other', '2.0.0')], {frozenset(['a', 'b'])})
        with self.assertRaisesRegex(ValueError, 'unexpected cargo tree output line'):
            notices.parse_cargo_tree_features('malformed line without pipe')

        # Workspace-unified metadata enables skip-npm (e.g. from another crate's dev-dep),
        # while the shipped router cargo tree does NOT -> guard MUST fail.
        build_rs = self.crate / 'build.rs'
        build_rs.write_text('use std::process::Command;\nfn main() { let _ = Command::new("npm"); }\n')
        self.metadata['packages'][1]['targets'] = [{
            'kind': ['custom-build'],
            'name': 'build-script-build',
            'src_path': str(build_rs),
        }]
        self.metadata['resolve']['nodes'][1]['features'] = ['skip-npm']
        self.review['nonCargoBuildContentPackages'] = [{
            'name': 'fixture',
            'version': '1.0.0',
            'manifests': [],
            'buildScriptSignals': ['build.rs: Command::new("npm")'],
            'requiredFeatures': ['skip-npm'],
            'forbiddenFeatures': ['generate'],
            'disposition': 'skip-npm returns early before invoking npm.',
        }]
        shipped_without = {
            ('graphql-orm-router', '0.37.4'): {frozenset(['auth-agql'])},
            ('fixture', '1.0.0'): {frozenset()},
        }
        with self.assertRaisesRegex(ValueError, "required features not enabled: \\['skip-npm'\\]"):
            notices.validate_review(self.root, self.metadata, self.review, shipped_features=shipped_without)

        # Dual build configuration (target has skip-npm, host/build lacks skip-npm) must also fail.
        shipped_partial = {
            ('graphql-orm-router', '0.37.4'): {frozenset(['auth-agql'])},
            ('fixture', '1.0.0'): {frozenset(['skip-npm']), frozenset()},
        }
        with self.assertRaisesRegex(ValueError, "required features not enabled: \\['skip-npm'\\]"):
            notices.validate_review(self.root, self.metadata, self.review, shipped_features=shipped_partial)

        # Forbidden feature present in shipped graph fails even if workspace metadata omits it.
        shipped_forbidden = {
            ('graphql-orm-router', '0.37.4'): {frozenset(['auth-agql'])},
            ('fixture', '1.0.0'): {frozenset(['skip-npm', 'generate'])},
        }
        with self.assertRaisesRegex(ValueError, "forbidden features enabled: \\['generate'\\]"):
            notices.validate_review(self.root, self.metadata, self.review, shipped_features=shipped_forbidden)

        # Passes when all shipped configurations enable requiredFeatures and omit forbiddenFeatures.
        shipped_ok = {
            ('graphql-orm-router', '0.37.4'): {frozenset(['auth-agql'])},
            ('fixture', '1.0.0'): {frozenset(['skip-npm'])},
        }
        notices.validate_review(self.root, self.metadata, self.review, shipped_features=shipped_ok)

        # load_shipped_features invokes cargo tree with -p graphql-orm-router -e normal,build --target --features.
        with patch.object(
            notices.subprocess,
            'check_output',
            return_value='graphql-orm-router v0.37.4 | auth-agql\n',
        ) as check_output:
            loaded = notices.load_shipped_features(self.root, 'x86_64-unknown-linux-gnu', ['auth-agql'])
        self.assertEqual(loaded[('graphql-orm-router', '0.37.4')], {frozenset(['auth-agql'])})
        check_output.assert_called_once_with(
            [
                'cargo', 'tree', '--locked',
                '-p', 'graphql-orm-router',
                '-e', 'normal,build',
                '--target', 'x86_64-unknown-linux-gnu',
                '--prefix', 'none',
                '-f', '{p} | {f}',
                '--features', 'auth-agql',
            ],
            cwd=self.root,
            text=True,
        )

    # M5 & L1 regressions: supplement includeSourceArchive and sourceHeaders packaging.
    def test_supplement_include_source_archive_and_source_headers(self):
        (self.crate / 'src').mkdir()
        header_lines = [
            '/* Copyright (c) 2010-2011 Example Third Party.',
            ' * Redistribution and use in source and binary forms is permitted.',
            ' */',
            'pub fn queue() {}',
        ]
        (self.crate / 'src/queue.rs').write_text('\n'.join(header_lines) + '\n')
        raw_header = ('\n'.join(header_lines[:3]) + '\n').encode('utf-8')
        header_sha = notices.sha256(raw_header)
        upstream_bytes = b'Mozilla Public License Version 2.0\n'
        upstream_sha = notices.sha256(upstream_bytes)

        self.review['supplements'] = [{
            'name': 'fixture',
            'version': '1.0.0',
            'includeSourceArchive': True,
            'notices': [{
                'url': 'https://example.invalid/MPL-2.0',
                'sha256': upstream_sha,
            }],
            'sourceHeaders': [{
                'path': 'src/queue.rs',
                'startLine': 1,
                'endLine': 3,
                'sha256': header_sha,
            }],
        }]

        # Mismatched header digest is rejected offline in validate_review.
        bad_review = json.loads(json.dumps(self.review))
        bad_review['supplements'][0]['sourceHeaders'][0]['sha256'] = '0' * 64
        with self.assertRaisesRegex(ValueError, 'sourceHeaders digest mismatch'):
            notices.validate_review(self.root, self.metadata, bad_review)

        # Escaping sourceHeaders path is rejected.
        esc_review = json.loads(json.dumps(self.review))
        esc_review['supplements'][0]['sourceHeaders'][0]['path'] = '../LICENSE'
        with self.assertRaisesRegex(ValueError, 'escapes package source'):
            notices.validate_review(self.root, self.metadata, esc_review)

        # Duplicate sourceHeaders digests within the same package are rejected so packaged files cannot collide.
        dup_review = json.loads(json.dumps(self.review))
        dup_review['supplements'][0]['sourceHeaders'].append(dict(dup_review['supplements'][0]['sourceHeaders'][0]))
        with self.assertRaisesRegex(ValueError, 'duplicate sourceHeaders digest'):
            notices.validate_review(self.root, self.metadata, dup_review)

        # Valid generation packages local LICENSE, upstream supplement, header notice with origin, AND .crate archive.
        with patch.object(notices, 'checked_download', return_value=upstream_bytes):
            result = self.generate()
        row = result['packages'][0]
        self.assertEqual(row['sourceArchive']['path'], 'sources/fixture-1.0.0.crate')
        self.assertEqual(row['sourceArchive']['sha256'], self.archive_sha)
        self.assertEqual((self.output / 'sources/fixture-1.0.0.crate').read_bytes(), self.archive)
        header_entries = [n for n in row['notices'] if n['path'].endswith(f'HEADER-{header_sha}.txt')]
        self.assertEqual(len(header_entries), 1)
        self.assertEqual(header_entries[0]['origin'], 'fixture 1.0.0:src/queue.rs#L1-L3')
        packaged_header = (self.output / header_entries[0]['path']).read_text()
        self.assertTrue(packaged_header.startswith('Origin: fixture 1.0.0 (src/queue.rs, lines 1-3)\n\n'))
        self.assertIn('Example Third Party', packaged_header)


if __name__ == '__main__':
    unittest.main()
