#!/usr/bin/env python3
"""Validate router notice reviews and package reviewed notices/sources for release."""
import argparse
import hashlib
import json
import os
from pathlib import Path
import re
import subprocess
import tomllib
import urllib.request

REVIEWED_FORMAT_VERSION = 2
REVIEWED_TARGET = 'x86_64-unknown-linux-gnu'
REVIEWED_FEATURES = ['auth-agql']
ROUTER_PACKAGE = 'graphql-orm-router'
SHA256_RE = re.compile(r'^[0-9a-f]{64}$')
GIT_COMMIT_RE = re.compile(r'#[0-9a-f]{40}$')


def sha256(data):
    return hashlib.sha256(data).hexdigest()


def component_digest(components):
    pairs = sorted((c['name'], c['version']) for c in components)
    if len(pairs) != len(set(pairs)):
        raise ValueError('duplicate SBOM package identity')
    return sha256(json.dumps(pairs, separators=(',', ':')).encode())


def notice_file(path):
    return path.is_file() and (
        re.search(r'(?i)(^|[._-])(unlicen[cs]e|licen[cs]es?|copying|copyright|notice)([._-]|$)', path.name)
        or any(part.lower() in ('licenses', 'licences') for part in path.parts)
    ) and path.suffix.lower() not in ('.rs', '.c', '.h', '.toml', '.json', '.py')


def package_name(name, version):
    if not re.fullmatch(r'[A-Za-z0-9_-]+', name) or not re.fullmatch(r'[0-9A-Za-z.+_-]+', version):
        raise ValueError('unsafe package identity')
    return f'{name}-{version}'


def check_profile(review):
    if review.get('formatVersion') != REVIEWED_FORMAT_VERSION:
        raise ValueError('unsupported router notice review format')
    if review.get('target') != REVIEWED_TARGET or review.get('features') != REVIEWED_FEATURES:
        raise ValueError('unreviewed router artifact profile')


def collect_local_notices(folder, license_file=None):
    files = {f for f in folder.rglob('*') if notice_file(f)}
    if license_file:
        files.add(folder / license_file)
    validated = []
    for f in sorted(files):
        resolved = f.resolve()
        if f.is_symlink() or not resolved.is_relative_to(folder):
            raise ValueError(f'notice escapes package source: {f}')
        if not resolved.is_file():
            raise ValueError(f'missing declared notice file: {f}')
        validated.append(f)
    return validated


def load_router_metadata(root, target, features):
    cmd = [
        'cargo', 'metadata', '--format-version', '1', '--locked',
        '--filter-platform', target,
    ]
    if features:
        cmd.extend(['--features', ','.join(f'{ROUTER_PACKAGE}/{feature}' for feature in features)])
    output = subprocess.check_output(cmd, cwd=root, text=True)
    return json.loads(output)


