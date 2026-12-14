---
title: "graphql-orm-backup"
kind: reference
status: active
owner: graphql-orm-backup-maintainers
last_reviewed: 2026-12-13
review_by: 2027-02-01
supersedes: []
---

# graphql-orm-backup

Version 0.45.4 preserves caller-built single-connection `sqlite::memory:`
databases when `OrmBackupAdapter::restore_target_is_empty` is cancelled during
`BEGIN` or post-rollback probing, and simplifies the drop probe (#1554).
[Migration](MIGRATION.md#0453-to-0454-preserve-in-memory-databases-when-restore_target_is_empty-is-cancelled-1554).

Version 0.45.3 moves repeated inline manifest dependencies to workspace
inheritance with identical resolved dependencies and equivalent packaged
requirements (#1539; **No action**).

Version 0.45.2 starts SQLite `OrmBackupAdapter::clear_restore_target` write
transactions with `BEGIN IMMEDIATE`, finishes rollback before returning errors,
guards cancelled or stuck connections from leaking `PRAGMA foreign_keys = OFF`,
and awaits `ROLLBACK` on the read-only transaction in `restore_target_is_empty`
before returning (#1534).
[Migration](MIGRATION.md#0451-to-0452-take-sqlite-write-locks-immediately-and-guard-cancellation-in-clear_restore_target-1534).

Version 0.45.1 replaces fixed waits in the concurrent restore test and the
owned PostgreSQL test helper with an explicit barrier and connection readiness
polling (#1542; test-only change, no API or behavior change).
[Migration](MIGRATION.md#0450-to-0451-replace-fixed-waits-in-restore-and-postgres-test-helpers-1542).

Version 0.45.0 adds the opt-in `orm-postgres-hybrid-tls` feature: the PostgreSQL
adapter with hybrid post-quantum TLS (refs #1467).
[Migration](MIGRATION.md#0441-to-0450-opt-in-hybrid-post-quantum-tls-for-postgresql-1467).

Version 0.44.1 orders a timing-dependent restore scheduling test by explicit
signals (#1536; no API or behavior change).
[Migration](MIGRATION.md#0440-to-0441-order-a-timing-dependent-restore-test-1536).

Version 0.44.0 makes the built-in streaming export sinks (`StreamingTableUploadSink`
and `CollectingPlanSink`) cancel-safe: dropping or cancelling a `write_table` future
partway through (or before its first poll) poisons the sink so subsequent writes fail,
`create_full_backup*` and `plan_full_backup` fail closed even if `export_full` returns
`Ok(())`, no partial manifest is sealed, and uploaded snapshot payloads are cleaned up
(#1148).
[Migration](MIGRATION.md#0430-to-0440-cancel-safe-export-table-sinks-1148).

Version 0.43.0 streams full backup export and restore one table at a time via
`BackupTableExportSink`, `BackupTableExportSource`, and
`FullExportObjectCollector` / `StaticFullExportObjectCollector` (preserving
single-transaction restore atomicity on SQLite and PostgreSQL, TOCTOU-safe
emptiness checks, capacity limits, and metadata preflight) and refuses row-less
`Create`/`Update` incremental changes in `compact_chain` fail-closed with
`BackupError::MissingCompactionChangeRow` (#1130). Note that streaming export
keeps the database read snapshot open while each table compresses and uploads
(holding back the PostgreSQL `xmin`/vacuum horizon and delaying SQLite WAL
checkpoints), and streaming restore decodes and enforces per-table
decompression/stage/row-count limits lazily so custom non-transactional adapters
must roll back or clean up externally on later-table failures.
[Migration](MIGRATION.md#0420-to-0430-per-table-streaming-full-exportrestore-and-fail-closed-row-less-compaction-1130).

Version 0.42.0 marks `BackupSnapshotManifest` `#[non_exhaustive]` (adding
`BackupSnapshotManifest::builder` / `BackupSnapshotManifestBuilder`), adds
bounded, opaque, namespaced key/value `metadata` covered by the manifest
checksum and HMAC-SHA256 seal (rejecting explicit empty `"metadata": {}`,
preserved across compaction, and checked for equality across incremental
chains), and adds `BackupSnapshotConfig`, `RestoreMetadataValidator`
(`Send + Sync + RefUnwindSafe`), and required `GraphqlOrmBackupAdapter` hooks
(`backup_metadata`, `validate_restore_metadata`) so hosts and schema modules
can reject incompatible snapshots in `RestoreFailurePhase::Validation` before
any rows are imported.
[Migration](MIGRATION.md#0410-to-0420-opaque-manifest-metadata-non_exhaustive-manifests-and-pre-restore-metadata-validation).

Version 0.41.0 enforces authenticated format-3 manifest object-size bounds by
default across verification, restore, and deduplicated compaction reads
(rejecting trailing bytes past the recorded size with
`BackupError::CapacityExceeded`), deprecates `with_object_size_limits_for_key`
as a validated no-op, and adds
`ManifestAuthenticator::without_object_size_limits_for_key` for host-sealed
manifests with advisory sizes (#1074).
See the [migration guide](MIGRATION.md#0390-to-0410-default-on-manifest-object-size-bounds-and-compaction-reads).

Version 0.41.0 uses `graphql-orm-storage` 0.27 for its `BlobStore` adapters.
See the [migration guide](MIGRATION.md#0410-storage-027-compatibility).

Version 0.40.0 propagates adapter-level
`OrmBackupAdapter::with_column_backup_policy` `Exclude` and `Redact` overrides
on sort-keyed source columns to `ColumnBackupPolicy::Exclude` on their
companion hidden sort-key shadow columns so normalized key bytes are never
leaked into backups.
[Migration](MIGRATION.md#0390-to-0400-propagate-column-backup-policy-overrides-to-sort-key-shadow-columns).

Version 0.39.0 fixes opt-in authenticated object-size limits
(`ManifestAuthenticator::with_object_size_limits_for_key`) so verification,
restore, and compaction pass object streams through and reject trailing bytes
beyond the recorded size before hashing or forwarding them to a sink.
[Migration](MIGRATION.md#0380-to-0390-reject-trailing-bytes-beyond-authenticated-object-sizes).

Version 0.38.0 eliminates redundant repository I/O and blocking codec work:
object backups batch-deduplicate content keys and check existence before
uploading; table and change JSONL+zstd encoding and line-by-line decoding run
in a single pass off Tokio async worker threads (checking stage limits before
any payload write); verification, compaction, restore, and pruning eliminate
duplicate object, manifest, listing, and repository-identity reads while
preserving pre-write chain validation by default (with an explicit
`RestoreObjectVerification::SkipObjects` opt-in via
`restore_snapshot_with_config`); object restore runs with configurable bounded
concurrency (default 8; lowerable to 1 via `RestoreObjectsConfig` or
`RestoreObjectSink::max_concurrency`) and direct conditional puts;
`OrmBackupAdapter::restore_target_is_empty` uses `SELECT 1 ... LIMIT 1`; and
`futures` is replaced by `futures-util` with `secrecy` moved to
dev-dependencies.
[Migration](MIGRATION.md#0370-to-0380-streaming-payload-codecs-deduplicated-reads-and-dependency-cleanup).

Version 0.37.0 adds opt-in object read ceilings from authenticated format-3
manifests. Hosts can designate the current signing key for library-written
manifests. Hosts that seal manifests themselves must confirm the sizes first.
This version also bounds dedupe comparison reads by the confirmed source size
and documents ORM object-index backfill limits.
[Migration](MIGRATION.md#0360-to-0370-authenticated-object-read-ceilings-and-index-limits).

Version 0.36.0 bounds table and change-log payload verification with
`BackupCapacityLimits::buffered_bytes`, checks declared stream size hints
before reading, enforces per-chunk object-size limits when hashing deduplicated
backup sources, bounds existing live-store reads in
`BlobStoreRestoreObjectSink`, and formats only `BackupValue` variant type names
in ORM object-index type errors. See
[MIGRATION.md](MIGRATION.md#0350-to-0360-bounded-verification-and-restore-reads).

Version 0.35.0 omits repository agent tooling from the Cargo package.
[Migration](MIGRATION.md#0340-to-0350-cargo-package-contents).

The library requires Rustdoc for its public API. Build the API reference
with `orm-sqlite` or `orm-postgres` to include the matching ORM adapter.

Version 0.32.0 groups integration tests by lane. See the
[migration guide](MIGRATION.md#0310-to-0320-integration-test-binaries).

Version 0.30.0 supports the SQLite and PostgreSQL ORM adapters when other
workspace members enable additional ORM backends. See the
[migration guide](MIGRATION.md#0290-to-0300-adapter-backend-selection).

Version 0.29.0 makes the optional ORM adapter honor
[externally managed backup and restore](MIGRATION.md#0281-to-0290-externally-managed-backup-and-restore).

Version 0.28.1 guards the optional ORM adapter against writes inside
[read snapshot transactions](../graphql-orm/README.md#read-snapshot-transactions).
Use the adapter with ORM 0.191.0 from the same workspace revision.

Version 0.28.0 (**breaking release**) reports deleted snapshot ids in
`PruneResult` and `DeleteSnapshotResult`, refuses an unadmitted snapshot with
the dedicated `BackupError::SnapshotNotAdmitted`, and marks those three types
`#[non_exhaustive]`. `OrmBackupAdapter::clear_restore_target` keeps working on
PostgreSQL databases whose change journal refuses `TRUNCATE`. Requires ORM
0.187.0 for the optional ORM adapter. See
[MIGRATION.md](MIGRATION.md#0272-to-0280-breaking-release).

Version 0.27.1 memory-caps the test-owned PostgreSQL container used by its conformance tests; there is no runtime change.

Version 0.27.0 declares Rust 1.97.1 as the minimum supported compiler. CI verifies
the workspace and explicit backend/provider graphs with Rust 1.97.1.

Version 0.26.0 adds host-held snapshot records: a known-snapshot list or a
revocation list on `ManifestAuthenticator` refuses a pruned snapshot that is
put back into the repository, and `prune_observed` and
`delete_snapshot_observed` report each snapshot id before deleting it. With ORM 0.165.0 the ORM adapter restores all
tables in one transaction. See [MIGRATION.md](MIGRATION.md).

Windows local storage requires explicit `LocalStorageBackend::new_trusted_windows_root`
construction for a host-protected tree; `new` does not exist on Windows; `LocalBackupRepository::new_trusted_windows_root`
is its counterpart. This mode does
not enforce links as a security boundary. Unix keeps its no-follow boundary.
See the storage [trust boundary documentation](../graphql-orm-storage/docs/blob-store.md#local-filesystem-trust-boundary).

Version 0.25.0 requires storage 0.16.0, whose Unix local backend refuses keys
through filesystem links below its root. It documents that a full restore
reads each object from the repository three times and each payload twice,
and that objects restored to local or SMB storage keep no content type. See
[MIGRATION.md](MIGRATION.md).

Version 0.23.0 fixes PostgreSQL ORM restore for mixed-case entity table names.
The optional ORM adapter uses ORM 0.159.0's shared table rendering for target
clear and emptiness checks. Existing manifests and tables need no conversion.
See [MIGRATION.md](MIGRATION.md).

Version 0.22.0 requires storage 0.14.0, whose SMB handle close no longer
leaks a server handle when it times out; the backup API is unchanged. See
[MIGRATION.md](MIGRATION.md).

Version 0.21.0 requires storage 0.13.0. It refuses manifests whose table and
row counts do not match their payload entries, manifests and exports that
list a table twice, and payloads whose row count differs from their entry;
a prefixed blob-store repository lists only below its prefix. See
[MIGRATION.md](MIGRATION.md).

Version 0.19.0 requires storage 0.12.0, whose S3 conditional creates, and so
repository locks, run as one attempt and fail closed until a per-instance
probe shows that the provider enforces `If-None-Match`. It adds restore tests
for early-stopping sinks and swapped change payloads, and builds every target
in the native SMB configuration without `local`. See
[MIGRATION.md](MIGRATION.md).

Version 0.17.0 exports object references from the same rows as the table backup
and writes repository-bound seals. Upgrade custom indexes and configure legacy
restore trust as described in [MIGRATION.md](MIGRATION.md).

Version 0.13.0 authenticates snapshot manifests with a host-held key and
constrains restore targets. This is breaking: every repository handle needs a
`ManifestAuthenticator`, manifests written by earlier versions are refused
unless the host opts in, and `BlobStoreRestoreObjectSink` writes only inside an
explicit key scope without overwriting. Follow the migration steps in
[MIGRATION.md](MIGRATION.md) and read the
[trust model](docs/architecture.md#trust-model).

Version 0.16.0 requires storage 0.11.0, whose SMB conditional creates publish
only complete objects, so concurrent backups storing the same content no
longer race on a partly written object. See [MIGRATION.md](MIGRATION.md).

Version 0.15.0 requires storage 0.10.0, whose listing prefixes are plain
string prefixes on every provider. A prefixed repository lists only keys below
its prefix, and `prune` and `delete_snapshot` delete only inside the snapshot
and content directories, never a sibling that shares their string prefix. See
[MIGRATION.md](MIGRATION.md).

Version 0.14.0 locks restore and verification against concurrent pruning,
records an owner in the repository lock with an explicit `break_repository_lock`
recovery path and cooperative `BackupCancellation`, enforces restore-side
capacity limits while backing up, refuses reused snapshot ids, invalid
incremental parents and `keep_last: 0`, and removes orphaned payloads. See
[MIGRATION.md](MIGRATION.md).

Version 0.12.1 makes `prune` and `delete_snapshot` refuse to delete snapshots
or objects when the snapshot listing is incomplete ([GHSA-439h-2cx8-xwgx](https://github.com/Dastari/graphql-orm/security/advisories/GHSA-439h-2cx8-xwgx)). Use it with storage 0.8.1;
see [MIGRATION.md](MIGRATION.md).

Version 0.12.0 aligns the optional ORM adapter's public types with ORM 0.80.0
and catalog 0.6.0. Select one reviewed workspace revision; see
[MIGRATION.md](MIGRATION.md). Backup/restore logic, manifest formats and storage
identities are unchanged. No data migration is required.

Backup and restore orchestration for `graphql-orm` applications. It writes
versioned manifests, compressed table/change streams, and content-addressed
objects; it validates chains, verifies snapshots, restores in a defined order,
compacts chains, and prunes retention safely.

The host supplies database export/import and referenced-object adapters. This
crate does not define application authorization, scheduling, object metadata,
cloud credentials, application transactions, or a claim that a restore is safe
for an unverified target.

Workspace lints forbid unsafe Rust in this crate and check documentation
for its public API.

## Install

Find the package manifest in the
[workspace package inventory](../../docs/reference/workspace-packages.md)
and the released version and source revision in the
[workspace release manifest](../../docs/operations/release/process.md#release-identities).

Packages are Git-only. Pin one reviewed full monorepo revision for backup,
storage, and any direct ORM dependency:

Upgrade deliberately: review migration guides and changelogs for every pinned
companion, move all of them to one reviewed revision, and exercise backup plus
restore before replacing a production pin.

```toml
[dependencies]
graphql-orm-backup = { git = "https://github.com/Dastari/graphql-orm.git", rev = "<reviewed-full-40-character-commit-sha>" }
```

The default `local` feature provides `LocalBackupRepository`. To supply only a
custom repository, disable defaults. The optional `orm-sqlite` or
`orm-postgres` features select one ready-made ORM adapter. In a build with
several ORM backends, pass an explicitly typed `Database<SqliteBackend>` or
`Database<PostgresBackend>` matching that selection. Enable exactly one of
these backup adapter features. The bare `orm` feature uses the ORM's default
backend; if the workspace unifies several ORM backends, or the default is
MSSQL, select `orm-sqlite` or `orm-postgres` instead.

Version 0.11.1 aligns the package identity with the snapshot-format documentation
added after the immutable 0.11.0 package tag. It introduces no new breaking
changes or runtime behavior; see the [migration guide](MIGRATION.md).

## Shortest valid integration

The repository is concrete; the database and object index are deliberately
host-provided traits. A full backup requires both:

On Unix and other non-Windows targets:

```rust,no_run
use graphql_orm_backup::{create_full_backup, BackupObjectIndex, FullBackupRequest, GraphqlOrmBackupAdapter, LocalBackupRepository, ManifestAuthenticator, ManifestKey};
use uuid::Uuid;

# #[cfg(not(windows))]
# async fn example(database: &dyn GraphqlOrmBackupAdapter, objects: &dyn BackupObjectIndex, key_material: &[u8], repository_id: Uuid) -> Result<(), graphql_orm_backup::BackupError> {
// Host-held secret, at least 32 random bytes, never stored in the repository.
// Stable UUID retained in host configuration, independent of repository contents.
let authenticator = ManifestAuthenticator::new(ManifestKey::from_bytes(key_material)?)
    .with_repository_identity(repository_id);
let repository = LocalBackupRepository::new("./backups").with_manifest_authenticator(authenticator);
let result = create_full_backup(&repository, database, objects, FullBackupRequest {
    snapshot_id: Uuid::new_v4(), created_at: 0,
    app_id: "host-application".into(), app_version: "0.1.0".into(),
}).await?;
println!("{}", result.manifest.snapshot_id);
# Ok(())
# }
```

On Windows `LocalBackupRepository::new` does not exist; links are not enforced
there, so the host must protect the whole repository tree from concurrent
mutation and construct the repository explicitly:

```rust,ignore
// Windows only; the rest of the example above is unchanged.
let repository = LocalBackupRepository::new_trusted_windows_root("./backups")
    .with_manifest_authenticator(authenticator);
```

Run `restore_snapshot` in `RestoreMode::DryRun` first, then apply only after
the host validates its target and recovery process. Both modes check manifest
backend/schema compatibility before adapter writes.

The canonical executable fixture is
[`tests/backup_core/full_backup_creation.rs`](tests/backup_core/full_backup_creation.rs); it supplies
test-only adapters and verifies repository layout, checksums, deduplication,
and manifest-last publication. Run it with:

```sh
cargo test -p graphql-orm-backup --test backup_core full_backup_creation::
```

## Features and safety boundary

| Feature | Default | Effect |
| --- | --- | --- |
| `local` | Yes | Local repository over storage's `BlobStore`. |
| `smb` | No | Native SMB transport through storage; no backup-owned SMB code. |
| `orm` | No | Lower-level host-selected ORM integration. |
| `orm-sqlite` / `orm-postgres` | No | One explicit ready-made ORM adapter lane. |
| `orm-postgres-hybrid-tls` | No | The PostgreSQL adapter with [hybrid post-quantum TLS](../../docs/reference/graphql-orm/backends.md#opting-in-on-postgresql); select it instead of `orm-postgres`. |

The backup repository is untrusted storage. Manifests are sealed with
HMAC-SHA256 under the host's `ManifestKey`, bound to their snapshot path, and
refused when the seal, format or any content key is wrong. Object restore
writes only valid live-store keys that the sink permits. See the
[trust model](docs/architecture.md#trust-model).

All repository writes, restores and verification hold one exclusive advisory
lock backed by atomic conditional create. Never replace it with
exists-then-write. The lock records its owner; a crashed holder's lock is
removed only through the explicit, owner-checked `break_repository_lock`. Credentials are owned by the storage
provider; backup manifests and diagnostics must not contain them. Client-side
encryption and content-defined chunking are out of scope.

Composite-key tables, including many-to-many link tables, are covered by full
snapshots only: their rows are identified by a JSON array of key parts, and
`compact_chain` refuses incremental changes to them.

PostgreSQL hosts can enable the `canonical-journal-keys` feature and use
`OrmBackupAdapter::with_canonical_change_journal_keys` after cutting over the
database. Treat the exported key strings as opaque when assembling changes.
Use a build with the same feature to compact canonical chains. Start a new full backup and checkpoint before producing
incrementals. See the [opt-in procedure](MIGRATION.md#0300-to-0310-canonical-postgresql-journal-keys).

## Configuration and operations

[Configuration and limits](docs/configuration.md) covers execution concurrency,
lock, verification, restore, and retention policy types. See [usage](docs/usage.md)
for host adapters, [restore semantics](docs/restore-semantics.md) for the
fail-closed path, and [snapshot format](docs/snapshot-format.md) for durable
layout.

## Further reading

- [Documentation index](docs/README.md)
- [Storage `BlobStore` integration](../graphql-orm-storage/docs/backup-integration.md)
- [SMB integration](docs/smb.md)
- [Migration guide](MIGRATION.md) and [changelog](CHANGELOG.md)

Test-owned PostgreSQL infrastructure uses digest-pinned images.
