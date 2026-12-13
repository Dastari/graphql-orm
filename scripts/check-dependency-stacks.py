#!/usr/bin/env python3
"""Check resolved JWT and TLS stacks in workspace-owned lanes."""

from pathlib import Path
import re
import subprocess
import tomllib


ROOT = Path(__file__).resolve().parents[1]


def packages(*args):
    tree = subprocess.check_output(
        ["cargo", "tree", "--locked", "--prefix", "none", "-f", "{p}", *args],
        cwd=ROOT,
        text=True,
    )
    result = {}
    for name, version in re.findall(r"^(\S+) v(\S+)", tree, re.MULTILINE):
        result.setdefault(name, set()).add(version)
    return result


# The expected jsonwebtoken major is the workspace's single supported line. A
# coordinated move to a new major (with agql-auth and the router) must update
# JWT_MAJOR here in the same change.
JWT_MAJOR = "12."
# Upstream hive-router still pins jsonwebtoken 11.x transitively; no workspace
# crate or other dependency may pull 11.x.
HIVE_ROUTER_JWT_MAJOR = "11."


def root_lock_jwt_dependants():
    lock = tomllib.loads((ROOT / "Cargo.lock").read_text())
    versions = sorted(
        pkg["version"]
        for pkg in lock.get("package", [])
        if pkg.get("name") == "jsonwebtoken"
    )
    dependants_by_version = {version: [] for version in versions}
    for pkg in lock.get("package", []):
        for dep in pkg.get("dependencies", []):
            if dep == "jsonwebtoken" and len(versions) == 1:
                dependants_by_version[versions[0]].append(pkg["name"])
            elif dep.startswith("jsonwebtoken "):
                dep_version = dep.split(" ", 1)[1]
                dependants_by_version.setdefault(dep_version, []).append(pkg["name"])
    return versions, dependants_by_version


