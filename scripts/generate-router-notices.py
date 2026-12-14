#!/usr/bin/env python3
"""Validate, refresh, and package reviewed router notices/sources for release."""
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
LICENSE_NAME_RE = re.compile(
    r'(?i)(?:^|[._ -])('
    r'unlicen[cs]e|licen[cs]es?\d*|copying\d*|'
    r'gpl(?:v?\d+(?:\.\d+)?)?|lgpl(?:v?\d+(?:\.\d+)?)?|agpl(?:v?\d+(?:\.\d+)?)?|mpl(?:v?\d+(?:\.\d+)?)?|'
    r'eula'
    r')(?:[._ -]|$)'
)
NOTICE_WORD_RE = re.compile(r'(?i)(?:^|[._ -])(copyrights?|notices?)(?:[._ -]|$)')
NON_OWN_LICENSE_RE = re.compile(
    r'(?i)(?:^|[._ -])(?:(?:third|3rd)[._ -]?party|dependenc(?:y|ies)|bundled|header)(?:[._ -]|$)'
)
THIRD_PARTY_NOTICE_RE = re.compile(
    r'(?i)^(?:third|3rd)[._ -]?party[._ -]?(?:notices?|licen[cs]es?|copyrights?|attributions?|acknowledge?ments?)$'
)
DOC_NOTICE_STEM_RE = re.compile(
    r'(?i)^(?:authors|patents?|acknowledge?ments?|credits?|contributors?|attributions?|legal|(?:third|3rd)[._ -]?party)$'
)
DOC_NOTICE_SUFFIXES = frozenset({'', '.md', '.txt', '.rst'})
LICENSE_DIRS = frozenset({'licenses', 'licences'})
NOTICE_DIRS = frozenset({'licenses', 'licences', 'notices'})
NON_NOTICE_SUFFIXES = frozenset({'.rs', '.c', '.h', '.toml', '.json', '.py', '.sh'})
NON_CARGO_MANIFEST_FILES = frozenset({
    'package.json',
    'package-lock.json',
    'npm-shrinkwrap.json',
    'yarn.lock',
    'pnpm-lock.yaml',
    'bun.lock',
    'bun.lockb',
})
BUILD_SCRIPT_FETCH_TOOLS = frozenset({
    'npm', 'npx', 'yarn', 'pnpm', 'bun', 'corepack',
    'pip', 'pip3', 'uv', 'poetry', 'gem', 'bundle',
    'curl', 'wget', 'git', 'gh', 'fetch', 'aria2c',
    'powershell', 'pwsh', 'invoke-webrequest', 'bitsadmin',
})
NETWORK_BUILD_DEPS = frozenset({
    'reqwest', 'ureq', 'curl', 'minreq', 'attohttpc', 'isahc',
    'hyper', 'surf', 'http_req', 'git2', 'gix',
})
COMMAND_NEW_LITERAL_RE = re.compile(r'Command::new\s*\(\s*(?:r#*)?"([^"\n]+)"')
TOOL_STRING_LITERAL_RE = re.compile(
    r'(?i)"(?:[^"\n]*/)?(' + '|'.join(sorted(BUILD_SCRIPT_FETCH_TOOLS)) + r')(?:\.(?:exe|cmd|bat))?"'
)
BUILD_SCRIPT_NETWORK_API_RE = re.compile(
    r'\b(TcpStream::connect|reqwest::|ureq::|curl::|minreq::|attohttpc::|isahc::|git2::|gix::)'
)
MOD_DECL_RE = re.compile(
    r'((?:#\s*\[[^\]]*\]\s*)*)(?:pub(?:\s*\([^)]*\))?\s+)?mod\s+([A-Za-z_][A-Za-z0-9_]*)\s*;'
)
PATH_ATTR_RE = re.compile(r'\bpath\s*=\s*(?:r(#*)"([^"\n]*)"\1|"([^"\n]*)")')
INCLUDE_MACRO_RE = re.compile(r'\binclude!\s*\(\s*(?:r(#*)"([^"\n]*)"\1|"([^"\n]*)")\s*\)')
CARGO_TREE_LINE_RE = re.compile(
    r'^([A-Za-z0-9_-]+) v([0-9A-Za-z.+_-]+)(?:\s+[^|]*)?\s*\|\s*(.*?)(?:\s+\(\*\))?$'
)


def sha256(data):
    return hashlib.sha256(data).hexdigest()


def component_digest(components):
    pairs = sorted((c['name'], c['version']) for c in components)
    if len(pairs) != len(set(pairs)):
        raise ValueError('duplicate SBOM package identity')
    return sha256(json.dumps(pairs, separators=(',', ':')).encode())


def dependencies_digest(root_record, package_records):
    payload = {'root': root_record, 'packages': package_records}
    return sha256(json.dumps(payload, separators=(',', ':'), sort_keys=True).encode())


