#!/usr/bin/env python3
"""Verify that a built graphql-orm-router binary embeds no Hive Laboratory or Monaco bundle."""
import argparse
from pathlib import Path
import sys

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


def scan_binary(path, markers=FORBIDDEN_MARKERS, chunk_size=CHUNK_SIZE):
    if not path.is_file():
        raise ValueError(f'router binary does not exist or is not a regular file: {path}')
    size = path.stat().st_size
    if size == 0:
        raise ValueError(f'router binary is empty: {path}')
    if not markers:
        raise ValueError('forbidden marker set must not be empty')
    overlap = max(len(marker) for marker in markers) - 1
    if chunk_size <= overlap:
        chunk_size = overlap + 1
    found = set()
    tail = b''
    with path.open('rb') as stream:
        while True:
            chunk = stream.read(chunk_size)
            if not chunk:
                break
            window = tail + chunk
            for marker in markers:
                if marker not in found and marker in window:
                    found.add(marker)
            tail = window[-overlap:] if overlap > 0 else b''
    return size, sorted(marker.decode('ascii') for marker in found)


def verify_binary(path):
    size, found = scan_binary(path)
    if found:
        raise ValueError(
            f'router binary contains forbidden Laboratory/Monaco bundle markers ({path}): '
            + ', '.join(found)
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
    print(f'Verified router binary contains no Laboratory or Monaco bundle content ({size} bytes): {args.binary}')
    return 0


if __name__ == '__main__':
    raise SystemExit(main())
