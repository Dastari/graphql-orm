#!/usr/bin/env python3
"""Regression tests for scripts/check-documentation.py sealed upgrade-guide checks."""
import importlib.util
from pathlib import Path
import unittest

REPO = Path(__file__).resolve().parents[1]
spec = importlib.util.spec_from_file_location("documentation_checker", REPO / "scripts/check-documentation.py")
checker = importlib.util.module_from_spec(spec)
spec.loader.exec_module(checker)


class SealedUpgradeGuideTests(unittest.TestCase):
    def test_accepts_unreleased_and_matching_wrapped_sealed_entries(self):
        text = (
            "### Unreleased\n\n"
            "- **No action** (router 0.37.7, #1578): newer unreleased entry.\n\n"
            "### workspace-2026.12.14.2 (2026-12-14)\n\n"
            "Packages (changed in bold): `graphql-orm` 0.333.0; `graphql-orm-ai` 0.413.0; **`graphql-orm-router` 0.37.6**.\n\n"
            "- **No action** (ORM/macros 0.333.0, AI 0.413.0,\n"
            "  router 0.37.6, #1500): wrapped valid entry.\n"
        )
        errors = []
        checker.validate_sealed_upgrade_guide_entries(checker.UPGRADE_GUIDE_PATH, text, errors)
        self.assertEqual(errors, [])

    def test_rejects_single_line_and_wrapped_multiline_misfiled_sealed_entries(self):
        text = (
            "### workspace-2026.12.14.2 (2026-12-14)\n\n"
            "Packages (changed in bold): `graphql-orm` 0.333.0; `graphql-orm-ai` 0.413.0; **`graphql-orm-router` 0.37.6**.\n\n"
            "- **No action** (router 0.37.7, #1578): single-line misfiled.\n"
            "- **No action** (ORM/macros 0.333.0, AI 0.413.0,\n"
            "  router 0.999.0, #1): wrapped misfiled.\n"
        )
        errors = []
        checker.validate_sealed_upgrade_guide_entries(checker.UPGRADE_GUIDE_PATH, text, errors)
        self.assertEqual(len(errors), 2, errors)
        self.assertTrue(any("0.37.7" in e and "0.37.6" in e for e in errors), errors)
        self.assertTrue(any("0.999.0" in e and "0.37.6" in e for e in errors), errors)


if __name__ == "__main__":
    unittest.main()