def notice_file(path, rel_path=None):
    rel = rel_path if rel_path is not None else path
    suffix = path.suffix.lower()
    if suffix in NON_NOTICE_SUFFIXES:
        return False
    if not (path.is_file() or path.is_symlink()):
        return False
    return bool(
        LICENSE_NAME_RE.search(path.name)
        or NOTICE_WORD_RE.search(path.name)
        or THIRD_PARTY_NOTICE_RE.fullmatch(path.stem)
        or (suffix in DOC_NOTICE_SUFFIXES and DOC_NOTICE_STEM_RE.fullmatch(path.stem))
        or any(part.lower() in NOTICE_DIRS for part in rel.parts[:-1])
    )


def license_text_file(path, folder, license_file=None):
    if license_file and path.resolve() == (folder / license_file).resolve():
        return True
    rel = path.relative_to(folder)
    if rel.suffix.lower() == '.csv':
        return False
    if len(rel.parts) == 1:
        return bool(
            LICENSE_NAME_RE.search(rel.name)
            and not NON_OWN_LICENSE_RE.search(rel.name)
            and not THIRD_PARTY_NOTICE_RE.fullmatch(rel.stem)
        )
    if len(rel.parts) == 2 and rel.parts[0].lower() in LICENSE_DIRS:
        return not (
            NOTICE_WORD_RE.search(rel.name)
            or NON_OWN_LICENSE_RE.search(rel.name)
            or THIRD_PARTY_NOTICE_RE.fullmatch(rel.stem)
            or DOC_NOTICE_STEM_RE.fullmatch(rel.stem)
        )
    return False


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
    files = set()
    for dirpath, dirnames, filenames in os.walk(folder, followlinks=False):
        dp = Path(dirpath)
        for dirname in sorted(dirnames):
            dpath = dp / dirname
            if dpath.is_symlink():
                raise ValueError(f'symlinked directory in package source: {dpath}')
        dirnames[:] = [d for d in dirnames if d != '.git']
        for filename in filenames:
            fpath = dp / filename
            rel = fpath.relative_to(folder)
            if notice_file(fpath, rel):
                files.add(fpath)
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


def strip_rust_comments(text):
    out = []
    i = 0
    n = len(text)
    while i < n:
        ch = text[i]
        # Line comment: preserve newline.
        if ch == '/' and i + 1 < n and text[i + 1] == '/':
            out.append(' ')
            i += 2
            while i < n and text[i] != '\n':
                i += 1
            continue
        # Nested block comment.
        if ch == '/' and i + 1 < n and text[i + 1] == '*':
            out.append(' ')
            i += 2
            depth = 1
            while i < n and depth > 0:
                if text[i] == '/' and i + 1 < n and text[i + 1] == '*':
                    depth += 1
                    i += 2
                elif text[i] == '*' and i + 1 < n and text[i + 1] == '/':
                    depth -= 1
                    i += 2
                else:
                    i += 1
            continue
        # Raw string / byte-raw / c-raw string literals: r"...", r#"..."#, br#"..."#, cr#"..."#.
        if ch in ('r', 'b', 'c') and (i == 0 or not (text[i - 1].isalnum() or text[i - 1] == '_')):
            r_idx = i if ch == 'r' else (i + 1 if i + 1 < n and text[i + 1] == 'r' else -1)
            if r_idx != -1:
                j = r_idx + 1
                while j < n and text[j] == '#':
                    j += 1
                if j < n and text[j] == '"':
                    hashes = j - (r_idx + 1)
                    end_delim = '"' + ('#' * hashes)
                    end = text.find(end_delim, j + 1)
                    if end == -1:
                        out.append(text[i:])
                        break
                    end += len(end_delim)
                    out.append(text[i:end])
                    i = end
                    continue
        # Normal / byte / c string literal.
        if ch == '"':
            j = i + 1
            while j < n:
                if text[j] == '\\':
                    j += 2
                    continue
                if text[j] == '"':
                    j += 1
                    break
                j += 1
            out.append(text[i:j])
            i = j
            continue
        # Char / byte-char literal (while leaving Rust lifetimes like 'a or 'static untouched).
        if ch == "'":
            if i + 1 < n and text[i + 1] == '\\':
                j = i + 2
                if j < n and text[j] == 'u' and j + 1 < n and text[j + 1] == '{':
                    close_brace = text.find('}', j + 2)
                    if close_brace != -1 and close_brace + 1 < n and text[close_brace + 1] == "'":
                        out.append(text[i:close_brace + 2])
                        i = close_brace + 2
                        continue
                elif j < n and text[j] == 'x' and j + 3 < n and text[j + 3] == "'":
                    out.append(text[i:j + 4])
                    i = j + 4
                    continue
                elif j + 1 < n and text[j + 1] == "'":
                    out.append(text[i:j + 2])
                    i = j + 2
                    continue
            elif i + 2 < n and text[i + 1] not in ("'", '\n', '\r') and text[i + 2] == "'":
                out.append(text[i:i + 3])
                i += 3
                continue
        out.append(ch)
        i += 1
    return ''.join(out)


