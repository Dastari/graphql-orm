#!/usr/bin/env python3
"""Regression tests for scripts/check-router-binary.py."""
import importlib.util
import io
from pathlib import Path
import tempfile
import unittest
from unittest.mock import patch

spec = importlib.util.spec_from_file_location('router_binary', Path(__file__).with_name('check-router-binary.py'))
binary_check = importlib.util.module_from_spec(spec)
spec.loader.exec_module(binary_check)


class RouterBinaryCheckTests(unittest.TestCase):
    def setUp(self):
        self.temp = tempfile.TemporaryDirectory()
        self.addCleanup(self.temp.cleanup)
        self.root = Path(self.temp.name)

    def test_accepts_clean_binary_including_static_graphiql_placeholder(self):
        binary = self.root / 'graphql-orm-router'
        binary.write_bytes(
            b'\x7fELF'
            b'Hive Router GraphiQL '
            b'self["MonacoEnvironment"] = { globalAPI: false }; '
            b'editorWorkerService '
            b'https://unpkg.com/@graphql-yoga/graphiql/dist/monacoeditorwork/editor.worker.bundle.js'
        )
        size = binary_check.verify_binary(binary)
        self.assertEqual(size, binary.stat().st_size)
        with patch('sys.stdout', new=io.StringIO()) as out:
            rc = binary_check.main([str(binary)])
        self.assertEqual(rc, 0)
        self.assertIn('Verified router binary contains no Laboratory or Monaco bundle content', out.getvalue())

    def test_rejects_every_forbidden_laboratory_and_monaco_marker(self):
        for marker in binary_check.FORBIDDEN_MARKERS:
            with self.subTest(marker=marker.decode('ascii')):
                binary = self.root / 'tainted'
                binary.write_bytes(b'\x7fELFprefix' + marker + b'suffix')
                with self.assertRaisesRegex(ValueError, marker.decode('ascii')):
                    binary_check.verify_binary(binary)
                with patch('sys.stderr', new=io.StringIO()) as err:
                    rc = binary_check.main([str(binary)])
                self.assertEqual(rc, 1)
                self.assertIn(marker.decode('ascii'), err.getvalue())

    def test_detects_marker_spanning_chunk_boundary(self):
        binary = self.root / 'boundary'
        marker = b'monaco-editor'
        binary.write_bytes(b'A' * 60 + marker + b'B' * 60)
        _, found = binary_check.scan_binary(binary, chunk_size=64)
        self.assertEqual(found, ['monaco-editor'])

    def test_rejects_missing_directory_and_empty_file(self):
        with self.assertRaisesRegex(ValueError, 'does not exist'):
            binary_check.verify_binary(self.root / 'missing')
        with self.assertRaisesRegex(ValueError, 'regular file'):
            binary_check.verify_binary(self.root)
        empty = self.root / 'empty'
        empty.write_bytes(b'')
        with self.assertRaisesRegex(ValueError, 'empty'):
            binary_check.verify_binary(empty)


if __name__ == '__main__':
    unittest.main()
