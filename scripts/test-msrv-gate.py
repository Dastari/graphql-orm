#!/usr/bin/env python3
"""Unit tests for scripts/check-msrv-gate.py."""

import importlib.util
from pathlib import Path
import shutil
import tempfile
import unittest


ROOT = Path(__file__).resolve().parents[1]
SPEC = importlib.util.spec_from_file_location("msrv_gate", Path(__file__).with_name("check-msrv-gate.py"))
GATE = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(GATE)


class MsrvGateTests(unittest.TestCase):
    def setUp(self):
        self.ci_text = (ROOT / ".github/workflows/ci.yml").read_text()
        self.toolchain_text = (ROOT / "rust-toolchain.toml").read_text()
        self.ordinary_pr_files = ["crates/graphql-orm/src/lib.rs"]

    def test_equal_pr_skips_redundant_msrv_lanes(self):
        run_full, _ = GATE.should_run_full_msrv(
            self.ci_text,
            self.toolchain_text,
            "pull_request",
            changed_files=self.ordinary_pr_files,
        )
        self.assertFalse(run_full)

    def test_push_always_runs_full_msrv(self):
        run_full, _ = GATE.should_run_full_msrv(
            self.ci_text,
            self.toolchain_text,
            "push",
            changed_files=self.ordinary_pr_files,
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
            mutated,
            self.toolchain_text,
            "pull_request",
            changed_files=self.ordinary_pr_files,
        )
        self.assertTrue(run_full)

    def test_unmapped_primary_ref_fails_closed_to_full_msrv(self):
        mutated = self.ci_text.replace(
            "cf201f30d2291af293e25b32e435b13c42d51aaf",
            "0000000000000000000000000000000000000000",
            1,
        )
        run_full, _ = GATE.should_run_full_msrv(
            mutated,
            self.toolchain_text,
            "pull_request",
            changed_files=self.ordinary_pr_files,
        )
        self.assertTrue(run_full)

    def test_toolchain_toml_mismatch_forces_full_msrv(self):
        mutated_toml = self.toolchain_text.replace('channel = "1.97.1"', 'channel = "1.99.0"')
        self.assertNotEqual(mutated_toml, self.toolchain_text)
        run_full, _ = GATE.should_run_full_msrv(
            self.ci_text,
            mutated_toml,
            "pull_request",
            changed_files=self.ordinary_pr_files,
        )
        self.assertTrue(run_full)

    def test_unmapped_sha_with_matching_input_fails_closed(self):
        mutated = self.ci_text.replace(
            "      - uses: dtolnay/rust-toolchain@cf201f30d2291af293e25b32e435b13c42d51aaf # 1.97.1\n        with:\n          components: clippy,rust-src",
            "      - uses: dtolnay/rust-toolchain@1111111111111111111111111111111111111111 # 1.99.0\n        with:\n          toolchain: 1.97.1\n          components: clippy,rust-src",
            1,
        )
        self.assertNotEqual(mutated, self.ci_text)
        run_full, _ = GATE.should_run_full_msrv(
            mutated,
            self.toolchain_text,
            "pull_request",
            changed_files=self.ordinary_pr_files,
        )
        self.assertTrue(run_full)

        # Release-branch pins ignore `toolchain:`; reject unexpected inputs on them too.
        mutated_release_pin = self.ci_text.replace(
            "      - uses: dtolnay/rust-toolchain@cf201f30d2291af293e25b32e435b13c42d51aaf # 1.97.1\n        with:\n          components: clippy,rust-src",
            "      - uses: dtolnay/rust-toolchain@cf201f30d2291af293e25b32e435b13c42d51aaf # 1.97.1\n        with:\n          toolchain: 1.97.1\n          components: clippy,rust-src",
            1,
        )
        self.assertNotEqual(mutated_release_pin, self.ci_text)
        run_full, _ = GATE.should_run_full_msrv(
            mutated_release_pin,
            self.toolchain_text,
            "pull_request",
            changed_files=self.ordinary_pr_files,
        )
        self.assertTrue(run_full)

    def test_shell_selected_compiler_forces_full_msrv(self):
        for shell_cmd in (
            "rustup override set 1.99.0\n          cargo test -p graphql-orm-storage",
            "rustup default 1.99.0\n          cargo test -p graphql-orm-storage",
            "cargo +1.99.0 test -p graphql-orm-storage",
            "RUSTUP_TOOLCHAIN=1.99.0 cargo test -p graphql-orm-storage",
        ):
            with self.subTest(shell_cmd=shell_cmd):
                mutated = self.ci_text.replace(
                    "cargo test -p graphql-orm-storage",
                    shell_cmd,
                    1,
                )
                self.assertNotEqual(mutated, self.ci_text)
                run_full, _ = GATE.should_run_full_msrv(
                    mutated,
                    self.toolchain_text,
                    "pull_request",
                    changed_files=self.ordinary_pr_files,
                )
                self.assertTrue(run_full)

        # A Cargo job with no dtolnay/rust-toolchain step that relies on shell rustup.
        shell_only_job = (
            "\n  shell-toolchain-job:\n"
            "    runs-on: ubuntu-latest\n"
            "    timeout-minutes: 15\n"
            "    steps:\n"
            "      - uses: actions/checkout@fbc6f3992d24b796d5a048ff273f7fcc4a7b6c09 # v5\n"
            "        with:\n"
            "          persist-credentials: false\n"
            "      - run: |\n"
            "          rustup override set 1.99.0\n"
            "          cargo check -p graphql-orm --locked\n"
        )
        run_full, _ = GATE.should_run_full_msrv(
            self.ci_text + shell_only_job,
            self.toolchain_text,
            "pull_request",
            changed_files=self.ordinary_pr_files,
        )
        self.assertTrue(run_full)

    def test_missing_toolchain_input_on_input_pin_forces_full_msrv(self):
        mutated_primary = self.ci_text.replace(
            "      - uses: dtolnay/rust-toolchain@cf201f30d2291af293e25b32e435b13c42d51aaf # 1.97.1\n        with:\n          components: clippy,rust-src",
            "      - uses: dtolnay/rust-toolchain@e2a55d2ffb04f378e9626c28d38b36d230d1e12f # master\n        with:\n          components: clippy,rust-src",
            1,
        )
        self.assertNotEqual(mutated_primary, self.ci_text)
        run_full, _ = GATE.should_run_full_msrv(
            mutated_primary,
            self.toolchain_text,
            "pull_request",
            changed_files=self.ordinary_pr_files,
        )
        self.assertTrue(run_full)

        mutated_msrv = self.ci_text.replace(
            "      - uses: dtolnay/rust-toolchain@e2a55d2ffb04f378e9626c28d38b36d230d1e12f # master\n        with:\n          toolchain: 1.97.1",
            "      - uses: dtolnay/rust-toolchain@e2a55d2ffb04f378e9626c28d38b36d230d1e12f # master",
            1,
        )
        self.assertNotEqual(mutated_msrv, self.ci_text)
        run_full, _ = GATE.should_run_full_msrv(
            mutated_msrv,
            self.toolchain_text,
            "pull_request",
            changed_files=self.ordinary_pr_files,
        )
        self.assertTrue(run_full)

    def test_renamed_primary_job_is_still_checked(self):
        renamed_equal = self.ci_text.replace("\n  orm:\n", "\n  orm-core:\n", 1)
        self.assertNotEqual(renamed_equal, self.ci_text)
        run_full, _ = GATE.should_run_full_msrv(
            renamed_equal,
            self.toolchain_text,
            "pull_request",
            changed_files=self.ordinary_pr_files,
        )
        self.assertFalse(run_full)

        # Renaming a primary job and switching its compiler must still force full MSRV.
        renamed_mismatch = renamed_equal.replace(
            "      - uses: dtolnay/rust-toolchain@cf201f30d2291af293e25b32e435b13c42d51aaf # 1.97.1\n        with:\n          components: clippy,rust-src",
            "      - uses: dtolnay/rust-toolchain@e2a55d2ffb04f378e9626c28d38b36d230d1e12f # master\n        with:\n          toolchain: 1.99.0\n          components: clippy,rust-src",
            1,
        )
        run_full, _ = GATE.should_run_full_msrv(
            renamed_mismatch,
            self.toolchain_text,
            "pull_request",
            changed_files=self.ordinary_pr_files,
        )
        self.assertTrue(run_full)

        # Renaming a primary job and dropping its toolchain pin must fail closed.
        renamed_unpinned = renamed_equal.replace(
            "      - uses: dtolnay/rust-toolchain@cf201f30d2291af293e25b32e435b13c42d51aaf # 1.97.1\n        with:\n          components: clippy,rust-src\n",
            "",
            1,
        )
        run_full, _ = GATE.should_run_full_msrv(
            renamed_unpinned,
            self.toolchain_text,
            "pull_request",
            changed_files=self.ordinary_pr_files,
        )
        self.assertTrue(run_full)

    def test_newly_added_primary_job_is_checked(self):
        added_unpinned = (
            "\n  new-primary-lane:\n"
            "    runs-on: ubuntu-latest\n"
            "    timeout-minutes: 15\n"
            "    steps:\n"
            "      - uses: actions/checkout@fbc6f3992d24b796d5a048ff273f7fcc4a7b6c09 # v5\n"
            "        with:\n"
            "          persist-credentials: false\n"
            "      - run: cargo check -p graphql-orm --locked\n"
        )
        run_full, _ = GATE.should_run_full_msrv(
            self.ci_text + added_unpinned,
            self.toolchain_text,
            "pull_request",
            changed_files=self.ordinary_pr_files,
        )
        self.assertTrue(run_full)

        added_mismatched = (
            "\n  new-primary-lane:\n"
            "    runs-on: ubuntu-latest\n"
            "    timeout-minutes: 15\n"
            "    steps:\n"
            "      - uses: actions/checkout@fbc6f3992d24b796d5a048ff273f7fcc4a7b6c09 # v5\n"
            "        with:\n"
            "          persist-credentials: false\n"
            "      - uses: dtolnay/rust-toolchain@e2a55d2ffb04f378e9626c28d38b36d230d1e12f # master\n"
            "        with:\n"
            "          toolchain: 1.99.0\n"
            "      - run: cargo check -p graphql-orm --locked\n"
        )
        run_full, _ = GATE.should_run_full_msrv(
            self.ci_text + added_mismatched,
            self.toolchain_text,
            "pull_request",
            changed_files=self.ordinary_pr_files,
        )
        self.assertTrue(run_full)

        added_equal = (
            "\n  new-primary-lane:\n"
            "    runs-on: ubuntu-latest\n"
            "    timeout-minutes: 15\n"
            "    steps:\n"
            "      - uses: actions/checkout@fbc6f3992d24b796d5a048ff273f7fcc4a7b6c09 # v5\n"
            "        with:\n"
            "          persist-credentials: false\n"
            "      - uses: dtolnay/rust-toolchain@cf201f30d2291af293e25b32e435b13c42d51aaf # 1.97.1\n"
            "      - run: cargo check -p graphql-orm --locked\n"
        )
        run_full, _ = GATE.should_run_full_msrv(
            self.ci_text + added_equal,
            self.toolchain_text,
            "pull_request",
            changed_files=self.ordinary_pr_files,
        )
        self.assertFalse(run_full)

    def test_shared_lane_toolchains_are_checked(self):
        lane = ".github/workflows/lane-schema-export.yml"
        pin = "dtolnay/rust-toolchain@cf201f30d2291af293e25b32e435b13c42d51aaf # 1.97.1\n        with:\n"
        original = (ROOT / lane).read_text()
        self.assertIn("uses: ./" + lane, self.ci_text)
        with tempfile.TemporaryDirectory(prefix="msrv-gate-") as directory:
            root = Path(directory)
            shutil.copytree(ROOT / ".github", root / ".github")

            def run_full():
                return GATE.should_run_full_msrv(
                    self.ci_text, self.toolchain_text, "pull_request",
                    changed_files=self.ordinary_pr_files, root=root)[0]

            self.assertFalse(run_full())
            for old, new in (
                (pin, "dtolnay/rust-toolchain@e2a55d2ffb04f378e9626c28d38b36d230d1e12f # master\n"
                      "        with:\n          toolchain: 1.99.0\n"),
                ("      - uses: " + pin + "          components: rustfmt\n", ""),
                ('  CARGO_INCREMENTAL: "0"\n', '  CARGO_INCREMENTAL: "0"\n  RUSTUP_TOOLCHAIN: 1.99.0\n'),
                ("run: scripts/check-schema-export.sh", "run: cargo +1.99.0 check"),
            ):
                with self.subTest(new=new):
                    self.assertIn(old, original)
                    (root / lane).write_text(original.replace(old, new, 1))
                    self.assertTrue(run_full())
            (root / lane).unlink()
            self.assertTrue(run_full())

    def test_unchanged_toolchain_paths_allow_short_lane(self):
        for paths in (
            [],
            ["crates/graphql-orm/src/lib.rs", "docs/development/testing.md"],
        ):
            with self.subTest(paths=paths):
                run_full, _ = GATE.should_run_full_msrv(
                    self.ci_text,
                    self.toolchain_text,
                    "pull_request",
                    changed_files=paths,
                )
                self.assertFalse(run_full)

    def test_toolchain_affecting_paths_force_full_msrv(self):
        for changed in (
            ".github/workflows/ci.yml",
            ".github/actions/owned-postgres-complete/action.yml",
            "scripts/check-msrv.sh",
            "rust-toolchain.toml",
            "rust-toolchain",
            "crates/graphql-orm/rust-toolchain.toml",
            ".cargo/config.toml",
            "crates/graphql-orm/.cargo/config.toml",
        ):
            with self.subTest(changed=changed):
                run_full, _ = GATE.should_run_full_msrv(
                    self.ci_text,
                    self.toolchain_text,
                    "pull_request",
                    changed_files=["crates/graphql-orm/src/lib.rs", changed],
                )
                self.assertTrue(run_full)

    def test_unknown_diff_forces_full_msrv(self):
        run_full, _ = GATE.should_run_full_msrv(
            self.ci_text,
            self.toolchain_text,
            "pull_request",
            changed_files=None,
        )
        self.assertTrue(run_full)

        # Missing or invalid git base commit also resolves to None (unknown diff).
        self.assertIsNone(GATE.changed_files_since_base(ROOT, None))
        self.assertIsNone(GATE.changed_files_since_base(ROOT, ""))
        self.assertIsNone(
            GATE.changed_files_since_base(ROOT, "0000000000000000000000000000000000000000")
        )
        self.assertEqual(GATE.changed_files_since_base(ROOT, "HEAD"), [])

    def test_tracked_filename_as_base_fails_closed(self):
        for tracked in ("Cargo.toml", "README.md"):
            with self.subTest(tracked=tracked):
                self.assertTrue((ROOT / tracked).exists())
                changed = GATE.changed_files_since_base(ROOT, tracked)
                self.assertIsNone(changed)
                run_full, _ = GATE.should_run_full_msrv(
                    self.ci_text,
                    self.toolchain_text,
                    "pull_request",
                    changed_files=changed,
                )
                self.assertTrue(run_full)


if __name__ == "__main__":
    unittest.main()