def _validate_contained_path(folder, candidate, label):
    # Check each intermediate path component within folder for symlinks before resolving.
    try:
        resolved = candidate.resolve()
    except OSError as exc:
        raise ValueError(f'{label} cannot be resolved: {candidate}') from exc
    if not resolved.is_relative_to(folder):
        raise ValueError(f'{label} escapes package source: {candidate}')
    cur = folder
    for part in resolved.relative_to(folder).parts:
        cur = cur / part
        if cur.is_symlink():
            raise ValueError(f'{label} traverses symlink: {cur}')
    if candidate.is_symlink():
        raise ValueError(f'{label} is a symlink: {candidate}')
    return resolved


def collect_build_script_files(folder, targets):
    files = set()
    worklist = []
    visited = set()

    def enqueue(path, is_crate_root=False):
        resolved = _validate_contained_path(folder, path, 'build script helper')
        if not resolved.is_file():
            return
        files.add(resolved)
        key = (resolved, is_crate_root)
        if key not in visited:
            visited.add(key)
            worklist.append((resolved, is_crate_root))

    for target in targets or []:
        if 'custom-build' not in (target.get('kind') or []):
            continue
        src_path = Path(target['src_path'])
        resolved = _validate_contained_path(folder, src_path, 'build script')
        if not resolved.is_file():
            raise ValueError(f'missing declared build script: {src_path}')
        enqueue(resolved, is_crate_root=True)
        scan_dir = resolved.parent if resolved.parent != folder else folder / 'build'
        if scan_dir.is_dir():
            if scan_dir.is_symlink():
                raise ValueError(f'symlinked directory in build script source: {scan_dir}')
            for dirpath, dirnames, filenames in os.walk(scan_dir, followlinks=False):
                dp = Path(dirpath)
                for dirname in sorted(dirnames):
                    if (dp / dirname).is_symlink():
                        raise ValueError(f'symlinked directory in build script source: {dp / dirname}')
                dirnames[:] = [d for d in dirnames if d != '.git']
                for filename in filenames:
                    if not filename.endswith('.rs'):
                        continue
                    enqueue(dp / filename, is_crate_root=False)

    while worklist:
        current, is_crate_root = worklist.pop()
        code = strip_rust_comments(current.read_text(errors='replace'))
        base_dir = current.parent if (is_crate_root or current.name == 'mod.rs') else current.parent / current.stem
        for match in MOD_DECL_RE.finditer(code):
            attrs = match.group(1) or ''
            mod_name = match.group(2)
            path_matches = list(PATH_ATTR_RE.finditer(attrs))
            if path_matches:
                for pmatch in path_matches:
                    rel_str = pmatch.group(2) if pmatch.group(2) is not None else pmatch.group(3)
                    cand = base_dir / rel_str
                    resolved = _validate_contained_path(folder, cand, 'build script #[path] helper')
                    if resolved.is_file():
                        enqueue(resolved, is_crate_root=False)
                    elif base_dir != current.parent:
                        alt = current.parent / rel_str
                        alt_resolved = _validate_contained_path(folder, alt, 'build script #[path] helper')
                        if alt_resolved.is_file():
                            enqueue(alt_resolved, is_crate_root=False)
            else:
                for cand in (base_dir / f'{mod_name}.rs', base_dir / mod_name / 'mod.rs'):
                    resolved = _validate_contained_path(folder, cand, 'build script mod helper')
                    if resolved.is_file():
                        enqueue(resolved, is_crate_root=False)
        for match in INCLUDE_MACRO_RE.finditer(code):
            rel_str = match.group(2) if match.group(2) is not None else match.group(3)
            cand = current.parent / rel_str
            resolved = _validate_contained_path(folder, cand, 'build script include! helper')
            if resolved.is_file():
                enqueue(resolved, is_crate_root=False)

    return sorted(files)


def scan_non_cargo_build_inputs(folder, pkg, build_dep_names):
    manifests = []
    for dirpath, dirnames, filenames in os.walk(folder, followlinks=False):
        dp = Path(dirpath)
        for dirname in sorted(dirnames):
            if (dp / dirname).is_symlink():
                raise ValueError(f'symlinked directory in package source: {dp / dirname}')
        dirnames[:] = [d for d in dirnames if d != '.git']
        for filename in filenames:
            if filename.lower() in NON_CARGO_MANIFEST_FILES:
                fpath = dp / filename
                resolved = fpath.resolve()
                if fpath.is_symlink() or not resolved.is_relative_to(folder):
                    raise ValueError(f'manifest escapes package source: {fpath}')
                manifests.append(fpath.relative_to(folder).as_posix())
    signals = set()
    for dep_name in sorted(NETWORK_BUILD_DEPS.intersection(build_dep_names or ())):
        signals.add(f'build-dependency: {dep_name}')
    for script_file in collect_build_script_files(folder, pkg.get('targets')):
        rel = script_file.relative_to(folder).as_posix()
        code = strip_rust_comments(script_file.read_text(errors='replace'))
        direct_tools = set()
        for match in COMMAND_NEW_LITERAL_RE.finditer(code):
            cmd_arg = match.group(1)
            base = re.sub(r'\.(?:exe|cmd|bat)$', '', cmd_arg.replace('\\', '/').rsplit('/', 1)[-1].lower())
            if base in BUILD_SCRIPT_FETCH_TOOLS:
                direct_tools.add(base)
                signals.add(f'{rel}: Command::new("{cmd_arg}")')
        if 'Command::new' in code:
            for match in TOOL_STRING_LITERAL_RE.finditer(code):
                tool = match.group(1).lower()
                if tool not in direct_tools:
                    signals.add(f'{rel}: tool literal {match.group(0)} with Command::new')
        for match in BUILD_SCRIPT_NETWORK_API_RE.finditer(code):
            signals.add(f'{rel}: {match.group(1)}')
    manifests.sort()
    sorted_signals = sorted(signals)
    if not manifests and not sorted_signals:
        return None
    return {'manifests': manifests, 'buildScriptSignals': sorted_signals}


