#!/usr/bin/env python3
"""Measure per-entity macro expansion size and rustc peak RSS using stable tooling.

Uses `cargo expand` for expanded line counts and `/usr/bin/time -v` (via
RUSTC_WRAPPER on the fixture crate) for peak RSS and wall time — no nightly
flags, `-Z time-passes`, or `RUSTC_BOOTSTRAP`.
"""

import argparse
import json
import os
from pathlib import Path
import re
import subprocess
import sys

ROOT = Path(__file__).resolve().parents[1]


def generate_plain_fixture(out_dir: Path, repo_root: Path, entities: int) -> int:
    """Generate N plain GraphQLEntity + GraphQLOperations structs (issue #677 shape)."""
    src = out_dir / "src"
    src.mkdir(parents=True, exist_ok=True)
    base_manifest = (
        repo_root / "crates/graphql-orm-macros/fixtures/full-stack/Cargo.toml"
    ).read_text()
    # Reuse the workspace dependency versions/features from the full-stack fixture.
    manifest = base_manifest.replace("full-stack-fixture", "macro-expansion-fixture")
    manifest = manifest.replace(
        'path = "../.."', f'path = "{repo_root}/crates/graphql-orm-macros"'
    )
    manifest = manifest.replace(
        'path = "../../../graphql-orm"', f'path = "{repo_root}/crates/graphql-orm"'
    )
    (out_dir / "Cargo.toml").write_text(manifest)

    lib_lines = [
        "use graphql_orm::prelude::*;",
        "use serde::{Deserialize, Serialize};",
        "",
    ]
    for i in range(entities):
        lib_lines.append(
            f'''/// Synthetic record {i}.
#[derive(GraphQLEntity, GraphQLOperations, Serialize, Deserialize, Clone, Debug, PartialEq)]
#[graphql(rename_fields = "PascalCase")]
#[graphql_entity(
    description = "Synthetic record {i}.",
    backend = "sqlite",
    table = "synth_records_{i}",
    plural = "SynthRecords{i}",
    schema_policy = "managed",
    keyset = "id asc",
    default_sort = "id ASC",
    index = "tenant_id,name,id"
)]
pub struct SynthRecord{i} {{
    #[primary_key]
    #[graphql_orm(auto_generated = false)]
    #[filterable(type = "string")]
    #[sortable]
    #[graphql_orm(description = "Stable identifier.")]
    pub id: String,
    #[filterable(type = "string")]
    #[sortable]
    #[graphql_orm(description = "Owner.")]
    pub tenant_id: String,
    #[filterable(type = "string")]
    #[sortable]
    #[graphql_orm(description = "Name.")]
    pub name: String,
    #[graphql_orm(description = "Description.")]
    pub description: String,
    #[filterable(type = "string")]
    #[graphql_orm(description = "Optional group.")]
    pub group_id: Option<String>,
    #[filterable(type = "string")]
    #[graphql_orm(default = "'Active'")]
    #[graphql_orm(description = "State.")]
    pub state: String,
    #[graphql_orm(default = "''")]
    #[graphql_orm(description = "Reason.")]
    pub state_reason: String,
    #[graphql_orm(description = "Publisher.")]
    pub publisher: String,
    #[graphql_orm(description = "Kind.")]
    pub kind: String,
    #[filterable(type = "number")]
    #[graphql_orm(description = "Format version.")]
    pub schema_version: i32,
    #[graphql_orm(description = "Editor.")]
    pub updated_by: String,
    #[graphql_orm(description = "Payload.")]
    pub payload_json: String,
    #[graphql_orm(description = "Size.")]
    pub size_bytes: i64,
    #[graphql_orm(description = "Created, epoch seconds.")]
    pub created_at: i64,
    #[filterable(type = "number")]
    #[sortable]
    #[graphql_orm(description = "Changed, epoch seconds.")]
    pub changed_at: i64,
}}
'''
        )
    text = "\n".join(lib_lines) + "\n"
    (src / "lib.rs").write_text(text)
    return len(text.splitlines())


