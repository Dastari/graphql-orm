#!/usr/bin/env python3
"""Audit compiled router crate source files against a generated notice bundle.

Compares copyright and license headers inside compiled Rust sources and native
C/C++/header/assembler sources against the notices packaged for each crate in a
generated router notice bundle. Intended to be run during router notice
refreshes so third-party file headers or embedded-license gaps are surfaced
before release.
"""
import argparse
from collections import defaultdict
import json
from pathlib import Path
import re
import subprocess
import sys

RUST_SOURCE_SUFFIXES = frozenset({'.rs', '.json', '.yaml', '.yml'})
NATIVE_SOURCE_SUFFIXES = frozenset({'.c', '.cc', '.cpp', '.cxx', '.h', '.hpp', '.inl', '.S', '.s', '.asm', '.pl'})
SOURCE_SUFFIXES = RUST_SOURCE_SUFFIXES | NATIVE_SOURCE_SUFFIXES

COPYRIGHT_RE = re.compile(
    r'(?i)(?:copyright(?:\s+\(c\)|\s+©)?|©)\s*'
    r'(?:[0-9]{4}(?:\s*[-,–]\s*(?:[0-9]{4}|present))*\s*(?:by\s+)?)?'
    r'([^\n*/;]{3,120})'
)
SKIP_HOLDER_WORDS = frozenset({
    'notice', 'holder', 'owner', 'statement', 'header', 'symbol', 'info',
    'string', 'text', 'year', 'date', 'line', 'attribution', 'license',
    'licence', 'law', 'claim', 'tag', 'field', 'above', 'below', 'following',
    'original', 'without', 'check', 'example', 'foo', 'bar', 'acme',
    'character', 'sign', 'entity', 'name', 'value', 'format',
})
SKIP_HOLDER_PHRASE_RE = re.compile(
    r'(?i)\b(?:'
    r'and\s+permission|this\s+software|is\s+retained|must\s+be|shall\s+be|'
    r'may\s+be|for\s+details|see\s+the|john\s+doe'
    r')\b|0x[0-9a-f]+|\\u\{?[0-9a-f]+\}?'
)
STOP_TOKENS = frozenset({
    'the', 'inc', 'llc', 'ltd', 'corp', 'corporation', 'and', 'for', 'all',
    'rights', 'reserved', 'authors', 'contributors', 'developers', 'project',
    'present', 'copyright', 'from', 'with', 'under', 'see', 'file',
    'files', 'part', 'code', 'based', 'derived', 'adapted', 'ported',
    'rust', 'org', 'com', 'net', 'http', 'https', 'www', 'github',
    'portions', 'modifications', 'licensed', 'permission', 'software',
})
HEADER_LICENSE_CHECKS = (
    ('Sun-FDLIBM', re.compile(r'(?i)provided that this notice\s+(?:\*|\s|//|#)*is preserved'), 'provided that this notice'),
    ('BSD', re.compile(r'(?i)Redistribution and use in source and binary forms'), 'redistribution and use in source and binary forms'),
    ('ISC', re.compile(r'(?i)Permission to use, copy, modify, and/or distribute this software'), 'permission to use, copy, modify, and/or distribute'),
    ('MIT', re.compile(r'(?i)Permission is hereby granted, free of charge'), 'permission is hereby granted, free of charge'),
    ('Apache-2.0', re.compile(r'(?i)Licensed under the Apache License, Version 2\.0'), 'apache license'),
    ('MPL', re.compile(r'(?i)Mozilla Public License'), 'mozilla public license'),
    ('GPL', re.compile(r'(?i)GNU (?:Lesser |Affero )?General Public License'), 'general public license'),
)


def collect_dep_info_files(deps_dir):
    compiled = set()
    for dfile in sorted(deps_dir.glob('*.d')):
        for line in dfile.read_text(errors='replace').splitlines():
            if ':' not in line:
                continue
            rhs = line.split(':', 1)[1].strip()
            for token in re.split(r'(?<!\\)\s+', rhs):
                token = token.replace('\\ ', ' ')
                if not token:
                    continue
                path = Path(token)
                if path.is_file():
                    compiled.add(path.resolve())
    return sorted(compiled)


def is_native_building_package(pkg):
    if pkg.get('links'):
        return True
    for target in pkg.get('targets', []):
        if 'custom-build' in (target.get('kind') or []):
            return True
    return False


def collect_package_native_files(folder):
    files = []
    for path in sorted(folder.rglob('*')):
        if '.git' in path.relative_to(folder).parts:
            continue
        if path.is_file() and path.suffix in NATIVE_SOURCE_SUFFIXES:
            files.append(path.resolve())
    return files


def scan_file_against_notices(file_path, rel_path, notice_text_lower):
    raw = file_path.read_text(errors='replace')
    uncovered_holders = []
    seen_holders = set()
    for match in COPYRIGHT_RE.finditer(raw):
        holder = re.sub(r'(?i)\.?\s*all\s+rights\s+reserved\.?$', '', match.group(1)).strip(' .,:;-/"\'`()[]{}<>\\')
        holder_lower = holder.lower()
        if len(holder) < 3:
            continue
        words = set(re.findall(r'[a-z0-9_]+', holder_lower))
        if words & SKIP_HOLDER_WORDS or SKIP_HOLDER_PHRASE_RE.search(holder_lower):
            continue
        tokens = [
            tok for tok in re.findall(r'[a-z]{3,}', holder_lower)
            if tok not in STOP_TOKENS
        ]
        if not tokens:
            continue
        if all(tok in notice_text_lower for tok in tokens[:3]):
            continue
        if holder_lower in seen_holders:
            continue
        seen_holders.add(holder_lower)
        line_start = raw.rfind('\n', 0, match.start()) + 1
        line_end = raw.find('\n', match.end())
        if line_end == -1:
            line_end = len(raw)
        uncovered_holders.append({
            'file': rel_path,
            'holder': holder,
            'line': raw[line_start:line_end].strip()[:140],
        })

    # Native files (such as zstd legacy amalgamation files) often embed license blocks
    # far past line 100, so scan the whole file for native sources and top 100 lines for Rust/data.
    license_scope = raw if file_path.suffix in NATIVE_SOURCE_SUFFIXES else '\n'.join(raw.splitlines()[:100])
    uncovered_licenses = []
    for label, pattern, bundle_needle in HEADER_LICENSE_CHECKS:
        if pattern.search(license_scope) and bundle_needle not in notice_text_lower:
            uncovered_licenses.append(label)

    return uncovered_holders, sorted(set(uncovered_licenses))