def collect_build_scripts(folder, targets):
    scripts = []
    for target in targets or []:
        if 'custom-build' not in (target.get('kind') or []):
            continue
        src_path = Path(target['src_path'])
        resolved = src_path.resolve()
        if src_path.is_symlink() or not resolved.is_relative_to(folder):
            raise ValueError(f'build script escapes package source: {src_path}')
        if not resolved.is_file():
            raise ValueError(f'missing declared build script: {src_path}')
        scripts.append([str(resolved.relative_to(folder)), sha256(resolved.read_bytes())])
    return sorted(scripts)


def load_router_metadata(root, target, features):
    cmd = [
        'cargo', 'metadata', '--format-version', '1', '--locked',
        '--filter-platform', target,
    ]
    if features:
        cmd.extend(['--features', ','.join(f'{ROUTER_PACKAGE}/{feature}' for feature in features)])
    output = subprocess.check_output(cmd, cwd=root, text=True)
    return json.loads(output)


def parse_cargo_tree_features(output):
    feature_sets = {}
    for raw_line in output.splitlines():
        line = raw_line.strip()
        if not line:
            continue
        match = CARGO_TREE_LINE_RE.match(line)
        if not match:
            raise ValueError(f'unexpected cargo tree output line: {line!r}')
        key = (match.group(1), match.group(2))
        raw_features = match.group(3).strip()
        feats = frozenset(f.strip() for f in raw_features.split(',') if f.strip())
        feature_sets.setdefault(key, set()).add(feats)
    return feature_sets


def load_shipped_features(root, target, features):
    cmd = [
        'cargo', 'tree', '--locked',
        '-p', ROUTER_PACKAGE,
        '-e', 'normal,build',
        '--target', target,
        '--prefix', 'none',
        '-f', '{p} | {f}',
    ]
    if features:
        cmd.extend(['--features', ','.join(features)])
    output = subprocess.check_output(cmd, cwd=root, text=True)
    return parse_cargo_tree_features(output)


