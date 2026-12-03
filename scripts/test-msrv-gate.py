#!/usr/bin/env python3
"""Unit tests for scripts/check-msrv-gate.py."""

import importlib.util
from pathlib import Path
import unittest


ROOT = Path(__file__).resolve().parents[1]
SPEC = importlib.util.spec_from_file_location("msrv_gate", Path(__file__).with_name("check-msrv-gate.py"))
GATE = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(GATE)


class MsrvGateTests(unittest.TestCase):
    def setUp(self):
        self.ci_text = (ROOT / ".github/workflows/ci.yml").read_text()
        self.toolchain_text = (ROOT / "rust-toolchain.toml").read_text()

    def test_equal_pr_skips_redundant_msrv_lanes(self):
        run_full, _ = GATE.should_run_full_msrv(
            self.ci_text, self.toolchain_text, "pull_request"
        )
        self.assertFalse(run_full)

    def test_push_always_runs_full_msrv(self):
        run_full, _ = GATE.should_run_full_msrv(
            self.ci_text, self.toolchain_text, "push"
        )
        self.assertTrue(run_full)

    def test_primary_job_toolchain_mismatch_forces_full_msrv(self):
        mutated = self.ci_text.replace(
            "      - uses: dtolnay/rust-toolchain@cf201f30d2291af293e25b32e435b13c42d51aaf # 1.97.1\n        with:\n          components: clippy,rust-src",
            "      - uses: dtolnay/rust-toolchain@e2a55d2ffb04f378e9626c28d38b36d230d1e12f # master\n        with:\n          toolchain: 1.99.0\n          components: clippy,rust-src",
            1,
        )
        self.assertNotEqual(mutated, self.ci_text)
        run_full, _ = GATE.should_run_full_msrv(
            mutated, self.toolchain_text, "pull_request"
        )
        self.assertTrue(run_full)

    def test_unmapped_primary_ref_fails_closed_to_full_msrv(self):
        mutated = self.ci_text.replace(
            "cf201f30d2291af293e25b32e435b13c42d51aaf",
            "0000000000000000000000000000000000000000",
            1,
        )
        run_full, _ = GATE.should_run_full_msrv(
            mutated, self.toolchain_text, "pull_request"
        )
        self.assertTrue(run_full)

    def test_toolchain_toml_mismatch_forces_full_msrv(self):
        mutated_toml = self.toolchain_text.replace('channel = "1.97.1"', 'channel = "1.99.0"')
        self.assertNotEqual(mutated_toml, self.toolchain_text)
        run_full, _ = GATE.should_run_full_msrv(
            self.ci_text, mutated_toml, "pull_request"
        )
        self.assertTrue(run_full)


if __name__ == "__main__":
    unittest.main()