def audit_bundle(bundle_dir, metadata, deps_dir=None):
    inventory = json.loads((bundle_dir / 'inventory.json').read_text())
    pkg_meta_by_key = {
        (pkg['name'], pkg['version']): pkg
        for pkg in metadata.get('packages', [])
    }
    packages_by_key = {
        key: Path(pkg['manifest_path']).parent.resolve()
        for key, pkg in pkg_meta_by_key.items()
    }

    compiled_by_key = defaultdict(set)
    if deps_dir is not None:
        folder_items = sorted(packages_by_key.items(), key=lambda item: len(str(item[1])), reverse=True)
        for path in collect_dep_info_files(deps_dir):
            if path.suffix not in SOURCE_SUFFIXES:
                continue
            for key, folder in folder_items:
                if path.is_relative_to(folder):
                    compiled_by_key[key].add(path)
                    break
    else:
        for row in inventory.get('packages', []):
            key = (row['name'], row['version'])
            folder = packages_by_key.get(key)
            if folder is None:
                continue
            src_dir = folder / 'src'
            if src_dir.is_dir():
                for path in src_dir.rglob('*'):
                    if path.is_file() and path.suffix in SOURCE_SUFFIXES:
                        compiled_by_key[key].add(path.resolve())

    # rustc .d files do not list C/C++/assembler sources compiled by build scripts, and
    # native sources often live outside src/. Always scan native files across the whole
    # package directory for crates that link or build native code.
    for row in inventory.get('packages', []):
        key = (row['name'], row['version'])
        pkg = pkg_meta_by_key.get(key)
        folder = packages_by_key.get(key)
        if pkg is None or folder is None:
            continue
        if is_native_building_package(pkg):
            for native_path in collect_package_native_files(folder):
                compiled_by_key[key].add(native_path)

    findings = []
    for row in inventory.get('packages', []):
        key = (row['name'], row['version'])
        folder = packages_by_key.get(key)
        files = sorted(compiled_by_key.get(key, ()))
        if folder is None or not files:
            continue
        chunks = []
        for notice in row.get('notices', []):
            npath = bundle_dir / notice['path']
            if npath.is_file():
                chunks.append(npath.read_text(errors='replace'))
        notice_text_lower = '\n'.join(chunks).lower()

        pkg_holders = []
        pkg_licenses = {}
        for path in files:
            rel_path = path.relative_to(folder).as_posix()
            holders, extra_licenses = scan_file_against_notices(path, rel_path, notice_text_lower)
            pkg_holders.extend(holders)
            if extra_licenses:
                pkg_licenses[rel_path] = extra_licenses
        if pkg_holders or pkg_licenses:
            findings.append({
                'name': row['name'],
                'version': row['version'],
                'declaredLicense': row.get('declaredLicense'),
                'uncoveredLicenses': pkg_licenses,
                'uncoveredHolders': pkg_holders,
            })
    return findings


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--bundle', type=Path, required=True, help='Generated router-notices bundle directory')
    parser.add_argument('--metadata', type=Path, help='cargo metadata JSON file (defaults to running cargo metadata)')
    parser.add_argument('--deps-dir', type=Path, help='Optional target/release/deps directory with rustc .d dep-info files')
    parser.add_argument('--root', type=Path, default=Path(__file__).resolve().parents[1])
    parser.add_argument('--json', action='store_true', dest='as_json', help='Emit machine-readable JSON output')
    parser.add_argument('--fail-on-findings', action='store_true', help='Exit non-zero if any uncovered headers are reported')
    args = parser.parse_args()

    if args.metadata:
        metadata = json.loads(args.metadata.read_text())
    else:
        output = subprocess.check_output(
            [
                'cargo', 'metadata', '--format-version', '1', '--locked',
                '--filter-platform', 'x86_64-unknown-linux-gnu',
                '--features', 'graphql-orm-router/auth-agql',
            ],
            cwd=args.root,
            text=True,
        )
        metadata = json.loads(output)

    findings = audit_bundle(args.bundle, metadata, deps_dir=args.deps_dir)
    if args.as_json:
        print(json.dumps(findings, indent=2))
    else:
        print(f'Packages with uncovered source copyright/license headers: {len(findings)}')
        for item in findings:
            print(f"\n[{item['name']} {item['version']}] declared={item['declaredLicense']!r}")
            for rel, lics in sorted(item['uncoveredLicenses'].items()):
                print(f'  {rel}: uncovered license header(s) {lics}')
            for entry in item['uncoveredHolders'][:8]:
                print(f"  {entry['file']}: {entry['line']}")
            extra = len(item['uncoveredHolders']) - 8
            if extra > 0:
                print(f'  ... +{extra} more holder lines')
    if args.fail_on_findings and findings:
        return 1
    return 0


if __name__ == '__main__':
    sys.exit(main())
