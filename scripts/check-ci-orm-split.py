#!/usr/bin/env python3
"""Require CI's orm job to skip exactly the tests that orm-fixtures runs.

The orm job runs the default graphql-orm suite with nextest and skips the
fixture runner tests. orm-fixtures runs those binaries separately. This check
keeps the two jobs in step, so a skip can never hide a test that no job runs:

- every excluded binary and test name pair selects a non-ignored fixture test;
- every non-ignored test in orm-fixtures is excluded from orm.
"""

import re
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
TESTS = ROOT / "crates/graphql-orm/tests"
TEST_FN = re.compile(
    r"#\[(?:tokio::)?test(?:\([^)]*\))?\]\s*((?:#\[[^\]]*\]\s*)*)(?:async\s+)?fn\s+([a-z0-9_]+)"
)
EXCLUDED_TEST = r"\(binary\(=([a-z0-9_]+)\) & test\(=([a-z0-9_:]+)\)\)"


def fail(message):
    sys.exit(f"ci-orm-split: {message}")


def job(workflow, name):
    match = re.search(rf"(?ms)^  {re.escape(name)}:\n(.*?)(?=^  [a-z][a-z0-9-]*:\n|\Z)", workflow)
    if not match:
        fail(f"job {name} is missing")
    return match[1]


def tests_of(path):
    """(name, ignored) for each test function in one integration test file."""
    return [(name, "#[ignore" in attributes) for attributes, name in TEST_FN.findall(path.read_text())]


def tests_of_binary(path):
    yield from tests_of(path)
    if path.name == "main.rs":
        # Grouped integration targets declare sibling files with `mod name;`.
        # Shared support files use #[path] and do not define fixture runner tests.
        for module in re.findall(r"(?m)^mod ([a-z0-9_]+);$", path.read_text()):
            source = path.with_name(f"{module}.rs")
            if not source.is_file():
                continue
            for name, ignored in tests_of(source):
                yield f"{module}::{name}", ignored


def main():
    workflow = (ROOT / ".github/workflows/ci.yml").read_text()
    orm = job(workflow, "orm")
    fixtures = job(workflow, "orm-fixtures")
    suite = re.search(
        r"(?m)^      - run: >-\n"
        r"          cargo nextest run -p graphql-orm -E\n"
        rf"          'not \(({EXCLUDED_TEST}(?:\s+\|\s+{EXCLUDED_TEST})*)\)'\n",
        orm,
    )
    if not suite:
        fail("orm must use a nextest exclusion filterset with exact binary and test names")
    if "cargo test -p graphql-orm --doc\n" not in orm:
        fail("orm must run doctests separately from nextest")
    skipped = re.findall(EXCLUDED_TEST, suite[1])
    runs = re.findall(r"(?m)^      - run: cargo nextest run -p graphql-orm([^\n]*)\n", fixtures)
    if not runs or any(not re.fullmatch(r" --test [a-z0-9_]+", run) for run in runs):
        fail("orm-fixtures must run each binary in a separate nextest invocation")
    binaries = [run.removeprefix(" --test ") for run in runs]
    if len(binaries) != len(set(binaries)):
        fail("orm-fixtures must run each binary once")

    targets = {path.stem: path for path in TESTS.glob("*.rs")}
    targets.update((path.parent.name, path) for path in TESTS.glob("*/main.rs"))
    expected = set()
    for binary in binaries:
        if binary not in targets:
            fail(f"orm-fixtures runs a missing test binary: {binary}")
        expected.update(
            (binary, name) for name, ignored in tests_of_binary(targets[binary]) if not ignored
        )
    if len(skipped) != len(set(skipped)):
        fail("orm repeats a fixture test exclusion")
    if set(skipped) != expected:
        fail(f"orm skips {sorted(set(skipped) ^ expected)} differently from orm-fixtures")
    print(f"CI orm split: {len(skipped)} fixture tests skipped by orm and run by orm-fixtures from {len(binaries)} binaries.")


if __name__ == "__main__":
    main()
