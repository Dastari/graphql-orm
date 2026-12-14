#!/usr/bin/env python3
"""Verify that a built Linux graphql-orm-router ELF binary embeds no Hive Laboratory or Monaco bundle."""
import argparse
from pathlib import Path
import sys

ELF_MAGIC = b'\x7fELF'

# Positive marker present in Hive Router's static GraphiQL template compiled
# under `hive-router/graphiql` (and absent from non-graphiql Laboratory builds
# or unrelated files).
REQUIRED_MARKERS = (
    b'Hive Router GraphiQL',
)

# Markers unique to Hive Router's npm-built Laboratory HTML and bundled Monaco
# editor/workers. Hive's small static GraphiQL placeholder template (compiled
# under `hive-router/graphiql` and never served while `laboratory.enabled` is
# false) contains none of these markers.
FORBIDDEN_MARKERS = (
    b'Hive Router Laboratory',
    b'HiveLaboratory',
    b'hive-laboratory',
    b'renderLaboratory',
    b'__LABORATORY_PROPS__',
    b'__LABORATORY_GLOBAL_HEADERS__',
    b'monaco-editor',
    b'monaco-graphql',
    b'vs/editor/',
    b'vs/language/json',
    b'vs/language/typescript',
)

CHUNK_SIZE = 4 * 1024 * 1024


def scan_binary(path, markers=FORBIDDEN_MARKERS, required=REQUIRED_MARKERS, chunk_size=CHUNK_SIZE):
    if not path.is_file():
        raise ValueError(f'router binary does not exist or is not a regular file: {path}')
    size = path.stat().st_size
    if size == 0:
        raise ValueError(f'router binary is empty: {path}')
    if not markers:
        raise ValueError('forbidden marker set must not be empty')
    all_markers = tuple(markers) + tuple(required)
    overlap = max(len(marker) for marker in all_markers) - 1
    if chunk_size <= overlap:
        chunk_size = overlap + 1
    found_forbidden = set()
    found_required = set()
    tail = b''
    with path.open('rb') as stream:
        header = stream.read(len(ELF_MAGIC))
        if header != ELF_MAGIC:
            raise ValueError(f'router binary is not an ELF executable (missing ELF magic): {path}')
        stream.seek(0)
        while True:
            chunk = stream.read(chunk_size)
            if not chunk:
                break
            window = tail + chunk
            for marker in markers:
                if marker not in found_forbidden and marker in window:
                    found_forbidden.add(marker)
            for marker in required:
                if marker not in found_required and marker in window:
                    found_required.add(marker)
            tail = window[-overlap:] if overlap > 0 else b''
    missing_required = sorted(marker.decode('ascii') for marker in (set(required) - found_required))
    return size, sorted(marker.decode('ascii') for marker in found_forbidden), missing_required


def verify_binary(path):
    size, found_forbidden, missing_required = scan_binary(path)
    if found_forbidden:
        raise ValueError(
            f'router binary contains forbidden Laboratory/Monaco bundle markers ({path}): '
            + ', '.join(found_forbidden)
        )
    if missing_required:
        raise ValueError(
            f'router binary is missing expected graphiql-feature marker(s) ({path}): '
            + ', '.join(missing_required)
        )
    return size


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('binary', type=Path, help='path to the built graphql-orm-router executable')
    args = parser.parse_args(argv)
    try:
        size = verify_binary(args.binary)
    except ValueError as error:
        print(f'check-router-binary: {error}', file=sys.stderr)
        return 1
    print(f'Verified ELF router binary contains no Laboratory or Monaco bundle content ({size} bytes): {args.binary}')
    return 0


if __name__ == '__main__':
    raise SystemExit(main())
