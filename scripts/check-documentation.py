#!/usr/bin/env python3
"""Validate first-party Markdown governance without third-party packages."""

from __future__ import annotations

import argparse
import hashlib
import json
from datetime import date
import re
from pathlib import Path
import subprocess
import sys
from urllib.parse import unquote


ROOT = Path(__file__).resolve().parents[1]
REQUIRED = (
    "title",
    "kind",
    "status",
    "owner",
    "last_reviewed",
    "review_by",
    "supersedes",
)
KINDS = {"architecture", "decision", "runbook", "plan", "investigation", "reference"}
STATUSES = {"draft", "active", "accepted", "superseded", "archived"}
DATE_RE = re.compile(r"^\d{4}-\d{2}-\d{2}$")
ADR_RE = re.compile(r"^docs/decisions/ADR-(\d{4})-[a-z0-9-]+\.md$")
LINK_RE = re.compile(r"(?<!!)\[[^\]]*\]\(([^)]+)\)")
FENCE_RE = re.compile(r"```.*?```|~~~.*?~~~", re.DOTALL)
HEADING_RE = re.compile(r"^ {0,3}#{1,6}\s+(.+?)\s*#*\s*$", re.MULTILINE)
STALE_PATTERNS = {
    "retired frontend path": re.compile(r"(?<![A-Za-z0-9_-])frontend/"),
    "old handoff directory": re.compile(r"\.handoffs/"),
    "old standalone checkout": re.compile(
        r"/home/[^/]+/dev/graphql-orm-(?:ai|backup|storage)(?:/|\b)"
    ),
    "old standalone repository": re.compile(
        r"https://github\.com/Dastari/graphql-orm-(?:ai|backup|storage)(?:\.git)?"
    ),
}
CONSUMER_SPECIFIC_RE = re.compile(r"\b(?:GEMA|FAME|JIM|Digitise)\b", re.IGNORECASE)
IMMUTABLE_HISTORICAL_EXCEPTIONS = {
    Path("docs/decisions/ADR-0007-seven-package-workspace-boundaries.md"),
}
UPGRADE_GUIDE_PATH = Path("docs/reference/upgrade-guide.md")
UPGRADE_GUIDE_ALIASES = {
    "orm/macros": "graphql-orm",
    "orm": "graphql-orm",
    "graphql-orm": "graphql-orm",
    "macros": "graphql-orm-macros",
    "graphql-orm-macros": "graphql-orm-macros",
    "operation catalog": "graphql-orm-operation-catalog",
    "operation catalogue": "graphql-orm-operation-catalog",
    "operation-catalog": "graphql-orm-operation-catalog",
    "catalog": "graphql-orm-operation-catalog",
    "graphql-orm-operation-catalog": "graphql-orm-operation-catalog",
    "storage": "graphql-orm-storage",
    "graphql-orm-storage": "graphql-orm-storage",
    "backup": "graphql-orm-backup",
    "graphql-orm-backup": "graphql-orm-backup",
    "ai tool profiles": "graphql-orm-ai-tool-profiles",
    "ai-tool-profiles": "graphql-orm-ai-tool-profiles",
    "tool profiles": "graphql-orm-ai-tool-profiles",
    "tool-profiles": "graphql-orm-ai-tool-profiles",
    "profiles": "graphql-orm-ai-tool-profiles",
    "graphql-orm-ai-tool-profiles": "graphql-orm-ai-tool-profiles",
    "ai": "graphql-orm-ai",
    "graphql-orm-ai": "graphql-orm-ai",
    "ai harnesses": "graphql-orm-ai-harnesses",
    "ai-harnesses": "graphql-orm-ai-harnesses",
    "harnesses": "graphql-orm-ai-harnesses",
    "graphql-orm-ai-harnesses": "graphql-orm-ai-harnesses",
    "router protocol": "graphql-orm-router-protocol",
    "router-protocol": "graphql-orm-router-protocol",
    "graphql-orm-router-protocol": "graphql-orm-router-protocol",
    "router": "graphql-orm-router",
    "graphql-orm-router": "graphql-orm-router",
}
UPGRADE_GUIDE_LABEL_VER_RE = re.compile(
    r"(?i)(?<![A-Za-z0-9_-])("
    + "|".join(sorted((re.escape(k) for k in UPGRADE_GUIDE_ALIASES), key=len, reverse=True))
    + r")\s+v?(\d+\.\d+\.\d+)\b"
)
UPGRADE_GUIDE_BULLET_RE = re.compile(
    r"(?m)^-\s+\*\*[^*]+\*\*\s*(?:\(([^)\n]+)\)|[—–-]\s*([^\n:(]+))"
)
# One pre-existing sealed section has an entry misfiled during an earlier merge;
# keep sealed history untouched while rejecting any new misfiled entries.
SEALED_UPGRADE_GUIDE_HISTORICAL_EXCEPTIONS = {
    ("workspace-2026.12.01.1", "graphql-orm", (0, 260, 0)),
}


