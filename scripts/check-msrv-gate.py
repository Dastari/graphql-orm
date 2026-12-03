#!/usr/bin/env python3
"""Decide whether CI's router-msrv job must run the full scripts/check-msrv.sh.

Compares the exact compiler versions installed by every primary CI job's
`dtolnay/rust-toolchain` step (and `rust-toolchain.toml`) against `router-msrv`'s
own `toolchain:` input. Fails closed (`run_full=true`) whenever any version
differs, cannot be resolved, or the event is not a pull request.
"""

import argparse
import importlib.util
from pathlib import Path
import sys
import tomllib


def load_supply_chain_module():
    path = Path(__file__).with_name("check-workflow-supply-chain.py")
    spec = importlib.util.spec_from_file_location("workflow_supply_chain", path)
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


def resolve_step_toolchain(step, supply_chain):
    target = (supply_chain.step_field(step, "uses") or "").split("#", 1)[0].strip()
    if not target.startswith("dtolnay/rust-toolchain@"):
        return None
    toolchain = supply_chain.step_field(step, "toolchain")
    if toolchain is not None:
        return toolchain.strip("'\"")
    ref = target.split("@", 1)[1]
    return supply_chain.REVIEWED_TOOLCHAIN_REFS.get(ref)


def should_run_full_msrv(ci_text, toolchain_toml_text, event_name):
    """Return `(run_full, reason)` for the given CI workflow and event."""
    if event_name != "pull_request":
        return True, f"event is {event_name!r}, running full MSRV check"

    supply_chain = load_supply_chain_module()
    all_jobs = supply_chain.jobs(ci_text)
    msrv_job = all_jobs.get("router-msrv")
    if not msrv_job:
        return True, "router-msrv job missing"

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
        if job_name == "router-msrv":
            continue
        for step in supply_chain.steps(job_text):
            uses = supply_chain.step_field(step, "uses") or ""
            if not uses.startswith("dtolnay/rust-toolchain@"):
                continue
            resolved = resolve_step_toolchain(step, supply_chain)
            if resolved is None:
                return True, f"{job_name} uses an unmapped rust-toolchain ref"
            primary_versions.add(resolved)

    if not primary_versions:
        return True, "no primary CI rust-toolchain steps found"
    if primary_versions != {msrv_version}:
        return (
            True,
            f"primary CI toolchains {sorted(primary_versions)} differ from MSRV ({msrv_version})",
        )
    return (
        False,
        f"all primary CI jobs and rust-toolchain.toml already run on MSRV {msrv_version}",
    )


def main():
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("--root", type=Path, default=Path(__file__).resolve().parents[1])
    parser.add_argument("--event", required=True, help="GitHub event name (e.g. pull_request, push)")
    parser.add_argument("--github-output", type=Path, default=None)
    args = parser.parse_args()

    ci_text = (args.root / ".github/workflows/ci.yml").read_text()
    toolchain_text = (args.root / "rust-toolchain.toml").read_text()
    run_full, reason = should_run_full_msrv(ci_text, toolchain_text, args.event)
    value = "true" if run_full else "false"
    print(f"msrv-gate: run_full={value} ({reason})")
    if args.github_output is not None:
        with args.github_output.open("a", encoding="utf-8") as handle:
            handle.write(f"run_full={value}\n")


if __name__ == "__main__":
    main()
