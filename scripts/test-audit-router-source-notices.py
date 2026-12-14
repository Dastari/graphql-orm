#!/usr/bin/env python3
"""Tests for scripts/audit-router-source-notices.py."""
import importlib.util
import json
from pathlib import Path
import tempfile
import unittest

spec = importlib.util.spec_from_file_location(
    'audit_router_source_notices',
    Path(__file__).with_name('audit-router-source-notices.py'),
)
audit = importlib.util.module_from_spec(spec)
spec.loader.exec_module(audit)


class AuditRouterSourceNoticesTests(unittest.TestCase):
    def setUp(self):
        self.temp = tempfile.TemporaryDirectory()
        self.addCleanup(self.temp.cleanup)
        self.root = Path(self.temp.name)
        self.crate = self.root / 'crate-a'
        (self.crate / 'src').mkdir(parents=True)
        (self.crate / 'Cargo.toml').write_text('[package]\nname="crate-a"\nversion="1.0.0"\n')
        self.bundle = self.root / 'bundle'
        (self.bundle / 'notices/crate-a-1.0.0').mkdir(parents=True)
        (self.bundle / 'notices/crate-a-1.0.0/LICENSE').write_text(
            'MIT License\nCopyright (c) 2024 Example Author\n'
            'Permission is hereby granted, free of charge, to any person obtaining a copy.\n'
        )
        (self.bundle / 'inventory.json').write_text(json.dumps({
            'packages': [
                {
                    'name': 'crate-a',
                    'version': '1.0.0',
                    'declaredLicense': 'MIT',
                    'notices': [{'path': 'notices/crate-a-1.0.0/LICENSE'}],
                }
            ]
        }))
        self.metadata = {
            'packages': [
                {
                    'name': 'crate-a',
                    'version': '1.0.0',
                    'manifest_path': str(self.crate / 'Cargo.toml'),
                }
            ]
        }

    def test_reports_uncovered_third_party_bsd_header_and_clears_when_packaged(self):
        (self.crate / 'src/queue.rs').write_text(
            '/* Copyright (c) 2010-2011 Dmitry Vyukov. All rights reserved.\n'
            ' * Redistribution and use in source and binary forms, with or without\n'
            ' * modification, are permitted.\n'
            ' */\n'
            'pub fn push() {}\n'
        )
        findings = audit.audit_bundle(self.bundle, self.metadata)
        self.assertEqual(len(findings), 1)
        self.assertEqual(findings[0]['uncoveredLicenses'], {'src/queue.rs': ['BSD']})
        self.assertTrue(any('Dmitry Vyukov' in h['holder'] for h in findings[0]['uncoveredHolders']))

        # Adding the extracted header notice to the bundle clears the finding.
        header_notice = self.bundle / 'notices/crate-a-1.0.0/HEADER-vyukov.txt'
        header_notice.write_text((self.crate / 'src/queue.rs').read_text())
        inventory = json.loads((self.bundle / 'inventory.json').read_text())
        inventory['packages'][0]['notices'].append({'path': 'notices/crate-a-1.0.0/HEADER-vyukov.txt'})
        (self.bundle / 'inventory.json').write_text(json.dumps(inventory))
        self.assertEqual(audit.audit_bundle(self.bundle, self.metadata), [])

    def test_deps_dir_restricts_audit_to_compiled_files(self):
        compiled = self.crate / 'src/lib.rs'
        compiled.write_text('// Copyright 2024 Example Author\npub fn ok() {}\n')
        uncompiled = self.crate / 'src/unused.rs'
        uncompiled.write_text(
            '// Copyright 1993 Sun Microsystems, Inc.\n'
            '// Permission to use, copy, modify, and distribute this software is freely granted,\n'
            '// provided that this notice is preserved.\n'
        )
        deps_dir = self.root / 'deps'
        deps_dir.mkdir()
        (deps_dir / 'libcrate_a.d').write_text(f'libcrate_a.rlib: {compiled}\n')

        self.assertEqual(audit.audit_bundle(self.bundle, self.metadata, deps_dir=deps_dir), [])
        findings_all = audit.audit_bundle(self.bundle, self.metadata)
        self.assertEqual(len(findings_all), 1)
        self.assertEqual(findings_all[0]['uncoveredLicenses'], {'src/unused.rs': ['Sun-FDLIBM']})

    # L1 regression: native C/assembler files outside src/ are scanned even when --deps-dir is given.
    def test_scans_native_code_outside_src_in_both_modes_including_late_file_blocks(self):
        self.metadata['packages'][0]['links'] = 'native_a'
        compiled_rs = self.crate / 'src/lib.rs'
        compiled_rs.write_text('// Copyright 2024 Example Author\npub fn ok() {}\n')
        native_dir = self.crate / 'c_src/legacy'
        native_dir.mkdir(parents=True)
        filler = '\n'.join(['/* filler */'] * 120)
        (native_dir / 'legacy_v01.c').write_text(
            f'{filler}\n'
            '/*\n'
            ' * Copyright (C) 2014-2015, Yann Collet.\n'
            ' * Redistribution and use in source and binary forms, with or without\n'
            ' * modification, are permitted.\n'
            ' */\n'
        )
        deps_dir = self.root / 'deps'
        deps_dir.mkdir()
        (deps_dir / 'libcrate_a.d').write_text(f'libcrate_a.rlib: {compiled_rs}\n')

        for mode_deps in (None, deps_dir):
            findings = audit.audit_bundle(self.bundle, self.metadata, deps_dir=mode_deps)
            self.assertEqual(len(findings), 1)
            self.assertEqual(findings[0]['uncoveredLicenses'], {'c_src/legacy/legacy_v01.c': ['BSD']})
            self.assertTrue(any('Yann Collet' in h['holder'] for h in findings[0]['uncoveredHolders']))

        # Packaging the extracted header clears both modes.
        header_notice = self.bundle / 'notices/crate-a-1.0.0/HEADER-legacy.txt'
        header_notice.write_text((native_dir / 'legacy_v01.c').read_text())
        inventory = json.loads((self.bundle / 'inventory.json').read_text())
        inventory['packages'][0]['notices'].append({'path': 'notices/crate-a-1.0.0/HEADER-legacy.txt'})
        (self.bundle / 'inventory.json').write_text(json.dumps(inventory))
        self.assertEqual(audit.audit_bundle(self.bundle, self.metadata, deps_dir=deps_dir), [])
        self.assertEqual(audit.audit_bundle(self.bundle, self.metadata), [])

    # L4 regression: skip words match whole words so "bar" does not hide "Bartosz".
    def test_skip_words_match_whole_words_only(self):
        (self.crate / 'src/holders.rs').write_text(
            '// Copyright (c) 2024 Bartosz Kowalski\n'
            '// Copyright (c) 2024 Infoblox Corporation\n'
            '// Copyright (c) 2024 bar\n'
            'pub fn f() {}\n'
        )
        findings = audit.audit_bundle(self.bundle, self.metadata)
        self.assertEqual(len(findings), 1)
        holders = [h['holder'] for h in findings[0]['uncoveredHolders']]
        self.assertTrue(any('Bartosz' in h for h in holders), holders)
        self.assertTrue(any('Infoblox' in h for h in holders), holders)
        self.assertFalse(any(h.lower() == 'bar' for h in holders), holders)


if __name__ == '__main__':
    unittest.main()