SMB_VENDOR = Path("crates/graphql-orm-storage/vendor/smb")
SMB_VENDOR_MARKDOWN_SHA256 = {
    'README.md': '43fd7750363ee3485ed58d50c2a06542a91b7a85488edb21f361fb0a7a8a4c37',
    'docs/index.md': '7b3fa19e8e6b4ad1af4b53cf5cb3cf1f58fb75c490bf4c0cf11427c520c13594',
    'docs/parallelize.md': '3c1ee4091ec89713f1c42cbf352a9f91f1f1e361ade0aa87fe4017992308896a',
    'docs/threading_models.md': 'dff7137e32efaf65cbcfabf7aef391ede927862913b21c310809676f248fdbf0',
    'src/connection/README.md': '25bca086cc23f2812b628d5eb8ec2cf164a0fbd769b894f5b39584b0e777cf81',
    'tests/README.md': 'f73d0052681dfc4084795d7fa765d2ed7b98338033db076bfb2ed7b82f583ca9',
}

def reviewed_smb_vendor_markdown() -> set[Path]:
    """Exempt only exact upstream documents from the one reviewed backport."""
    provenance = ROOT / SMB_VENDOR / "PROVENANCE.json"
    try:
        paths = [SMB_VENDOR / name for name in SMB_VENDOR_MARKDOWN_SHA256]
        for path in [SMB_VENDOR / "PROVENANCE.json", *paths]:
            if any((ROOT / parent).is_symlink() for parent in [path, *path.parents]):
                return set()
        data = json.loads(provenance.read_text(encoding="utf-8"))
        if (data["owner"] != "graphql-orm-storage"
            or data["upstream"]["crate"] != "smb"
            or data["upstream"]["version"] != "0.10.2"
            or data["upstream"]["archive_sha256"] != "f1315ec423faffdc9715f518c5cab5660b26484df42adaa87a3325f70c73417b"
            or data["backport"]["commit"] != "f4524d032c8951cc288e1c8231ad68588583abda"
            or data["documentation_sha256"] != SMB_VENDOR_MARKDOWN_SHA256):
            return set()
        if not all(hashlib.sha256((ROOT / SMB_VENDOR / name).read_bytes()).hexdigest() == expected
                   for name, expected in SMB_VENDOR_MARKDOWN_SHA256.items()):
            return set()
        return set(paths)
    except (OSError, ValueError, KeyError, TypeError):
        return set()


def markdown_files() -> list[Path]:
    result = subprocess.run(
        [
            "git",
            "ls-files",
            "--cached",
            "--others",
            "--exclude-standard",
            "*.md",
        ],
        cwd=ROOT,
        check=True,
        capture_output=True,
        text=True,
    )
    paths = []
    vendor_markdown = reviewed_smb_vendor_markdown()
    for raw in result.stdout.splitlines():
        path = Path(raw)
        if ".agents" in path.parts or path.as_posix() == ".github/PULL_REQUEST_TEMPLATE.md":
            continue
        if path in vendor_markdown:
            continue
        if not (ROOT / path).is_file():
            continue
        paths.append(path)
    return sorted(set(paths))


def frontmatter(path: Path, text: str) -> tuple[dict[str, str], int] | None:
    lines = text.splitlines()
    if not lines or lines[0] != "---":
        return None
    try:
        closing = lines.index("---", 1)
    except ValueError:
        return None
    values: dict[str, str] = {}
    for line in lines[1:closing]:
        if not line or line[0].isspace() or ":" not in line:
            continue
        key, value = line.split(":", 1)
        values[key.strip()] = value.strip()
    return values, closing + 1