def generate_full_stack_fixture(out_dir: Path, repo_root: Path, entities: int) -> int:
    """Generate N SimpleObject + GraphQLRelations + GraphQLOperations structs."""
    script = ROOT / "scripts/generate-compile-memory-fixture.py"
    subprocess.run(
        [sys.executable, str(script), str(out_dir), "--entities", str(entities)],
        check=True,
    )
    manifest_path = out_dir / "Cargo.toml"
    manifest = manifest_path.read_text()
    manifest = manifest.replace("compile-memory-fixture", "macro-expansion-fixture")
    manifest = manifest.replace(str(ROOT), str(repo_root))
    manifest_path.write_text(manifest)
    return sum(
        len(path.read_text().splitlines()) for path in (out_dir / "src").glob("*.rs")
    )


def generate_write_modes_fixture(out_dir: Path, repo_root: Path, entities: int) -> int:
    """Generate N entities exercising upsert, CAS, append-only, composite keys, derived_scalar, and federation_key."""
    src = out_dir / "src"
    src.mkdir(parents=True, exist_ok=True)
    base_manifest = (
        repo_root / "crates/graphql-orm-macros/fixtures/full-stack/Cargo.toml"
    ).read_text()
    manifest = base_manifest.replace("full-stack-fixture", "macro-expansion-fixture")
    manifest = manifest.replace(
        'path = "../.."', f'path = "{repo_root}/crates/graphql-orm-macros"'
    )
    manifest = manifest.replace(
        'path = "../../../graphql-orm"', f'path = "{repo_root}/crates/graphql-orm"'
    )
    (out_dir / "Cargo.toml").write_text(manifest)

    lib_lines = [
        "use graphql_orm::prelude::*;",
        "use serde::{Deserialize, Serialize};",
        "",
    ]
    for i in range(entities):
        kind = i % 4
        if kind == 0:
            lib_lines.append(
                f'''/// Upsert + CAS + derived_scalar + federation_key record {i}.
#[derive(GraphQLEntity, GraphQLOperations, Serialize, Deserialize, Clone, Debug, PartialEq)]
#[graphql(rename_fields = "PascalCase")]
#[graphql_entity(
    description = "Upsert CAS record {i}.",
    backend = "sqlite",
    table = "upsert_cas_records_{i}",
    plural = "UpsertCasRecords{i}",
    schema_policy = "managed",
    unique_composite = "tenant_id,code",
    upsert = "tenant_id,code",
    federation_key,
    keyset = "id asc",
    default_sort = "id ASC"
)]
#[graphql_orm(derived_scalar(
    name = "tier",
    expression = "CASE WHEN score >= 100 THEN 'high' ELSE 'low' END",
    description = "Score tier."
))]
pub struct UpsertCasRecord{i} {{
    #[primary_key]
    #[graphql_orm(auto_generated = false)]
    #[filterable(type = "string")]
    #[sortable]
    pub id: String,
    #[filterable(type = "string")]
    #[sortable]
    pub tenant_id: String,
    #[filterable(type = "string")]
    #[sortable]
    pub code: String,
    #[filterable(type = "string")]
    pub title: String,
    #[filterable(type = "number")]
    #[sortable]
    pub score: i64,
    #[filterable(type = "string")]
    pub status: String,
    #[graphql_orm(version = "managed", default = "0")]
    #[sortable]
    pub version: i64,
    pub updated_at: i64,
}}
'''
            )
        elif kind == 1:
            lib_lines.append(
                f'''/// Append-only record {i}.
#[derive(GraphQLEntity, GraphQLOperations, Serialize, Deserialize, Clone, Debug, PartialEq)]
#[graphql(rename_fields = "PascalCase")]
#[graphql_entity(
    description = "Append-only log {i}.",
    backend = "sqlite",
    table = "append_logs_{i}",
    plural = "AppendLogs{i}",
    schema_policy = "managed",
    append_only = true,
    federation_key,
    keyset = "id asc",
    default_sort = "id ASC"
)]
pub struct AppendLog{i} {{
    #[primary_key]
    #[graphql_orm(auto_generated = false)]
    #[filterable(type = "string")]
    #[sortable]
    pub id: String,
    #[filterable(type = "string")]
    #[sortable]
    pub tenant_id: String,
    #[filterable(type = "string")]
    pub event_type: String,
    pub payload: String,
    #[filterable(type = "number")]
    #[sortable]
    pub created_at: i64,
}}
'''
            )
        elif kind == 2:
            lib_lines.append(
                f'''/// Composite-key mutable record {i}.
#[derive(GraphQLEntity, GraphQLOperations, Serialize, Deserialize, Clone, Debug, PartialEq)]
#[graphql(rename_fields = "PascalCase")]
#[graphql_entity(
    description = "Composite item {i}.",
    backend = "sqlite",
    table = "composite_items_{i}",
    plural = "CompositeItems{i}",
    schema_policy = "managed",
    repository_mutations = true,
    upsert = "partition_key,item_key",
    keyset = "partition_key asc, item_key asc"
)]
pub struct CompositeItem{i} {{
    #[primary_key]
    #[graphql_orm(auto_generated = false)]
    #[filterable(type = "string")]
    #[sortable]
    pub partition_key: String,
    #[primary_key]
    #[graphql_orm(auto_generated = false)]
    #[filterable(type = "string")]
    #[sortable]
    pub item_key: String,
    #[filterable(type = "string")]
    pub title: String,
    #[filterable(type = "number")]
    pub quantity: i64,
    #[filterable(type = "boolean")]
    pub active: bool,
    pub updated_at: i64,
}}
'''
            )
        else:
            lib_lines.append(
                f'''/// Composite-key append-only record {i}.
#[derive(GraphQLEntity, GraphQLOperations, Serialize, Deserialize, Clone, Debug, PartialEq)]
#[graphql(rename_fields = "PascalCase")]
#[graphql_entity(
    description = "Composite event {i}.",
    backend = "sqlite",
    table = "composite_events_{i}",
    plural = "CompositeEvents{i}",
    schema_policy = "managed",
    append_only = true,
    keyset = "partition_key asc, seq_no asc"
)]
pub struct CompositeEvent{i} {{
    #[primary_key]
    #[graphql_orm(auto_generated = false)]
    #[filterable(type = "string")]
    #[sortable]
    pub partition_key: String,
    #[primary_key]
    #[graphql_orm(auto_generated = false)]
    #[filterable(type = "number")]
    #[sortable]
    pub seq_no: i64,
    #[filterable(type = "string")]
    pub event_type: String,
    pub payload: String,
    pub created_at: i64,
}}
'''
            )
    text = "\n".join(lib_lines) + "\n"
    (src / "lib.rs").write_text(text)
    return len(text.splitlines())