def resolve_router_graph(root, metadata, lock, review):
    check_profile(review)
    root_resolved = root.resolve()
    workspace_license_path = root / 'LICENSE'
    if workspace_license_path.is_symlink() or not workspace_license_path.is_file():
        raise ValueError('missing workspace LICENSE file')
    workspace_license_sha = sha256(workspace_license_path.read_bytes())

    lock_by_nvs = {}
    for entry in lock.get('package', []):
        nvs = (entry['name'], entry['version'], entry.get('source'))
        if nvs in lock_by_nvs:
            raise ValueError(f'duplicate Cargo.lock package entry: {nvs}')
        lock_by_nvs[nvs] = entry

    packages_by_id = {}
    for package in metadata.get('packages', []):
        pid = package['id']
        if pid in packages_by_id:
            raise ValueError(f'duplicate metadata package id: {pid}')
        packages_by_id[pid] = package

    resolve = metadata.get('resolve') or {}
    nodes_by_id = {}
    for node in resolve.get('nodes', []):
        nid = node['id']
        if nid in nodes_by_id:
            raise ValueError(f'duplicate metadata resolve node: {nid}')
        nodes_by_id[nid] = node

    roots = [p for p in packages_by_id.values() if p['name'] == ROUTER_PACKAGE and p.get('source') is None]
    if len(roots) != 1:
        raise ValueError(f'expected one workspace {ROUTER_PACKAGE} package in metadata, found {len(roots)}')
    root_pkg = roots[0]
    root_folder = Path(root_pkg['manifest_path']).parent.resolve()
    if not root_folder.is_relative_to(root_resolved):
        raise ValueError('unexpected router package outside the workspace')
    if not root_pkg.get('license'):
        raise ValueError(f"missing license declaration: {(root_pkg['name'], root_pkg['version'])}")
    if (root_pkg['name'], root_pkg['version'], None) not in lock_by_nvs:
        raise ValueError(f"router package missing from Cargo.lock: {(root_pkg['name'], root_pkg['version'])}")

    root_id = root_pkg['id']
    if root_id not in nodes_by_id:
        raise ValueError('router package missing from metadata resolve graph')
    enabled_features = set(nodes_by_id[root_id].get('features', []))
    if not set(review['features']).issubset(enabled_features):
        raise ValueError('metadata does not enable required router features')

    seen = set()
    stack = [root_id]
    while stack:
        current = stack.pop()
        if current in seen:
            continue
        seen.add(current)
        for dep in nodes_by_id[current].get('deps', []):
            kinds = dep.get('dep_kinds', [])
            if kinds and all(k.get('kind') == 'dev' for k in kinds):
                continue
            dep_id = dep['pkg']
            if dep_id not in packages_by_id or dep_id not in nodes_by_id:
                raise ValueError(f'unresolved router dependency package id: {dep_id}')
            stack.append(dep_id)
    seen.remove(root_id)

    resolved_packages = {}
    for pid in seen:
        pkg = packages_by_id[pid]
        key = (pkg['name'], pkg['version'])
        if key in resolved_packages:
            raise ValueError(f'ambiguous metadata package: {key}')
        resolved_packages[key] = pkg

    lock_entries = {}
    local_notices = {}
    records = []
    for key in sorted(resolved_packages):
        pkg = resolved_packages[key]
        if not pkg.get('license'):
            raise ValueError(f'missing license declaration: {key}')
        source = pkg.get('source')
        lock_entry = lock_by_nvs.get((key[0], key[1], source))
        if lock_entry is None:
            raise ValueError(f'router dependency missing from Cargo.lock: {key}')
        folder = Path(pkg['manifest_path']).parent.resolve()
        files = collect_local_notices(folder, pkg.get('license_file'))
        local_notices[key] = files
        checksum = lock_entry.get('checksum')
        if source is None:
            if not folder.is_relative_to(root_resolved):
                raise ValueError('unexpected local package outside the workspace')
            if checksum is not None:
                raise ValueError(f'unexpected checksum on workspace package: {key}')
        elif source.startswith('registry+'):
            if not isinstance(checksum, str) or not SHA256_RE.fullmatch(checksum):
                raise ValueError(f'no locked registry archive checksum: {key}')
        elif source.startswith('git+'):
            if not GIT_COMMIT_RE.search(source):
                raise ValueError(f'unpinned git dependency source: {key}')
            if checksum is not None:
                raise ValueError(f'unexpected checksum on git package: {key}')
        else:
            raise ValueError(f'unsupported dependency source: {key}')
        lock_entries[key] = lock_entry
        record = {
            'name': key[0],
            'version': key[1],
            'source': source,
            'checksum': checksum,
            'license': pkg['license'],
            'licenseFile': pkg.get('license_file'),
        }
        if source is None:
            record['localNotices'] = [
                [str(f.relative_to(folder)), sha256(f.read_bytes())] for f in files
            ]
        records.append(record)

    payload = {
        'root': {
            'name': root_pkg['name'],
            'source': None,
            'license': root_pkg['license'],
            'licenseFile': root_pkg.get('license_file'),
            'workspaceLicenseSha256': workspace_license_sha,
        },
        'packages': records,
    }
    dependencies_sha = sha256(json.dumps(payload, separators=(',', ':'), sort_keys=True).encode())
    components = [{'name': name, 'version': version} for name, version in sorted(resolved_packages)]
    components_sha = component_digest(components)
    return {
        'rootPackage': root_pkg,
        'packages': resolved_packages,
        'lockEntries': lock_entries,
        'localNotices': local_notices,
        'dependenciesSha256': dependencies_sha,
        'componentsSha256': components_sha,
    }


def compute_review_digests(root, metadata, review):
    lock_bytes = (root / 'Cargo.lock').read_bytes()
    lock = tomllib.loads(lock_bytes.decode())
    graph = resolve_router_graph(root, metadata, lock, review)
    return graph['dependenciesSha256'], graph['componentsSha256']