def validate_metadata(path: Path, text: str, errors: list[str]) -> dict[str, str] | None:
    parsed = frontmatter(path, text)
    if parsed is None:
        errors.append(f"{path}: missing or unterminated YAML frontmatter")
        return None
    values, _ = parsed
    for key in REQUIRED:
        if key not in values:
            errors.append(f"{path}: missing metadata key {key}")
    for key in ("title", "owner", "last_reviewed", "review_by"):
        if key in values and not values[key]:
            errors.append(f"{path}: metadata key {key} must not be empty")
    if values.get("kind") not in KINDS:
        errors.append(f"{path}: invalid kind {values.get('kind')!r}")
    if values.get("status") not in STATUSES:
        errors.append(f"{path}: invalid status {values.get('status')!r}")
    parsed_dates: dict[str, date] = {}
    for key in ("last_reviewed", "review_by"):
        value = values.get(key, "")
        if key == "review_by" and value == "none":
            continue
        if value and not DATE_RE.fullmatch(value):
            errors.append(f"{path}: {key} must be YYYY-MM-DD or review_by: none")
            continue
        if value:
            try:
                parsed_dates[key] = date.fromisoformat(value)
            except ValueError:
                errors.append(f"{path}: {key} is not a valid calendar date")
    review_by = values.get("review_by")
    if "review_by" in parsed_dates:
        if parsed_dates["review_by"] < date.today():
            errors.append(f"{path}: review_by {review_by} has expired")
        if (
            "last_reviewed" in parsed_dates
            and parsed_dates["review_by"] < parsed_dates["last_reviewed"]
        ):
            errors.append(f"{path}: review_by precedes last_reviewed")
    if values.get("status") == "archived" and review_by != "none":
        errors.append(f"{path}: archived documents must use review_by: none")
    if values.get("status") != "archived" and review_by == "none":
        errors.append(f"{path}: non-archived documents require a review date")
    if values.get("kind") == "plan" and values.get("status") == "active":
        if not re.fullmatch(r"docs/plans/active/[^/]+/README\.md", path.as_posix()):
            errors.append(f"{path}: active plans must be docs/plans/active/<initiative>/README.md")
    return values


def markdown_anchors(text: str) -> set[str]:
    without_fences = FENCE_RE.sub("", text)
    anchors: set[str] = set()
    counts: dict[str, int] = {}
    for match in HEADING_RE.finditer(without_fences):
        heading = re.sub(r"\[([^\]]+)\]\([^)]+\)", r"\1", match.group(1))
        heading = re.sub(r"<[^>]+>", "", heading).replace("`", "").lower()
        slug = re.sub(r"[^\w\- ]", "", heading)
        slug = re.sub(r"\s+", "-", slug.strip())
        count = counts.get(slug, 0)
        counts[slug] = count + 1
        anchors.add(slug if count == 0 else f"{slug}-{count}")
    anchors.update(
        match.group(1)
        for match in re.finditer(r"<(?:a\s+(?:name|id)|[^>]+\s+id)=[\"']([^\"']+)[\"']", text)
    )
    return anchors


def validate_links(path: Path, text: str, errors: list[str]) -> None:
    without_fences = FENCE_RE.sub("", text)
    for match in LINK_RE.finditer(without_fences):
        target = match.group(1).strip()
        if target.startswith("<") and target.endswith(">"):
            target = target[1:-1]
        if " " in target and not target.startswith(("http://", "https://")):
            target = target.split(" ", 1)[0]
        if target.startswith(("http://", "https://", "mailto:", "tel:")):
            continue
        destination, separator, fragment = target.partition("#")
        destination = unquote(destination.split("?", 1)[0])
        resolved = ROOT / path if not destination else (
            (ROOT / destination.lstrip("/"))
            if destination.startswith("/")
            else (ROOT / path).parent / destination
        )
        if not resolved.exists():
            errors.append(f"{path}: broken local link {match.group(1)!r}")
            continue
        if separator and fragment and resolved.is_file() and resolved.suffix.lower() == ".md":
            anchor = unquote(fragment).lower()
            if anchor not in markdown_anchors(resolved.read_text(encoding="utf-8")):
                errors.append(f"{path}: broken Markdown anchor {match.group(1)!r}")


def validate_stale_paths(path: Path, text: str, metadata: dict[str, str], errors: list[str]) -> None:
    if metadata.get("status") in {"archived", "superseded"}:
        return
    if path.name in {"CHANGELOG.md", "MIGRATION.md"} or "completed" in path.parts:
        return
    for label, pattern in STALE_PATTERNS.items():
        match = pattern.search(text)
        if match:
            line = text.count("\n", 0, match.start()) + 1
            errors.append(f"{path}:{line}: {label}: {match.group(0)!r}")


def validate_project_neutrality(
    path: Path, text: str, metadata: dict[str, str], errors: list[str]
) -> None:
    if metadata.get("status") in {"archived", "superseded"}:
        return
    if path in IMMUTABLE_HISTORICAL_EXCEPTIONS:
        return
    match = CONSUMER_SPECIFIC_RE.search(text)
    if match:
        line = text.count("\n", 0, match.start()) + 1
        errors.append(
            f"{path}:{line}: maintained documentation must use project-neutral examples"
        )


