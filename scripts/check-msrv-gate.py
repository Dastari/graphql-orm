#!/usr/bin/env python3
"""Decide whether CI's router-msrv job must run the full scripts/check-msrv.sh.

Fails closed (`run_full=true`) when:
- the event is not `pull_request`;
- the PR's changed-file list against `--base` cannot be determined;
- the PR modifies any toolchain-affecting path (`.github/**`, `rust-toolchain*`,
  `.cargo/**`, or `scripts/**`); or
- any PR build job in `.github/workflows/ci.yml` (or `rust-toolchain.toml`)
  selects a different compiler than `router-msrv`'s recognized pin, uses an
  unresolved pin/input combination, overrides the toolchain in shell/env, or
  runs Rust/build work without a resolved toolchain pin. A job that calls a
  shared lane is judged by the called workflow.
"""

import argparse
import importlib.util
from pathlib import Path
import re
import subprocess
import tomllib

ROOT = Path(__file__).resolve().parents[1]

# Reviewed `dtolnay/rust-toolchain` commits that accept an explicit numeric
# `toolchain:` input (unlike release-branch pins in `REVIEWED_TOOLCHAIN_REFS`,
# which hardcode their compiler and ignore `toolchain:`).
INPUT_TOOLCHAIN_REFS = {
    "e2a55d2ffb04f378e9626c28d38b36d230d1e12f",
}

SHELL_TOOLCHAIN_PATTERNS = (
    re.compile(r"(?<![\w./-])rustup(?![\w-])"),
    re.compile(r"(?<![\w./-])(?:cargo|rustc)\s+\+\S+"),
    re.compile(r"(?<![\w-])RUSTUP_TOOLCHAIN(?![\w-])"),
)

BUILD_COMMAND_PATTERN = re.compile(r"(?<![\w./-])(?:cargo|rustc|rustup)(?![\w-])")

# Repository scripts run by pure-metadata PR jobs that invoke no Rust toolchain.
NON_BUILD_PR_SCRIPT_LINES = (
    re.compile(r"^(?:[A-Za-z_][A-Za-z0-9_]*=\$\()?scripts/check-ai-provider-lanes\.sh\s+--list\)?$"),
    re.compile(r'^scripts/check-package-release-policy\.sh\s+"?\$\{BASE_SHA\}"?$'),
)

RUST_ACTIONS_REQUIRING_TOOLCHAIN = {
    "Swatinem/rust-cache",
    "obi1kenobi/cargo-semver-checks-action",
}


def load_supply_chain_module():
    path = Path(__file__).with_name("check-workflow-supply-chain.py")
    spec = importlib.util.spec_from_file_location("workflow_supply_chain", path)
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


def clean_scalar(value):
    return value.split("#", 1)[0].strip().strip("'\"")


def path_affects_toolchain(path):
    """Return True when a repository-relative path can affect compiler/toolchain selection."""
    normalized = path.replace("\\", "/")
    while normalized.startswith("./"):
        normalized = normalized[2:]
    normalized = normalized.lstrip("/")
    if not normalized:
        return False
    parts = [part for part in normalized.split("/") if part]
    if not parts:
        return False
    if parts[0] in {".github", "scripts"}:
        return True
    if ".cargo" in parts:
        return True
    if any(part.startswith("rust-toolchain") for part in parts):
        return True
    return False


def changed_files_since_base(root, base_sha):
    """Return paths changed between the merge-base with `base_sha` and HEAD, or None."""
    if not base_sha or not base_sha.strip():
        return None
    base = base_sha.strip()
    try:
        verify = subprocess.run(
            ["git", "-C", str(root), "rev-parse", "--verify", "--quiet", f"{base}^{{commit}}"],
            check=False,
            capture_output=True,
        )
        if verify.returncode != 0:
            return None
        resolved_base = verify.stdout.decode("utf-8", errors="surrogateescape").strip()
        if not resolved_base:
            return None
        result = subprocess.run(
            [
                "git",
                "-C",
                str(root),
                "diff",
                "--name-only",
                "--no-renames",
                "-z",
                f"{resolved_base}...HEAD",
                "--",
            ],
            check=False,
            capture_output=True,
        )
    except OSError:
        return None
    if result.returncode != 0:
        return None
    raw = result.stdout.decode("utf-8", errors="surrogateescape")
    return [entry for entry in raw.split("\0") if entry]