def validate_review(root, metadata, review, sbom=None):
    lock_bytes = (root / 'Cargo.lock').read_bytes()
    lock = tomllib.loads(lock_bytes.decode())
    graph = resolve_router_graph(root, metadata, lock, review)
    if graph['dependenciesSha256'] != review.get('routerDependenciesSha256'):
        raise ValueError('router notice review does not cover this resolved dependency set')
    if graph['componentsSha256'] != review.get('componentsSha256'):
        raise ValueError('router notice review does not cover this component set')
    if sbom is not None:
        sbom_digest = component_digest(sbom['components'])
        if sbom_digest != graph['componentsSha256'] or sbom_digest != review['componentsSha256']:
            raise ValueError('router notice review does not cover this SBOM component set')

    resolved_packages = graph['packages']
    supplements_list = review.get('supplements')
    if not isinstance(supplements_list, list):
        raise ValueError('review supplements must be a list')
    supplements = {}
    for entry in supplements_list:
        key = (entry['name'], entry['version'])
        if key in supplements:
            raise ValueError(f'duplicate supplement review entry: {key}')
        if key not in resolved_packages:
            raise ValueError(f'stale supplement review entry: {key}')
        notices = entry.get('notices')
        if not notices:
            raise ValueError(f'supplement review entry has no notices: {key}')
        for extra in notices:
            url = extra.get('url', '')
            digest = extra.get('sha256', '')
            if not url.startswith('https://'):
                raise ValueError(f'notice/source URL must use HTTPS: {url}')
            if not isinstance(digest, str) or not SHA256_RE.fullmatch(digest):
                raise ValueError(f'invalid supplement notice sha256 for {key}: {digest}')
        supplements[key] = entry

    source_only_list = review.get('sourceOnlyNoticePackages')
    if not isinstance(source_only_list, list):
        raise ValueError('review sourceOnlyNoticePackages must be a list')
    source_only = set()
    for entry in source_only_list:
        key = (entry['name'], entry['version'])
        if key in source_only:
            raise ValueError(f'duplicate source-only notice review entry: {key}')
        if key not in resolved_packages:
            raise ValueError(f'stale source-only notice review entry: {key}')
        source_only.add(key)

    for key in sorted(resolved_packages):
        pkg = resolved_packages[key]
        package_name(*key)
        has_notice = bool(graph['localNotices'][key]) or pkg.get('source') is None or key in supplements
        if not has_notice and key not in source_only:
            raise ValueError(f'unreviewed package without notice files: {key}')
        if 'MPL-2.0' in pkg['license'] or key in source_only:
            checksum = graph['lockEntries'][key].get('checksum')
            if not checksum or not (pkg.get('source') or '').startswith('registry+'):
                raise ValueError(f'no locked registry archive checksum: {key}')

    return {
        **graph,
        'cargoLockSha256': sha256(lock_bytes),
        'supplements': supplements,
        'sourceOnly': source_only,
    }


def checked_download(url, expected):
    if not url.startswith('https://'):
        raise ValueError('notice/source URL must use HTTPS')
    with urllib.request.urlopen(url, timeout=60) as response:
        data = response.read(64 * 1024 * 1024 + 1)
    if len(data) > 64 * 1024 * 1024:
        raise ValueError(f'notice/source download exceeds 64 MiB: {url}')
    if sha256(data) != expected:
        raise ValueError(f'download digest mismatch: {url}')
    return data