def validate_sealed_upgrade_guide_entries(path: Path, text: str, errors: list[str]) -> None:
    if path != UPGRADE_GUIDE_PATH:
        return

    def parse_semver(raw: str) -> tuple[int, int, int]:
        major, minor, patch = raw.split(".")
        return int(major), int(minor), int(patch)

    for section in re.split(r"(?m)^###\s+", text)[1:]:
        heading = section.splitlines()[0].strip()
        if not heading.startswith("workspace-"):
            continue
        packages_line = re.search(r"(?m)^Packages \(changed in bold\):\s*(.+)$", section)
        if not packages_line:
            continue
        sealed_versions = {
            name: parse_semver(ver)
            for name, ver in re.findall(r"`(graphql-orm[a-z-]*)`\s+(\d+\.\d+\.\d+)", packages_line.group(1))
        }
        for bullet in UPGRADE_GUIDE_BULLET_RE.finditer(section):
            snippet = bullet.group(1) or bullet.group(2) or ""
            for label, ver_text in UPGRADE_GUIDE_LABEL_VER_RE.findall(snippet):
                pkg = UPGRADE_GUIDE_ALIASES[label.lower()]
                if pkg not in sealed_versions:
                    continue
                entry_version = parse_semver(ver_text)
                if entry_version > sealed_versions[pkg] and (
                    heading,
                    pkg,
                    entry_version,
                ) not in SEALED_UPGRADE_GUIDE_HISTORICAL_EXCEPTIONS:
                    sealed_str = ".".join(map(str, sealed_versions[pkg]))
                    errors.append(
                        f"{path}: sealed release {heading} lists {label} {ver_text}, "
                        f"which is newer than {pkg} {sealed_str}; move it under ### Unreleased"
                    )


def validate_adrs(files: list[Path], metadata_by_path: dict[Path, dict[str, str]], base: str | None, errors: list[str]) -> None:
    numbers: dict[str, Path] = {}
    for path in files:
        match = ADR_RE.fullmatch(path.as_posix())
        metadata = metadata_by_path.get(path, {})
        if match:
            number = match.group(1)
            if number in numbers:
                errors.append(f"duplicate ADR number {number}: {numbers[number]} and {path}")
            numbers[number] = path
            if metadata.get("kind") != "decision":
                errors.append(f"{path}: ADR files must use kind: decision")
        elif path.as_posix().startswith("docs/decisions/ADR-"):
            errors.append(f"{path}: ADR filename must match ADR-NNNN-kebab-case.md")

    if not base:
        return
    changed_result = subprocess.run(
        ["git", "diff", "--name-only", f"{base}...HEAD", "--", "docs/decisions/ADR-*.md"],
        cwd=ROOT,
        check=True,
        capture_output=True,
        text=True,
    )
    for raw in changed_result.stdout.splitlines():
        path = Path(raw)
        base_result = subprocess.run(
            ["git", "show", f"{base}:{raw}"],
            cwd=ROOT,
            capture_output=True,
            text=True,
        )
        if base_result.returncode != 0:
            continue
        base_metadata = frontmatter(path, base_result.stdout)
        if base_metadata is not None and base_metadata[0].get("status") == "accepted":
            errors.append(f"{path}: accepted ADRs are immutable; add a superseding ADR")


def main() -> int:
    parser = argparse.ArgumentParser()
    parser.add_argument("--base", help="base revision used to enforce accepted ADR immutability")
    args = parser.parse_args()

    files = markdown_files()
    errors: list[str] = []
    metadata_by_path: dict[Path, dict[str, str]] = {}
    for path in files:
        text = (ROOT / path).read_text(encoding="utf-8")
        metadata = validate_metadata(path, text, errors)
        if metadata is None:
            continue
        metadata_by_path[path] = metadata
        validate_links(path, text, errors)
        validate_stale_paths(path, text, metadata, errors)
        validate_project_neutrality(path, text, metadata, errors)
        validate_sealed_upgrade_guide_entries(path, text, errors)

    validate_adrs(files, metadata_by_path, args.base, errors)
    if errors:
        print("Documentation validation failed:", file=sys.stderr)
        for error in errors:
            print(f"- {error}", file=sys.stderr)
        return 1
    print(f"Documentation validation passed for {len(files)} governed Markdown files.")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