def resolve_step_toolchain(step, supply_chain):
    """Resolve a `dtolnay/rust-toolchain` step only for recognized pin+input pairs."""
    target = (supply_chain.step_field(step, "uses") or "").split("#", 1)[0].strip()
    if not target.startswith("dtolnay/rust-toolchain@"):
        return None
    ref = target.split("@", 1)[1]
    raw_toolchain = supply_chain.step_field(step, "toolchain")

    if ref in supply_chain.REVIEWED_TOOLCHAIN_REFS:
        # Release-branch pins hardcode their compiler and ignore `toolchain:`.
        if raw_toolchain is not None:
            return None
        return supply_chain.REVIEWED_TOOLCHAIN_REFS[ref]

    if ref in INPUT_TOOLCHAIN_REFS:
        if raw_toolchain is None:
            return None
        value = clean_scalar(raw_toolchain)
        if not supply_chain.NUMERIC_TOOLCHAIN.fullmatch(value):
            return None
        return value

    return None


def job_is_push_only(job_text):
    match = re.search(r"(?m)^    if:[ \t]*(.+)$", job_text)
    if not match:
        return False
    condition = match[1].split("#", 1)[0].strip()
    return (
        "github.event_name == 'push'" in condition
        and "pull_request" not in condition
        and "||" not in condition
    )


def job_selects_shell_toolchain(job_text, supply_chain):
    stripped_job = supply_chain.strip_comments(job_text)
    if re.search(r"(?<![\w-])RUSTUP_TOOLCHAIN(?![\w-])", stripped_job):
        return True
    for script in supply_chain.run_scripts(job_text):
        code = supply_chain.strip_comments(script)
        if any(pattern.search(code) for pattern in SHELL_TOOLCHAIN_PATTERNS):
            return True
    return False


def job_needs_resolved_toolchain(job_text, supply_chain):
    """Return True when a PR job builds Rust or runs an unverified script/action."""
    stripped_job = supply_chain.strip_comments(job_text)
    for target, _ in supply_chain.uses_lines(stripped_job):
        action = target.split("@", 1)[0]
        if action.startswith("./") or action in RUST_ACTIONS_REQUIRING_TOOLCHAIN:
            return True

    for script in supply_chain.run_scripts(job_text):
        code = supply_chain.strip_comments(script)
        if BUILD_COMMAND_PATTERN.search(code):
            return True
        for line in code.splitlines():
            stripped = line.strip()
            if not stripped:
                continue
            if supply_chain.REPOSITORY_SCRIPT.search(stripped):
                if not any(allowed.match(stripped) for allowed in NON_BUILD_PR_SCRIPT_LINES):
                    return True
    return False