def generate(root, metadata, sbom, review, output, cargo_home):
    validated = validate_review(root, metadata, review, sbom=sbom)
    packages = validated['packages']
    local_notices = validated['localNotices']
    lock_entries = validated['lockEntries']
    supplements = validated['supplements']
    source_only = validated['sourceOnly']

    output.mkdir(parents=True, exist_ok=False)
    rows = []
    downloads = {}
    for key in sorted(packages):
        p = packages[key]
        label = package_name(*key)
        folder = Path(p['manifest_path']).parent.resolve()
        notices = []
        for f in local_notices[key]:
            destination = output / 'notices' / label / f.relative_to(folder)
            destination.parent.mkdir(parents=True, exist_ok=True)
            data = f.read_bytes()
            destination.write_bytes(data)
            notices.append({'path': str(destination.relative_to(output)), 'sha256': sha256(data)})
        if p['source'] is None:
            data = (root / 'LICENSE').read_bytes()
            destination = output / 'notices' / label / 'WORKSPACE-LICENSE'
            destination.parent.mkdir(parents=True, exist_ok=True)
            destination.write_bytes(data)
            notices.append({'path': str(destination.relative_to(output)), 'sha256': sha256(data)})
        for extra in supplements.get(key, {}).get('notices', []):
            cache_key = (extra['url'], extra['sha256'])
            if cache_key not in downloads:
                downloads[cache_key] = checked_download(*cache_key)
            destination = output / 'notices' / label / ('UPSTREAM-' + extra['sha256'] + '.txt')
            destination.parent.mkdir(parents=True, exist_ok=True)
            destination.write_bytes(downloads[cache_key])
            notices.append({'path': str(destination.relative_to(output)), **extra})
        row = {
            'name': key[0],
            'version': key[1],
            'declaredLicense': p['license'],
            'source': p['source'] or 'workspace',
            'notices': notices,
        }
        if not notices:
            row['noticeDisposition'] = 'source-only evidence; designated owner review required'
        if 'MPL-2.0' in p['license'] or key in source_only:
            checksum = lock_entries[key]['checksum']
            filename = label + '.crate'
            data = None
            for cached in sorted((cargo_home / 'registry/cache').glob('*/' + filename)):
                candidate = cached.read_bytes()
                if sha256(candidate) == checksum:
                    data = candidate
                    break
            url = f'https://static.crates.io/crates/{key[0]}/{filename}'
            if data is None:
                data = checked_download(url, checksum)
            destination = output / 'sources' / filename
            destination.parent.mkdir(parents=True, exist_ok=True)
            destination.write_bytes(data)
            row['sourceArchive'] = {'path': str(destination.relative_to(output)), 'url': url, 'sha256': checksum}
        rows.append(row)
    inventory = {
        'cargoLockSha256': validated['cargoLockSha256'],
        'routerDependenciesSha256': review['routerDependenciesSha256'],
        'componentsSha256': review['componentsSha256'],
        'target': review['target'],
        'features': review['features'],
        'packages': rows,
    }
    (output / 'inventory.json').write_text(json.dumps(inventory, indent=2) + '\n')
    (output / 'README.txt').write_text(
        'Router third-party notice and source evidence\n\n'
        'The inventory retains upstream license declarations, including legacy slash expressions.\n'
        'The notices directory includes packaged, nested/native and reviewed upstream notice files.\n'
        'The sources directory includes exact Cargo.lock-checksummed published archives for MPL\n'
        'components and reviewed packages whose standalone notice files were unavailable.\n'
        'MPL source archives also retain embedded notices, including the Cynic lexer MIT notice.\n'
        'The toolchain directory retains the matching Rust standard-library copyright notices.\n'
        'Source-only notice dispositions require the designated release owner review recorded\n'
        'in the enclosing router-distribution-approval.txt; generation is not that approval.\n'
    )
    return inventory


def collect_rust_notices(sysroot, output, version):
    source = sysroot / 'share/doc/rust/COPYRIGHT-library.html'
    if not source.is_file():
        raise ValueError('matching Rust compiler installation lacks standard-library notices')
    destination = output / 'toolchain/COPYRIGHT-library.html'
    destination.parent.mkdir(parents=True, exist_ok=True)
    data = source.read_bytes()
    destination.write_bytes(data)
    (destination.parent / 'rustc-version.txt').write_text(version)
    return {'compiler': version.strip(), 'notices': [{'path': str(destination.relative_to(output)), 'sha256': sha256(data)}]}


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--check', action='store_true', help='verify the router notice review without packaging files')
    parser.add_argument('--metadata', type=Path)
    parser.add_argument('--sbom', type=Path)
    parser.add_argument('--output', type=Path)
    parser.add_argument('--rust-sysroot', type=Path)
    parser.add_argument('--root', type=Path, default=Path(__file__).resolve().parents[1])
    parser.add_argument('--review', type=Path)
    args = parser.parse_args()
    review_path = args.review or args.root / 'config/router-notice-review.v1.json'
    review = json.loads(review_path.read_text())

    if args.check:
        check_profile(review)
        metadata = (
            json.loads(args.metadata.read_text())
            if args.metadata
            else load_router_metadata(args.root, review['target'], review['features'])
        )
        sbom = json.loads(args.sbom.read_text()) if args.sbom else None
        validated = validate_review(args.root, metadata, review, sbom=sbom)
        print(
            f"Verified router notice review for {len(validated['packages'])} router dependency components "
            f"(target={review['target']}, features={','.join(review['features'])})"
        )
        return

    missing = [
        flag for flag, value in [
            ('--metadata', args.metadata),
            ('--sbom', args.sbom),
            ('--output', args.output),
            ('--rust-sysroot', args.rust_sysroot),
        ] if value is None
    ]
    if missing:
        parser.error('generation mode requires ' + ', '.join(missing))

    result = generate(
        args.root,
        json.loads(args.metadata.read_text()),
        json.loads(args.sbom.read_text()),
        review,
        args.output,
        Path(os.environ.get('CARGO_HOME', str(Path.home() / '.cargo'))),
    )
    version = subprocess.check_output([str(args.rust_sysroot / 'bin/rustc'), '--version', '--verbose'], text=True)
    result['rustToolchain'] = collect_rust_notices(args.rust_sysroot, args.output, version)
    (args.output / 'inventory.json').write_text(json.dumps(result, indent=2) + '\n')
    print(f"Packaged notice/source evidence for {len(result['packages'])} router dependency components")


if __name__ == '__main__':
    main()