def extract_source_header(folder, spec, key):
    if not isinstance(spec, dict):
        raise ValueError(f'invalid sourceHeaders entry for {key}: {spec!r}')
    rel = spec.get('path')
    start_line = spec.get('startLine')
    end_line = spec.get('endLine')
    expected = spec.get('sha256')
    if not isinstance(rel, str) or not rel or rel.startswith('/') or '\\' in rel:
        raise ValueError(f'invalid sourceHeaders path for {key}: {rel!r}')
    if (isinstance(start_line, bool) or isinstance(end_line, bool)
            or not isinstance(start_line, int) or not isinstance(end_line, int)
            or start_line < 1 or end_line < start_line):
        raise ValueError(f'invalid sourceHeaders line range for {key}: {start_line!r}-{end_line!r}')
    if not isinstance(expected, str) or not SHA256_RE.fullmatch(expected):
        raise ValueError(f'invalid sourceHeaders sha256 for {key}: {expected!r}')
    candidate = folder / rel
    resolved = _validate_contained_path(folder, candidate, f'sourceHeaders file for {key}')
    if not resolved.is_file():
        raise ValueError(f'missing sourceHeaders file for {key}: {rel}')
    lines = resolved.read_text(encoding='utf-8').splitlines()
    if end_line > len(lines):
        raise ValueError(f'sourceHeaders line range {start_line}-{end_line} exceeds {len(lines)} lines in {key}:{rel}')
    raw = ('\n'.join(lines[start_line - 1:end_line]) + '\n').encode('utf-8')
    actual = sha256(raw)
    if actual != expected:
        raise ValueError(
            f'sourceHeaders digest mismatch for {key} ({rel}#L{start_line}-L{end_line}): '
            f'expected {expected}, got {actual}'
        )
    return raw, resolved.relative_to(folder).as_posix(), start_line, end_line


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

    root_local_notices = collect_local_notices(root_folder, root_pkg.get('license_file'))
    root_build_scripts = collect_build_scripts(root_folder, root_pkg.get('targets'))

    root_id = root_pkg['id']
    if root_id not in nodes_by_id:
        raise ValueError('router package missing from metadata resolve graph')
    enabled_features = set(nodes_by_id[root_id].get('features', []))
    if not set(review['features']).issubset(enabled_features):
        raise ValueError('metadata does not enable required router features')
    root_build_dep_names = {
        packages_by_id[dep['pkg']]['name']
        for dep in nodes_by_id[root_id].get('deps', [])
        if dep['pkg'] in packages_by_id
        and any(k.get('kind') == 'build' for k in dep.get('dep_kinds', []))
    }
    root_non_cargo = scan_non_cargo_build_inputs(root_folder, root_pkg, root_build_dep_names)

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
    resolved_nodes = {}
    for pid in seen:
        pkg = packages_by_id[pid]
        key = (pkg['name'], pkg['version'])
        if key in resolved_packages:
            raise ValueError(f'ambiguous metadata package: {key}')
        resolved_packages[key] = pkg
        resolved_nodes[key] = nodes_by_id[pid]

    lock_entries = {}
    local_notices = {}
    non_cargo_findings = {}
    resolved_features = {}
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
        node = resolved_nodes[key]
        resolved_features[key] = set(node.get('features', []))
        build_dep_names = {
            packages_by_id[dep['pkg']]['name']
            for dep in node.get('deps', [])
            if dep['pkg'] in packages_by_id
            and any(k.get('kind') == 'build' for k in dep.get('dep_kinds', []))
        }
        finding = scan_non_cargo_build_inputs(folder, pkg, build_dep_names)
        if finding is not None:
            non_cargo_findings[key] = finding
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
            dep_build_scripts = collect_build_scripts(folder, pkg.get('targets'))
            record['localNotices'] = [
                [str(f.relative_to(folder)), sha256(f.read_bytes())] for f in files
            ]
            record['links'] = pkg.get('links')
            record['hasBuildScript'] = bool(dep_build_scripts)
            record['buildScripts'] = dep_build_scripts
        records.append(record)

    root_record = {
        'name': root_pkg['name'],
        'source': None,
        'license': root_pkg['license'],
        'licenseFile': root_pkg.get('license_file'),
        'workspaceLicenseSha256': workspace_license_sha,
        'links': root_pkg.get('links'),
        'hasBuildScript': bool(root_build_scripts),
        'buildScripts': root_build_scripts,
        'localNotices': [
            [str(f.relative_to(root_folder)), sha256(f.read_bytes())] for f in root_local_notices
        ],
    }
    dependencies_sha = dependencies_digest(root_record, records)
    components = [{'name': name, 'version': version} for name, version in sorted(resolved_packages)]
    components_sha = component_digest(components)
    return {
        'rootPackage': root_pkg,
        'rootFolder': root_folder,
        'rootLocalNotices': root_local_notices,
        'rootNonCargo': root_non_cargo,
        'rootRecord': root_record,
        'packageRecords': records,
        'packages': resolved_packages,
        'resolvedFeatures': resolved_features,
        'nonCargoFindings': non_cargo_findings,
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


def build_review_record(root, metadata, base_review):
    lock_bytes = (root / 'Cargo.lock').read_bytes()
    lock = tomllib.loads(lock_bytes.decode())
    normalized = {
        'formatVersion': REVIEWED_FORMAT_VERSION,
        'target': base_review['target'],
        'features': base_review['features'],
        'supplements': base_review['supplements'],
        'sourceOnlyNoticePackages': base_review['sourceOnlyNoticePackages'],
        'nonCargoBuildContentPackages': base_review.get('nonCargoBuildContentPackages', []),
    }
    graph = resolve_router_graph(root, metadata, lock, normalized)
    return {
        'formatVersion': REVIEWED_FORMAT_VERSION,
        'routerDependenciesSha256': graph['dependenciesSha256'],
        'componentsSha256': graph['componentsSha256'],
        'target': normalized['target'],
        'features': normalized['features'],
        'resolvedRoot': graph['rootRecord'],
        'resolvedPackages': graph['packageRecords'],
        'supplements': normalized['supplements'],
        'sourceOnlyNoticePackages': normalized['sourceOnlyNoticePackages'],
        'nonCargoBuildContentPackages': normalized['nonCargoBuildContentPackages'],
    }


def format_review_json(review):
    def indent_block(obj, level=1):
        rendered = json.dumps(obj, indent=2)
        prefix = '  ' * level
        return '\n'.join(prefix + line if i > 0 else line for i, line in enumerate(rendered.splitlines()))

    lines = [
        '{',
        f'  "formatVersion": {json.dumps(review["formatVersion"])},',
        f'  "routerDependenciesSha256": {json.dumps(review["routerDependenciesSha256"])},',
        f'  "componentsSha256": {json.dumps(review["componentsSha256"])},',
        f'  "target": {json.dumps(review["target"])},',
        f'  "features": {indent_block(review["features"])},',
        f'  "resolvedRoot": {indent_block(review["resolvedRoot"])},',
    ]
    packages = review['resolvedPackages']
    if not packages:
        lines.append('  "resolvedPackages": [],')
    else:
        lines.append('  "resolvedPackages": [')
        for index, record in enumerate(packages):
            comma = ',' if index + 1 < len(packages) else ''
            lines.append('    ' + json.dumps(record, separators=(', ', ': '), sort_keys=True) + comma)
        lines.append('  ],')
    lines.append(f'  "supplements": {indent_block(review["supplements"])},')
    lines.append(f'  "sourceOnlyNoticePackages": {indent_block(review["sourceOnlyNoticePackages"])},')
    lines.append(f'  "nonCargoBuildContentPackages": {indent_block(review["nonCargoBuildContentPackages"])}')
    lines.append('}')
    return '\n'.join(lines) + '\n'


def format_review_diff(recorded_root, recorded_packages, current_root, current_packages):
    lines = []
    for field in sorted(set(recorded_root) | set(current_root)):
        old_val = recorded_root.get(field)
        new_val = current_root.get(field)
        if old_val != new_val:
            lines.append(f'  root {field}: {old_val!r} -> {new_val!r}')
    old_by_key = {(p['name'], p['version']): p for p in recorded_packages}
    new_by_key = {(p['name'], p['version']): p for p in current_packages}
    for key in sorted(set(new_by_key) - set(old_by_key)):
        pkg = new_by_key[key]
        lines.append(f"  + {key[0]} {key[1]} ({pkg.get('license')})")
    for key in sorted(set(old_by_key) - set(new_by_key)):
        pkg = old_by_key[key]
        lines.append(f"  - {key[0]} {key[1]} ({pkg.get('license')})")
    for key in sorted(set(old_by_key) & set(new_by_key)):
        old_pkg = old_by_key[key]
        new_pkg = new_by_key[key]
        diffs = []
        for field in sorted(set(old_pkg) | set(new_pkg)):
            if old_pkg.get(field) != new_pkg.get(field):
                diffs.append(f'{field} {old_pkg.get(field)!r} -> {new_pkg.get(field)!r}')
        if diffs:
            lines.append(f"  ~ {key[0]} {key[1]}: {', '.join(diffs)}")
    return lines


def validate_review(root, metadata, review, sbom=None, shipped_features=None):
    lock_bytes = (root / 'Cargo.lock').read_bytes()
    lock = tomllib.loads(lock_bytes.decode())
    graph = resolve_router_graph(root, metadata, lock, review)

    recorded_root = review.get('resolvedRoot')
    recorded_packages = review.get('resolvedPackages')
    if not isinstance(recorded_root, dict) or not isinstance(recorded_packages, list):
        raise ValueError('router notice review is missing recorded resolvedRoot/resolvedPackages snapshot')
    if (dependencies_digest(recorded_root, recorded_packages) != review.get('routerDependenciesSha256')
            or component_digest(recorded_packages) != review.get('componentsSha256')):
        raise ValueError('recorded review snapshot does not match recorded digests')

    deps_match = graph['dependenciesSha256'] == review.get('routerDependenciesSha256')
    comps_match = graph['componentsSha256'] == review.get('componentsSha256')
    if not deps_match or not comps_match:
        header = (
            'router notice review does not cover this resolved dependency set'
            if not deps_match
            else 'router notice review does not cover this component set'
        )
        diff_lines = format_review_diff(
            recorded_root, recorded_packages, graph['rootRecord'], graph['packageRecords']
        )
        details = [
            header,
            f"  recorded routerDependenciesSha256: {review.get('routerDependenciesSha256')}",
            f"  current  routerDependenciesSha256: {graph['dependenciesSha256']}",
            f"  recorded componentsSha256:         {review.get('componentsSha256')}",
            f"  current  componentsSha256:         {graph['componentsSha256']}",
            *diff_lines,
            '  Refresh after reviewing changes: python3 scripts/generate-router-notices.py --refresh',
        ]
        raise ValueError('\n'.join(details))

    if graph['rootLocalNotices']:
        rel = [str(f.relative_to(graph['rootFolder'])) for f in graph['rootLocalNotices']]
        raise ValueError(
            f'root router crate contains unreviewed local notice files (not packaged by this format): {rel}'
        )
    if graph['rootNonCargo'] is not None:
        raise ValueError(
            f"root router crate contains unreviewed non-Cargo build inputs: {graph['rootNonCargo']}"
        )

    if sbom is not None:
        sbom_digest = component_digest(sbom['components'])
        if sbom_digest != graph['componentsSha256'] or sbom_digest != review['componentsSha256']:
            raise ValueError(
                'router notice review does not cover this SBOM component set\n'
                f"  recorded componentsSha256: {review['componentsSha256']}\n"
                f"  sbom     componentsSha256: {sbom_digest}"
            )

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
        notices = entry.get('notices', [])
        source_headers = entry.get('sourceHeaders', [])
        include_source = entry.get('includeSourceArchive', False)
        if not isinstance(notices, list):
            raise ValueError(f'supplement notices must be a list: {key}')
        if not isinstance(source_headers, list):
            raise ValueError(f'supplement sourceHeaders must be a list: {key}')
        if not isinstance(include_source, bool):
            raise ValueError(f'supplement includeSourceArchive must be a boolean: {key}')
        if not notices and not source_headers:
            raise ValueError(f'supplement review entry has no notices: {key}')
        for extra in notices:
            url = extra.get('url', '')
            digest = extra.get('sha256', '')
            if not url.startswith('https://'):
                raise ValueError(f'notice/source URL must use HTTPS: {url}')
            if not isinstance(digest, str) or not SHA256_RE.fullmatch(digest):
                raise ValueError(f'invalid supplement notice sha256 for {key}: {digest}')
        folder = Path(resolved_packages[key]['manifest_path']).parent.resolve()
        seen_header_digests = set()
        for header_spec in source_headers:
            extract_source_header(folder, header_spec, key)
            h_digest = header_spec['sha256']
            if h_digest in seen_header_digests:
                raise ValueError(f'duplicate sourceHeaders digest for {key}: {h_digest}')
            seen_header_digests.add(h_digest)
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

    non_cargo_list = review.get('nonCargoBuildContentPackages')
    if not isinstance(non_cargo_list, list):
        raise ValueError('review nonCargoBuildContentPackages must be a list')
    non_cargo_findings = graph['nonCargoFindings']
    if shipped_features is not None:
        root_key = (graph['rootPackage']['name'], graph['rootPackage']['version'])
        root_fsets = shipped_features.get(root_key)
        if not root_fsets or any(not set(review['features']).issubset(fs) for fs in root_fsets):
            raise ValueError('shipped feature graph does not enable required router features')
        feature_sets_by_pkg = shipped_features
    else:
        feature_sets_by_pkg = {k: {frozenset(v)} for k, v in graph['resolvedFeatures'].items()}
    non_cargo_recorded = {}
    for entry in non_cargo_list:
        if not isinstance(entry, dict) or not entry.get('name') or not entry.get('version'):
            raise ValueError(f'invalid nonCargoBuildContentPackages entry: {entry!r}')
        key = (entry['name'], entry['version'])
        if key in non_cargo_recorded:
            raise ValueError(f'duplicate non-Cargo build-content review entry: {key}')
        if key not in resolved_packages:
            raise ValueError(f'stale non-Cargo build-content review entry (not in graph): {key}')
        if key not in non_cargo_findings:
            raise ValueError(f'stale non-Cargo build-content review entry (no detected manifests or signals): {key}')
        disposition = entry.get('disposition')
        if not isinstance(disposition, str) or not disposition.strip():
            raise ValueError(f'non-Cargo build-content review entry requires a disposition: {key}')
        recorded_manifests = entry.get('manifests')
        recorded_signals = entry.get('buildScriptSignals')
        if not isinstance(recorded_manifests, list) or not isinstance(recorded_signals, list):
            raise ValueError(f'non-Cargo build-content entry must list manifests and buildScriptSignals: {key}')
        actual = non_cargo_findings[key]
        if sorted(recorded_manifests) != actual['manifests'] or sorted(recorded_signals) != actual['buildScriptSignals']:
            raise ValueError(
                f'non-Cargo build-content review entry differs from scanned package {key[0]} {key[1]}:\n'
                f"  recorded manifests: {sorted(recorded_manifests)}\n"
                f"  current  manifests: {actual['manifests']}\n"
                f"  recorded buildScriptSignals: {sorted(recorded_signals)}\n"
                f"  current  buildScriptSignals: {actual['buildScriptSignals']}"
            )
        req_features = entry.get('requiredFeatures', [])
        forb_features = entry.get('forbiddenFeatures', [])
        if not isinstance(req_features, list) or not isinstance(forb_features, list):
            raise ValueError(f'non-Cargo build-content feature guards must be lists: {key}')
        pkg_feature_sets = feature_sets_by_pkg.get(key)
        if req_features:
            if not pkg_feature_sets:
                raise ValueError(
                    f'non-Cargo build-content guard failed for {key[0]} {key[1]}: '
                    f'package missing from shipped feature graph (required features: {sorted(req_features)})'
                )
            missing_features = sorted({
                feat for fs in pkg_feature_sets for feat in (set(req_features) - fs)
            })
            if missing_features:
                raise ValueError(
                    f'non-Cargo build-content guard failed for {key[0]} {key[1]}: '
                    f'required features not enabled: {missing_features}'
                )
        if forb_features and pkg_feature_sets:
            present_forbidden = sorted({
                feat for fs in pkg_feature_sets for feat in (set(forb_features) & fs)
            })
            if present_forbidden:
                raise ValueError(
                    f'non-Cargo build-content guard failed for {key[0]} {key[1]}: '
                    f'forbidden features enabled: {present_forbidden}'
                )
        non_cargo_recorded[key] = entry

    unrecorded_non_cargo = sorted(set(non_cargo_findings) - set(non_cargo_recorded))
    if unrecorded_non_cargo:
        details = ['unreviewed package(s) with non-Cargo manifests or build-script download/package-manager signals:']
        for key in unrecorded_non_cargo:
            finding = non_cargo_findings[key]
            details.append(
                f"  {key[0]} {key[1]}: manifests={finding['manifests']}, "
                f"buildScriptSignals={finding['buildScriptSignals']}"
            )
        raise ValueError('\n'.join(details))

    for key in sorted(resolved_packages):
        pkg = resolved_packages[key]
        package_name(*key)
        folder = Path(pkg['manifest_path']).parent.resolve()
        has_local_license = any(
            license_text_file(f, folder, pkg.get('license_file'))
            for f in graph['localNotices'][key]
        )
        has_license = has_local_license or pkg.get('source') is None or key in supplements
        if key in source_only and has_license:
            raise ValueError(
                f'stale source-only notice review entry (package ships license text or has supplement): {key}'
            )
        if not has_license and key not in source_only:
            raise ValueError(f'unreviewed package without license text: {key}')
        needs_source_archive = (
            'MPL-2.0' in pkg['license']
            or key in source_only
            or supplements.get(key, {}).get('includeSourceArchive', False)
        )
        if needs_source_archive:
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


def generate(root, metadata, sbom, review, output, cargo_home, shipped_features=None):
    validated = validate_review(root, metadata, review, sbom=sbom, shipped_features=shipped_features)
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
        for header_spec in supplements.get(key, {}).get('sourceHeaders', []):
            raw_bytes, rel_path, start_line, end_line = extract_source_header(folder, header_spec, key)
            origin = f'{key[0]} {key[1]}:{rel_path}#L{start_line}-L{end_line}'
            packaged = (
                f'Origin: {key[0]} {key[1]} ({rel_path}, lines {start_line}-{end_line})\n\n'
            ).encode('utf-8') + raw_bytes
            destination = output / 'notices' / label / ('HEADER-' + header_spec['sha256'] + '.txt')
            destination.parent.mkdir(parents=True, exist_ok=True)
            destination.write_bytes(packaged)
            notices.append({
                'path': str(destination.relative_to(output)),
                'origin': origin,
                'sourcePath': rel_path,
                'startLine': start_line,
                'endLine': end_line,
                'sourceSha256': header_spec['sha256'],
                'sha256': sha256(packaged),
            })
        row = {
            'name': key[0],
            'version': key[1],
            'declaredLicense': p['license'],
            'source': p['source'] or 'workspace',
            'notices': notices,
        }
        if key in source_only:
            row['noticeDisposition'] = 'source-only evidence; designated owner review required'
        needs_source_archive = (
            'MPL-2.0' in p['license']
            or key in source_only
            or supplements.get(key, {}).get('includeSourceArchive', False)
        )
        if needs_source_archive:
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
        'The notices directory includes packaged, nested/native, reviewed upstream, and extracted\n'
        'source-header notice files.\n'
        'The sources directory includes exact Cargo.lock-checksummed published archives for MPL\n'
        'components (including reviewed crates embedding MPL data) and reviewed packages whose\n'
        'standalone notice files were unavailable.\n'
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
    mode = parser.add_mutually_exclusive_group()
    mode.add_argument('--check', action='store_true', help='verify the router notice review without packaging files')
    mode.add_argument('--refresh', action='store_true', help='refresh the router notice review record after validating notices and dispositions')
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
        shipped_features = load_shipped_features(args.root, review['target'], review['features'])
        validated = validate_review(args.root, metadata, review, sbom=sbom, shipped_features=shipped_features)
        print(
            f"Verified router notice review for {len(validated['packages'])} router dependency components "
            f"(target={review['target']}, features={','.join(review['features'])})"
        )
        return

    if args.refresh:
        if review.get('target') != REVIEWED_TARGET or review.get('features') != REVIEWED_FEATURES:
            raise ValueError('unreviewed router artifact profile')
        metadata = (
            json.loads(args.metadata.read_text())
            if args.metadata
            else load_router_metadata(args.root, review['target'], review['features'])
        )
        sbom = json.loads(args.sbom.read_text()) if args.sbom else None
        shipped_features = load_shipped_features(args.root, review['target'], review['features'])
        updated = build_review_record(args.root, metadata, review)
        validate_review(args.root, metadata, updated, sbom=sbom, shipped_features=shipped_features)
        diff_lines = (
            format_review_diff(
                review['resolvedRoot'], review['resolvedPackages'],
                updated['resolvedRoot'], updated['resolvedPackages'],
            )
            if isinstance(review.get('resolvedRoot'), dict) and isinstance(review.get('resolvedPackages'), list)
            else ['  (initial resolvedRoot/resolvedPackages snapshot recorded)']
        )
        review_path.write_text(format_review_json(updated))
        print(f"Refreshed {review_path} for {len(updated['resolvedPackages'])} router dependency components")
        print(f"  routerDependenciesSha256: {review.get('routerDependenciesSha256')} -> {updated['routerDependenciesSha256']}")
        print(f"  componentsSha256:         {review.get('componentsSha256')} -> {updated['componentsSha256']}")
        for line in diff_lines:
            print(line)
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

    shipped_features = load_shipped_features(args.root, review['target'], review['features'])
    result = generate(
        args.root,
        json.loads(args.metadata.read_text()),
        json.loads(args.sbom.read_text()),
        review,
        args.output,
        Path(os.environ.get('CARGO_HOME', str(Path.home() / '.cargo'))),
        shipped_features=shipped_features,
    )
    version = subprocess.check_output([str(args.rust_sysroot / 'bin/rustc'), '--version', '--verbose'], text=True)
    result['rustToolchain'] = collect_rust_notices(args.rust_sysroot, args.output, version)
    (args.output / 'inventory.json').write_text(json.dumps(result, indent=2) + '\n')
    print(f"Packaged notice/source evidence for {len(result['packages'])} router dependency components")


if __name__ == '__main__':
    main()