def should_run_full_msrv(ci_text, toolchain_toml_text, event_name, changed_files=None, root=ROOT):
    """Return `(run_full, reason)` for the given CI workflow, event, and PR diff."""
    if event_name != "pull_request":
        return True, f"event is {event_name!r}, running full MSRV check"

    if changed_files is None:
        return True, "could not determine PR changed files"

    toolchain_paths = sorted(path for path in changed_files if path_affects_toolchain(path))
    if toolchain_paths:
        preview = ", ".join(toolchain_paths[:5])
        suffix = f" (+{len(toolchain_paths) - 5} more)" if len(toolchain_paths) > 5 else ""
        return True, f"PR modifies toolchain-affecting paths: {preview}{suffix}"

    supply_chain = load_supply_chain_module()
    all_jobs = supply_chain.jobs(ci_text)
    msrv_job = all_jobs.get("router-msrv")
    if not msrv_job:
        return True, "router-msrv job missing"
    if job_selects_shell_toolchain(msrv_job, supply_chain):
        return True, "router-msrv selects or overrides a Rust toolchain in shell/env"

    msrv_versions = [
        resolve_step_toolchain(step, supply_chain)
        for step in supply_chain.steps(msrv_job)
        if (supply_chain.step_field(step, "uses") or "").startswith("dtolnay/rust-toolchain@")
    ]
    if not msrv_versions or any(version is None for version in msrv_versions):
        return True, "could not resolve router-msrv toolchain version"
    msrv_set = set(msrv_versions)
    if len(msrv_set) != 1:
        return True, f"router-msrv declares multiple toolchains: {sorted(msrv_set)}"
    msrv_version = next(iter(msrv_set))

    declared_channel = tomllib.loads(toolchain_toml_text)["toolchain"]["channel"]
    if declared_channel != msrv_version:
        return True, f"rust-toolchain.toml ({declared_channel}) differs from MSRV ({msrv_version})"

    primary_versions = set()
    for job_name, job_text in all_jobs.items():
        if job_name == "router-msrv" or job_is_push_only(job_text):
            continue

        called = supply_chain.called_workflow(job_text)
        if called:
            job_text = supply_chain.effective_job(root, job_text)
            if job_text is None:
                return True, f"{job_name} calls an unreadable workflow"
            # The called file's workflow-level env applies to the lane too.
            if job_selects_shell_toolchain((root / called).read_text(), supply_chain):
                return True, f"{called} selects or overrides a Rust toolchain in shell/env"

        if job_selects_shell_toolchain(job_text, supply_chain):
            return True, f"{job_name} selects or overrides a Rust toolchain in shell/env"

        job_versions = []
        for step in supply_chain.steps(job_text):
            uses = (supply_chain.step_field(step, "uses") or "").split("#", 1)[0].strip()
            if uses.startswith("dtolnay/rust-toolchain@"):
                resolved = resolve_step_toolchain(step, supply_chain)
                if resolved is None:
                    return True, f"{job_name} uses an unresolved rust-toolchain pin/input combination"
                job_versions.append(resolved)

            raw_action_toolchain = supply_chain.step_field(step, "rust-toolchain")
            if raw_action_toolchain is not None:
                action_version = clean_scalar(raw_action_toolchain)
                if not supply_chain.NUMERIC_TOOLCHAIN.fullmatch(action_version):
                    return True, f"{job_name} passes an unresolved rust-toolchain input"
                job_versions.append(action_version)

        if not job_versions:
            if job_needs_resolved_toolchain(job_text, supply_chain):
                return True, f"{job_name} runs Rust/build work without a resolved toolchain pin"
            continue

        primary_versions.update(job_versions)

    if not primary_versions:
        return True, "no primary CI rust-toolchain steps found"
    if primary_versions != {msrv_version}:
        return (
            True,
            f"primary CI toolchains {sorted(primary_versions)} differ from MSRV ({msrv_version})",
        )
    return (
        False,
        f"PR touches no toolchain-affecting paths and all checked ci.yml pins match MSRV {msrv_version}",
    )


def main():
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("--root", type=Path, default=ROOT)
    parser.add_argument("--event", required=True, help="GitHub event name (e.g. pull_request, push)")
    parser.add_argument(
        "--base",
        default=None,
        help="PR base commit SHA or ref for computing changed paths (missing/invalid fails closed)",
    )
    parser.add_argument("--github-output", type=Path, default=None)
    args = parser.parse_args()

    ci_text = (args.root / ".github/workflows/ci.yml").read_text()
    toolchain_text = (args.root / "rust-toolchain.toml").read_text()
    changed_files = (
        changed_files_since_base(args.root, args.base)
        if args.event == "pull_request"
        else []
    )
    run_full, reason = should_run_full_msrv(
        ci_text, toolchain_text, args.event, changed_files=changed_files, root=args.root
    )
    value = "true" if run_full else "false"
    print(f"msrv-gate: run_full={value} ({reason})")
    if args.github_output is not None:
        with args.github_output.open("a", encoding="utf-8") as handle:
            handle.write(f"run_full={value}\n")


if __name__ == "__main__":
    main()
