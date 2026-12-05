#!/usr/bin/env python3
"""Build standalone consumers of the optional storage providers with no lockfile.

The workspace and fixture lockfiles can keep compiling dependency versions that
a new consumer no longer resolves. Each consumer here lives outside the
workspace, depends on the checked-out crates by path, resolves from scratch and
is compiled against exactly that resolution.
"""

import json
import os
import subprocess
import tempfile
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]


def dependency(package, features=(), default_features=True):
    path = json.dumps(str(ROOT / "crates" / package))
    fields = [f"path = {path}"]
    if not default_features:
        fields.append("default-features = false")
    if features:
        fields.append(f"features = {json.dumps(list(features))}")
    return f"{package} = {{ {', '.join(fields)} }}\n"


def storage(*features):
    return dependency("graphql-orm-storage", features, default_features=False)


S3 = "pub use graphql_orm_storage::S3StorageBackend;\n"
SMB = "pub use graphql_orm_storage::SmbStorageBackend;\n"

# name -> (dependencies, library source)
CONSUMERS = {
    "storage-smb": (storage("smb"), SMB),
    "storage-smb-s3": (storage("smb", "s3"), SMB + S3),
    "storage-s3": (storage("s3"), S3),
    # Only the backup edge asks for `smb`, so its feature must carry it through.
    "backup-storage-smb": (
        dependency("graphql-orm-backup", ["smb"]) + storage(),
        "pub use graphql_orm_backup::BlobStoreBackupRepository;\n" + SMB,
    ),
}


def cargo(*args, cwd, env):
    # Cargo reads `.cargo/config.toml` upward from the working directory, not
    # from `--manifest-path`, so run inside the consumer to keep the
    # workspace's (or a host ancestor's) configuration out of resolution.
    subprocess.run(["cargo", *args], check=True, cwd=cwd, env=env)


def main():
    with tempfile.TemporaryDirectory(prefix="storage-fresh-consumers.") as temporary:
        root = Path(temporary)
        env = dict(os.environ)
        # One target directory, so that the consumers share compiled dependencies.
        env.setdefault("CARGO_TARGET_DIR", str(root / "target"))
        for name, (dependencies, source) in CONSUMERS.items():
            consumer = root / name
            (consumer / "src").mkdir(parents=True)
            manifest = consumer / "Cargo.toml"
            manifest.write_text(
                f'[package]\nname = "fresh-consumer-{name}"\nversion = "0.0.0"\n'
                'edition = "2024"\npublish = false\n\n'
                f"[dependencies]\n{dependencies}\n[workspace]\n"
            )
            (consumer / "src/lib.rs").write_text(source)
            assert not (consumer / "Cargo.lock").exists()
            print(f"storage-fresh-consumers: {name} (no input lockfile)", flush=True)
            cargo("generate-lockfile", "--manifest-path", str(manifest), cwd=consumer, env=env)
            cargo("check", "--manifest-path", str(manifest), "--locked", cwd=consumer, env=env)
        print(f"storage-fresh-consumers: {len(CONSUMERS)} consumers built")


if __name__ == "__main__":
    main()
