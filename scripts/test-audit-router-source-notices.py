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


if __name__ == '__main__':
    unittest.main()