def parse_time_v(text: str) -> dict:
    def find(pattern: str, default: float = 0.0) -> float:
        m = re.search(pattern, text)
        return float(m.group(1)) if m else default

    rss_kib = int(find(r"Maximum resident set size \(kbytes\):\s*(\d+)", 0))
    user_s = find(r"User time \(seconds\):\s*([0-9.]+)")
    sys_s = find(r"System time \(seconds\):\s*([0-9.]+)")
    wall_m = re.search(r"Elapsed \(wall clock\) time.*:\s*(?:(\d+):)?(\d+):([0-9.]+)", text)
    if wall_m:
        hours = int(wall_m.group(1) or 0)
        mins = int(wall_m.group(2))
        secs = float(wall_m.group(3))
        wall_s = hours * 3600 + mins * 60 + secs
    else:
        wall_s = 0.0
    return {
        "peak_rss_kib": rss_kib,
        "peak_rss_mib": round(rss_kib / 1024.0, 1),
        "user_seconds": round(user_s, 2),
        "sys_seconds": round(sys_s, 2),
        "wall_seconds": round(wall_s, 2),
    }


def run_measurement(options: argparse.Namespace) -> None:
    repo_root = options.repo_root.resolve()
    work = options.run.resolve()
    work.mkdir(parents=True, exist_ok=True)
    fixture_dir = work / "fixture"
    if options.shape == "plain":
        source_lines = generate_plain_fixture(fixture_dir, repo_root, options.entities)
    elif options.shape == "write-modes":
        source_lines = generate_write_modes_fixture(
            fixture_dir, repo_root, options.entities
        )
    else:
        source_lines = generate_full_stack_fixture(
            fixture_dir, repo_root, options.entities
        )

    target_dir = (options.build_target or work / "target").resolve()
    env = dict(
        os.environ,
        CARGO_BUILD_JOBS="1",
        CARGO_INCREMENTAL="0",
        CARGO_PROFILE_DEV_DEBUG=options.debug,
        CARGO_TARGET_DIR=str(target_dir),
    )
    env.pop("RUSTC_BOOTSTRAP", None)
    manifest = str(fixture_dir / "Cargo.toml")

    # 1. Measure rustc peak RSS & wall time using `/usr/bin/time -v` wrapper.
    time_log = work / "rustc.time"
    compile_env = dict(
        env,
        RUSTC_WRAPPER=str(Path(__file__).resolve()),
        MACRO_EXPANSION_TIME_LOG=str(time_log),
    )
    (fixture_dir / "src/lib.rs").touch()
    subprocess.run(
        [
            "cargo",
            "rustc",
            "--manifest-path",
            manifest,
            "--lib",
            "-j",
            "1",
            "--no-default-features",
            "--features",
            "sqlite",
        ],
        env=compile_env,
        check=True,
    )
    timing = parse_time_v(time_log.read_text())

    # 2. Measure expanded Rust lines with `cargo expand`.
    expand_env = dict(env)
    expand_env.pop("RUSTC_WRAPPER", None)
    expanded_path = work / "expanded.rs"
    with expanded_path.open("w") as out:
        subprocess.run(
            [
                "cargo",
                "expand",
                "--manifest-path",
                manifest,
                "--lib",
                "--no-default-features",
                "--features",
                "sqlite",
            ],
            env=expand_env,
            stdout=out,
            check=True,
        )
    expanded_text = expanded_path.read_text()
    expanded_lines = len(expanded_text.splitlines())
    async_fn_count = len(re.findall(r"\basync\s+fn\b", expanded_text))
    input_type_impls = len(re.findall(r"\bimpl\b.*\bInputType\s+for\b", expanded_text))
    output_type_impls = len(re.findall(r"\bimpl\b.*\bOutputType\s+for\b", expanded_text))

    summary = {
        "shape": options.shape,
        "entities": options.entities,
        "source_lines": source_lines,
        "expanded_lines": expanded_lines,
        "expanded_lines_per_entity": round(expanded_lines / options.entities, 1),
        "async_fn_count": async_fn_count,
        "async_fn_per_entity": round(async_fn_count / options.entities, 1),
        "input_type_impls": input_type_impls,
        "output_type_impls": output_type_impls,
        **timing,
        "peak_rss_mib_per_entity": round(timing["peak_rss_mib"] / options.entities, 1),
    }
    (work / "summary.json").write_text(json.dumps(summary, indent=2) + "\n")
    print(json.dumps(summary, indent=2), flush=True)


def main() -> None:
    if len(sys.argv) > 1 and sys.argv[1] in ("--run", "--help", "-h"):
        parser = argparse.ArgumentParser(description=__doc__)
        parser.add_argument("--run", type=Path, required=True, metavar="DIRECTORY")
        parser.add_argument("--entities", type=int, default=16)
        parser.add_argument(
            "--shape",
            choices=("plain", "full-stack", "write-modes"),
            default="plain",
        )
        parser.add_argument("--repo-root", type=Path, default=ROOT)
        parser.add_argument("--build-target", type=Path)
        parser.add_argument("--debug", default="0")
        run_measurement(parser.parse_args())
        return

    # RUSTC_WRAPPER mode: time only the fixture crate's rustc invocation.
    args = sys.argv[1:]
    crate = args[args.index("--crate-name") + 1] if "--crate-name" in args else None
    if crate == "macro_expansion_fixture":
        output = Path(os.environ["MACRO_EXPANSION_TIME_LOG"])
        output.parent.mkdir(parents=True, exist_ok=True)
        args = ["/usr/bin/time", "-v", "-o", str(output), *args]
    sys.exit(subprocess.call(args, close_fds=False))


if __name__ == "__main__":
    main()