def check():
    errors = []
    locked, dependants_by_version = root_lock_jwt_dependants()
    primary = [version for version in locked if version.startswith(JWT_MAJOR)]
    others = [version for version in locked if not version.startswith(JWT_MAJOR)]
    if len(primary) != 1:
        errors.append(
            f"root Cargo.lock resolves primary jsonwebtoken {primary}; expected one {JWT_MAJOR}x entry"
        )
    for version in others:
        owners = sorted(set(dependants_by_version.get(version, [])))
        if not version.startswith(HIVE_ROUTER_JWT_MAJOR) or owners != ["hive-router"]:
            errors.append(
                f"root Cargo.lock resolves unexpected jsonwebtoken {version} owned by {owners}; "
                f"only hive-router may pin {HIVE_ROUTER_JWT_MAJOR}x"
            )
    for backend in ("sqlite", "postgres", "mssql", "mssql-rustls"):
        graph = packages(
            "-p", "graphql-orm", "--no-default-features", "--features",
            f"{backend},auth-agql", "-e", "normal,build,dev",
        )
        versions = graph.get("jsonwebtoken", set())
        if len(versions) != 1 or not all(version.startswith(JWT_MAJOR) for version in versions):
            errors.append(f"ORM {backend} + auth-agql resolved jsonwebtoken {sorted(versions)}; expected only {JWT_MAJOR}x")

    graph = packages(
        "-p", "graphql-orm", "--no-default-features",
        "--features", "mssql-rustls", "--target", "all",
    )
    forbidden = {"async-native-tls", "native-tls", "openssl-sys", "aws-lc-rs", "aws-lc-sys"} & graph.keys()
    if "tiberius" not in graph or "rustls" not in graph or "ring" not in graph or forbidden:
        errors.append(
            "ORM mssql-rustls must resolve Tiberius with rustls+ring and without native TLS or aws-lc "
            f"(found forbidden dependencies: {', '.join(sorted(forbidden)) or 'none'})"
        )

    graph = packages(
        "-p", "graphql-orm", "--no-default-features",
        "--features", "postgres,mssql-rustls", "--target", "all",
    )
    forbidden = {"async-native-tls", "native-tls", "openssl-sys", "aws-lc-rs", "aws-lc-sys"} & graph.keys()
    if (
        "sqlx-postgres" not in graph
        or "tiberius" not in graph
        or len(graph.get("rustls", set())) != 1
        or "ring" not in graph
        or forbidden
    ):
        errors.append(
            "ORM postgres+mssql-rustls must resolve one rustls+ring stack without native TLS or aws-lc "
            f"(found forbidden dependencies: {', '.join(sorted(forbidden)) or 'none'})"
        )

    # SQLx prefers ring over aws-lc-rs, so the opt-in must not resolve ring itself.
    graph = packages(
        "-p", "graphql-orm", "--no-default-features",
        "--features", "postgres-hybrid-tls", "-e", "normal,build", "--target", "all",
    )
    forbidden = {"async-native-tls", "native-tls", "openssl-sys", "ring"} & graph.keys()
    if (
        "sqlx-postgres" not in graph
        or "aws-lc-rs" not in graph
        or len(graph.get("rustls", set())) != 1
        or forbidden
    ):
        errors.append(
            "ORM postgres-hybrid-tls must resolve one rustls+aws-lc-rs stack without native TLS or ring "
            f"(found forbidden dependencies: {', '.join(sorted(forbidden)) or 'none'})"
        )

    fixture = "crates/graphql-orm-macros/fixtures/full-stack/Cargo.toml"
    graph = packages("--manifest-path", fixture, "--no-default-features", "--features", "sqlite")
    unexpected = {"sqlx-postgres", "rustls", "native-tls"} & graph.keys()
    if unexpected:
        errors.append(f"SQLite full-stack fixture resolved unused dependencies: {', '.join(sorted(unexpected))}")

    graph = packages("--manifest-path", fixture, "--no-default-features", "--features", "postgres")
    if (
        "sqlx-postgres" not in graph
        or "sqlx-sqlite" in graph
        or len(graph.get("rustls", set())) != 1
        or "native-tls" in graph
    ):
        errors.append("PostgreSQL full-stack fixture must resolve only the PostgreSQL driver and one rustls stack")

    graph = packages(
        "-p", "graphql-orm-ai", "--no-default-features",
        "--features", "postgres,provider-openai-core,provider-tls-ring", "-e", "normal",
    )
    if (
        "ring" not in graph
        or len(graph.get("rustls", set())) != 1
        or {"aws-lc-rs", "native-tls"} & graph.keys()
    ):
        errors.append("PostgreSQL with AI's explicit ring HTTP stack must resolve only rustls with ring")

    graph = packages(
        "-p", "graphql-orm-ai", "--no-default-features",
        "--features", "mssql-rustls", "--target", "all",
    )
    forbidden = {"async-native-tls", "native-tls", "openssl-sys", "aws-lc-rs", "aws-lc-sys"} & graph.keys()
    if "tiberius" not in graph or "rustls" not in graph or "ring" not in graph or forbidden:
        errors.append(
            "AI mssql-rustls must resolve Tiberius with rustls+ring and without native TLS or aws-lc "
            f"(found forbidden dependencies: {', '.join(sorted(forbidden)) or 'none'})"
        )

    graph = packages(
        "-p", "graphql-orm-ai-harnesses", "--no-default-features",
        "--features", "mssql-rustls", "--target", "all",
    )
    forbidden = {"async-native-tls", "native-tls", "openssl-sys", "aws-lc-rs", "aws-lc-sys"} & graph.keys()
    if "tiberius" not in graph or "rustls" not in graph or "ring" not in graph or forbidden:
        errors.append(
            "AI harnesses mssql-rustls must resolve Tiberius with rustls+ring and without native TLS or aws-lc "
            f"(found forbidden dependencies: {', '.join(sorted(forbidden)) or 'none'})"
        )

    pqc_crates = {"ml-dsa", "module-lattice", "shake", "sponge-cursor"}
    for label, tree_args in [
        ("ORM sqlite+auth-agql", ("-p", "graphql-orm", "--no-default-features", "--features", "sqlite,auth-agql")),
        ("AI sqlite", ("-p", "graphql-orm-ai", "--no-default-features", "--features", "sqlite")),
        ("AI harnesses sqlite", ("-p", "graphql-orm-ai-harnesses", "--no-default-features", "--features", "sqlite")),
        ("router default", ("-p", "graphql-orm-router")),
        ("router auth-agql", ("-p", "graphql-orm-router", "--features", "auth-agql")),
    ]:
        graph = packages(*tree_args)
        leaked = pqc_crates & graph.keys()
        if leaked:
            errors.append(
                f"{label} must keep unaudited PQC crates strictly behind the opt-in `pqc` feature "
                f"(found: {', '.join(sorted(leaked))})"
            )

    graph = packages("-p", "graphql-orm-router", "--features", "pqc")
    missing = pqc_crates - graph.keys()
    if missing:
        errors.append(
            "router `pqc` feature must resolve the ML-DSA backend crates "
            f"(missing: {', '.join(sorted(missing))})"
        )

    for error in errors:
        print(error)
    if not errors:
        print("Dependency stack checks passed")
    return bool(errors)


if __name__ == "__main__":
    raise SystemExit(check())
