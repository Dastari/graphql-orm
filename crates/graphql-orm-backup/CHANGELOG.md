---
title: "Changelog"
kind: reference
status: active
owner: graphql-orm-backup-maintainers
last_reviewed: 2026-12-13
review_by: 2027-02-01
supersedes: []
---

# Changelog

## Unreleased - 0.45.4

- **No action (#1554, refs #1534):** On SQLite, `OrmBackupAdapter::restore_target_is_empty`
  now starts its preflight lease in the `Begun` probe state and keeps it there
  while probing after a failed rollback, so cancelling during `BEGIN` or during
  the post-rollback probe preserves caller-built single-connection
  `sqlite::memory:` databases instead of closing their sole connection (while
  PostgreSQL keeps closing on drop until `BEGIN` completes). Also simplifies
  the drop probe by removing the redundant shutdown guard and no-runtime
  fallback (dropping an active preflight future outside a Tokio runtime panics
  inside SQLx and closes the connection).
  - [Migration](MIGRATION.md#0453-to-0454-preserve-in-memory-databases-when-restore_target_is_empty-is-cancelled-1554).

## Unreleased - 0.45.3

- **No action (#1539):** Moves repeated inline manifest dependencies in
  `graphql-orm-backup` to `{ workspace = true }` with identical resolved
  dependencies, features, and equivalent packaged manifest requirements.
  - [Migration](MIGRATION.md#0452-to-0453-inherit-workspace-dependencies-1539).

## Unreleased - 0.45.2

- **No action (#1534):** On SQLite, `OrmBackupAdapter::clear_restore_target`
  now starts its delete transaction with `BEGIN IMMEDIATE`, finishes rollback
  before re-enabling foreign keys or returning errors (preserving the original
  error even if rollback fails), and closes the pooled connection on drop if
  cancelled while `PRAGMA foreign_keys = OFF` or if SQLx's transaction depth
  remains stuck (such as after a `RAISE(ROLLBACK, ...)` trigger).
  `OrmBackupAdapter::restore_target_is_empty` now awaits `ROLLBACK` on its
  read-only transaction before returning (on both SQLite and PostgreSQL, so on
  a stalled PostgreSQL connection the return waits for that rollback) and closes
  the connection if rollback fails or cancellation leaves SQLx's transaction
  depth stuck (such as after a SQLite I/O error).
  - [Migration](MIGRATION.md#0451-to-0452-take-sqlite-write-locks-immediately-and-guard-cancellation-in-clear_restore_target-1534).

## Unreleased - 0.45.1

- **No action (#1542):** Test-only release synchronizing the concurrent object
  restore test with an explicit barrier instead of a fixed `yield_now()` loop,
  and replacing the fixed 500 ms post-`pg_isready` sleep in the owned
  PostgreSQL test helper with direct authenticated connection probing under a
  deadline. No API, repository format, or runtime behavior changes.
  - [Migration](MIGRATION.md#0450-to-0451-replace-fixed-waits-in-restore-and-postgres-test-helpers-1542).

## Unreleased - 0.45.0

- **No action (refs #1467):** Adds the opt-in `orm-postgres-hybrid-tls` feature, the
  PostgreSQL adapter over `graphql-orm/postgres-hybrid-tls`. Select it instead of
  `orm-postgres`. Repositories, formats and existing features are unchanged.
  - [Migration](MIGRATION.md#0441-to-0450-opt-in-hybrid-post-quantum-tls-for-postgresql-1467).

## Unreleased - 0.44.1

- **No action (#1536):** The test that `restore_objects` stops scheduling writes
  after a failure now fails the first write only while the second is in flight,
  so its result no longer depends on which write finishes first. No API,
  repository format or behavior change.
  - [Migration](MIGRATION.md#0440-to-0441-order-a-timing-dependent-restore-test-1536).

## Unreleased - 0.44.0

- **Fixed (No action, #1148):** Pre-latch the failure state on built-in
  `BackupTableExportSink` implementations (`StreamingTableUploadSink` in
  `create_full_backup*` and `CollectingPlanSink` in `plan_full_backup`) before
  returning each `write_table` future and clear it only on `Ok(())` completion
  (replacing it with the underlying error detail on `Err`). Dropping or
  cancelling a `write_table` future partway through or before its first poll
  now leaves the sink poisoned so subsequent writes fail, finalization fails
  closed even if `export_full` returns `Ok(())`, no partial snapshot manifest
  is sealed, and partial snapshot payloads are cleaned up.
  - [Migration](MIGRATION.md#0430-to-0440-cancel-safe-export-table-sinks-1148).

## Unreleased - 0.43.0

- **Breaking (Action needed, #1130):** Stream full backup export and restore one
  table at a time instead of buffering every table in memory:
  - Added `BackupTableExportSink` (implemented for `Vec<BackupTableExport>`) and
    changed `GraphqlOrmBackupAdapter::export_full` to stream one
    `BackupTableExport` at a time into `&mut dyn BackupTableExportSink`.
    `create_full_backup*` derives object references, encodes JSONL+zstd with
    `BackupCapacityLimits` enforcement, and uploads each table before requesting
    the next, cleaning up written snapshot payloads if any later step fails.
  - Added `BackupTableExportSource` (implemented for `Vec<BackupTableExport>`)
    and changed `GraphqlOrmBackupAdapter::restore_full` to pull tables on demand
    from `&mut dyn BackupTableExportSource` in foreign-key restore order while
    keeping `OrmBackupAdapter` restores inside a single atomic write transaction
    and preserving typed `BackupError` causes across the ORM boundary.
    `restore_snapshot*` fails closed if `restore_full` returns `Ok(())` without
    consuming every snapshot table.
  - Added `FullExportObjectCollector` and `StaticFullExportObjectCollector` and
    replaced `BackupObjectIndex::objects_from_full_export` with
    `BackupObjectIndex::start_full_export_object_collection` (failing closed by
    default).
- **Breaking (Action needed, #1130):** `compact_chain` and
  `compact_chain_with_options` now refuse incremental `Create` and `Update`
  changes with `row: None` fail-closed with
  `BackupError::MissingCompactionChangeRow` before writing any synthetic table
  blobs or manifest.
  - [Migration](MIGRATION.md#0420-to-0430-per-table-streaming-full-exportrestore-and-fail-closed-row-less-compaction-1130).

## Unreleased - 0.42.0

- **Breaking / Added (refs #1097):** neutral, bounded, opaque namespaced
  key/value metadata on `BackupSnapshotManifest::metadata` covered by the
  manifest checksum and HMAC-SHA256 seal (omitted when empty so existing
  manifests keep identical canonical bytes and seals; explicit empty
  `"metadata": {}` is rejected during deserialization):
  - Marked `BackupSnapshotManifest` `#[non_exhaustive]` and added
    `BackupSnapshotManifest::builder` / `BackupSnapshotManifestBuilder`.
  - Added required `GraphqlOrmBackupAdapter::backup_metadata` and
    `GraphqlOrmBackupAdapter::validate_restore_metadata` trait methods (with no
    default bodies so delegating wrappers must forward them explicitly).
  - Validation helpers and constants (`MAX_MANIFEST_METADATA_ENTRIES`,
    `MAX_MANIFEST_METADATA_KEY_BYTES`, `MAX_MANIFEST_METADATA_VALUE_BYTES`,
    `MAX_MANIFEST_METADATA_TOTAL_BYTES`, `validate_manifest_metadata`,
    `validate_manifest_metadata_key`, `validate_manifest_metadata_value`),
    bounded streaming deserialization rejecting duplicate keys and empty
    `"metadata": {}`, chain equality enforcement on incrementals, and
    preservation across `compact_chain`.
  - `BackupSnapshotConfig`, `create_full_backup_with_config`,
    `create_incremental_backup_with_config`, and
    `OrmBackupAdapter::with_backup_metadata_entry` / `with_backup_metadata`.
  - `RestoreMetadataValidator: Send + Sync + RefUnwindSafe` (preserving
    `UnwindSafe` and `RefUnwindSafe` on `RestoreSnapshotConfig`),
    `RestoreSnapshotConfig::with_metadata_validator`,
    `OrmBackupAdapter::with_restore_metadata_validator`, and
    `BackupError::InvalidManifestMetadata` /
    `BackupError::RestoreMetadataRejected` (with
    `BackupError::restore_metadata_rejected`,
    `BackupError::restore_metadata_rejected_with_source`, and
    `BackupError::is_restore_metadata_rejected`) enforced in
    `RestoreFailurePhase::Validation` before payload verification or row
    import.
- **Breaking (Action needed):** Align repository and restore adapters that
  expose `BlobStore` with `graphql-orm-storage` 0.30.0 (superseding unreleased
  0.41.0's 0.27.0 pin).
  [Migration](MIGRATION.md#0410-storage-027-compatibility)
  - [Migration](MIGRATION.md#0410-to-0420-opaque-manifest-metadata-non_exhaustive-manifests-and-pre-restore-metadata-validation).

## Unreleased - 0.41.0

- **Breaking (Action needed):** Enforce authenticated format-3 manifest
  `ObjectBackupEntry::size_bytes` read ceilings by default without opt-in across
  `verify_manifest_and_objects*`, `restore_objects*` (both reads),
  `restore_snapshot*` preflight, and `compact_chain*` (deduplicated chain
  verification retaining per-manifest provenance and keeping the smallest
  recorded size per `content_key` across enforcing manifests), failing with
  `BackupError::CapacityExceeded` on oversized hints or trailing bytes (#1074).
  - Trailing bytes past the recorded size (including at chunk-aligned
    boundaries) fail verification, restore, and compaction on every enforcing
    key, and compacted manifests record true measured sizes. Backup 0.39.0
    already did this for opted-in keys.
  - Add `ManifestAuthenticator::without_object_size_limits_for_key(&key)` as an
    explicit per-key opt-out for host-sealed format-3 manifests with advisory
    sizes; keep `ManifestAuthenticator::with_object_size_limits_for_key` as a
    deprecated validated no-op. Historical format-1 and format-2 manifests keep
    using `BackupCapacityLimits::object_bytes`.
  - [Migration](MIGRATION.md#0390-to-0410-default-on-manifest-object-size-bounds-and-compaction-reads)
- **Breaking (Action needed):** Upgrade to `graphql-orm-storage` 0.27.0 for
  repository and restore adapters that expose `BlobStore`. Storage 0.26 and
  later use `secrecy::SecretString` for S3 secret access keys.
  [Migration](MIGRATION.md#0410-storage-027-compatibility)

## Unreleased - 0.40.0

- **Propagate adapter column policy overrides to sort-key shadow columns (No
  action for entities without `sort_normalizer`; refs #1237):**
  - When `OrmBackupAdapter::with_column_backup_policy` overrides a sort-keyed
    source column to `ColumnBackupPolicy::Exclude` or
    `ColumnBackupPolicy::Redact`, the adapter now automatically applies
    `ColumnBackupPolicy::Exclude` to its companion hidden sort-key shadow column
    (`__sort` or explicit `sort_column`) so normalized key bytes are never
    leaked into backup exports.
  - Regardless of override order, the companion shadow column always ends up
    `ColumnBackupPolicy::Exclude`; an explicit weaker shadow override
    (`Include` or `Redact`) applied after the source override is rejected with
    `BackupError::InvalidColumnBackupPolicyOverride`, while pairing `Exclude`
    explicitly on the shadow column remains accepted.
  - [Migration](MIGRATION.md#0390-to-0400-propagate-column-backup-policy-overrides-to-sort-key-shadow-columns).

## Unreleased - 0.39.0

- **Reject trailing bytes under opt-in authenticated object-size limits (No
  action for untampered repositories; refs #1103):**
  - Keep the up-front stream size-hint check, but pass the object stream
    through rather than ending it once `size_bytes` have been yielded.
    Verification, restore (preflight and sink
    reads), and compaction now reject trailing bytes appended beyond the
    recorded size—including immediately after a read chunk boundary—with
    `BackupError::CapacityExceeded` before hashing or forwarding them to a sink,
    and compaction never writes a manifest recording a truncated object size.
  - The check still applies only when object-size limits are enabled with
    `ManifestAuthenticator::with_object_size_limits_for_key`.
  - [Migration](MIGRATION.md#0380-to-0390-reject-trailing-bytes-beyond-authenticated-object-sizes).

## Unreleased - 0.38.0

- **Action needed for non-reentrant or single-buffer custom `RestoreObjectSink`
  implementations:** `restore_objects` now invokes
  `RestoreObjectSink::restore_object_stream` concurrently across up to
  `DEFAULT_OBJECT_CONCURRENCY` (8) objects at a time (stopping new writes after
  a failure while awaiting writes already in flight before releasing the lock).
  Override `RestoreObjectSink::max_concurrency` to `1`, call
  `BlobStoreRestoreObjectSink::with_max_concurrency(1)`, or pass
  `RestoreObjectsConfig::default().with_object_concurrency(1)` to
  `restore_objects_with_config` for sequential writes.
- **Deduplicated backup object I/O:** Batch-deduplicate object references by
  `content_key`, check `repository.blob_exists` before uploading, and reuse the
  streamed source SHA-256 when a conditional upload races and reaches EOF,
  eliminating redundant uploads and duplicate source reads while preserving
  independent source and bounded repository verification.
- **Single-pass streaming JSONL + zstd codecs off async workers:** Encode table
  and change payloads in a single streaming pass (enforcing decoded, stage, and
  stored limits before writing any database payload), decode restore payloads
  line-by-line from `BufReader<zstd::Decoder<_>>` without buffering whole
  decompressed payloads, and offload compression/decompression off Tokio async
  worker threads.
- **Eliminate redundant verify, restore, compaction, and prune reads:**
  - `restore_snapshot` preserves secure-by-default pre-write validation of every
    chain database payload (streaming SHA-256 + `buffered_bytes`, without full
    decode) and deduplicated verification of unique chain object blobs with
    `repository-id` checked once per chain; adds `restore_snapshot_with_config`,
    `RestoreSnapshotConfig`, and `RestoreObjectVerification::SkipObjects` as an
    explicit opt-in to skip object blob reads when objects are verified or
    restored separately before publishing the staging database.
  - `load_manifest_chain`, `prune`, `delete_snapshot`, backup, and compaction
    verify `repository-id` once per operation instead of once per manifest.
  - `prune` and `delete_snapshot` resolve retained chains from already-loaded
    manifests, reuse the post-delete snapshot listing for orphan cleanup, and
    execute blob deletions with bounded concurrency while awaiting every
    in-flight delete outcome before releasing the repository lock on error.
  - `verify_object_checksums`, `verify_manifest_and_objects`, `compact_chain`,
    and `restore_objects` deduplicate `content_key` verification reads, and
    `compact_chain` reuses verified object sizes instead of verifying twice
    while continuing to accept and ignore row-less `Create`/`Update` changes.
  - `BlobStoreRestoreObjectSink` uses direct `put_blob_if_not_exists` without a
    preceding `blob_exists` round trip.
- **ORM adapter checks:**
  - `OrmBackupAdapter::restore_target_is_empty` uses `SELECT 1 FROM <table> LIMIT 1`
    instead of `SELECT COUNT(*)`.
  - `OrmBackupObjectIndex` aligns recorded SHA-256 validation with canonical
    lowercase hex (`manifest::validate_sha256_hex`).
- **Dependency & structure cleanup:** Replace umbrella `futures` with
  `futures-util` (`default-features = false, features = ["std"]`), move unused
  `secrecy` out of the `smb` feature into `[dev-dependencies]`, and extract
  `compact` and `payload` internal modules from `backup`.
  [Migration](MIGRATION.md#0370-to-0380-streaming-payload-codecs-deduplicated-reads-and-dependency-cleanup).

## Unreleased - 0.37.0

- Add opt-in object read ceilings for authenticated, repository-bound manifests
  sealed with designated keys. Format-3 manifests written by graphql-orm-backup
  0.17.0 or later record measured sizes, so hosts can designate their current
  signing key. Hosts that seal manifests themselves must confirm the sizes first.
- Bound dedupe comparison reads by the confirmed source size.
- Document applying repository capacity limits to ORM object-index backfill.

## Unreleased - 0.36.0

- **Bounded verification and restore payload reads (Action needed if table or
  change-log payloads exceed `BackupCapacityLimits::buffered_bytes`):**
  - Bound table and change-log checksum verification in
    `verify_object_checksums` and `verify_manifest_and_objects` (including
    restore and compaction preflight) with
    `repository.capacity_limits().buffered_bytes` instead of
    `BackupByteLimit::Unbounded`, and check declared stream size hints before
    reading.
  - Enforce `BackupCapacityLimits::object_bytes` per chunk (and on declared
    size hints) while hashing deduplicated object sources during backup and
    during live metadata backfill in `OrmBackupObjectIndex` (configurable via
    `with_object_byte_limit` or `with_capacity_limits`), stopping immediately
    when exceeded rather than draining to EOF.
  - Bound `BlobStoreRestoreObjectSink` reads of existing live-store blobs and
    verified backup streams to the object's expected size, refusing metadata
    size mismatches before reading the body.
- **ORM object-index error hygiene:**
  - Format only the `BackupValue` variant type name (never raw column values)
    when `OrmBackupObjectIndex` encounters an unexpected column type for a UUID
    or string column.

## Unreleased - 0.35.0

- Exclude repository-only `.agents` files from the Cargo package (#545).
  [Migration](MIGRATION.md#0340-to-0350-cargo-package-contents)

## Unreleased - 0.34.0

- **No action** (refs #545). Make missing public API documentation an error in
  the backup library, including its optional ORM adapters.

## Unreleased - 0.33.0

- Inherit the workspace lint baseline, forbid unsafe Rust in crate targets,
  and document the remaining public backup API.

## Unreleased - 0.32.0

- Run the backup integration tests from the core, local, SQLite,
  PostgreSQL and SMB test binaries. ([#771](https://github.com/Dastari/graphql-orm/issues/771))

## Unreleased - 0.31.0

- The optional PostgreSQL ORM adapter can use canonical change-journal keys
  (#592). Canonical snapshots have a distinct sealed schema identity, so
  incrementals cannot extend a legacy chain or one with different live key
  storage types. The identity covers only the adapter's backup entities, and
  key storage mismatches name the table and column. Compaction requires the
  canonical feature for exact float decoding. Existing hosts keep legacy keys
  and hashes by default. [Migration](MIGRATION.md#0300-to-0310-canonical-postgresql-journal-keys)

## Unreleased - 0.30.0

- `orm-sqlite` and `orm-postgres` select the database handle type used by the
  ready-made adapter and object index, including when other workspace
  members enable additional ORM backends. Enabling both adapter features
  produces a compile-time diagnostic (#870).

## Unreleased - 0.29.0

- The ORM adapter and object index honor the database's external backup and
  restore setting. Backup orchestration and restore, including dry runs,
  refuse these databases before accessing the database or repository (follow-up
  to #731).

## Unreleased - 0.28.1

- The optional ORM adapter refuses target clears and restores from a read
  snapshot callback before it reaches the database (#831).

## Unreleased - 0.28.0 (breaking release)

The backup part of the single breaking release. See the
[migration guide](MIGRATION.md#0272-to-0280-breaking-release).

- **Breaking:** `PruneResult` and `DeleteSnapshotResult` gain
  `deleted_snapshot_ids`, the ids whose deletion completed, in ascending
  order. Both structs and `BackupError` are now `#[non_exhaustive]`, so later
  additions are not breaking. The `SnapshotDeletionObserver` of
  `prune_observed` and `delete_snapshot_observed` remains the record to rely
  on: it has the ids on every failure path, where no result is returned.
- **Breaking:** a snapshot the host's snapshot records do not admit is
  refused with the dedicated `BackupError::SnapshotNotAdmitted { snapshot_id,
  reason }` instead of `ManifestAuthenticationFailed`.
  `BackupError::is_snapshot_not_admitted()` keeps working.
- `OrmBackupAdapter::clear_restore_target` clears a PostgreSQL target in a
  transaction that sets `graphql_orm.change_journal` to `off`. ORM 0.187.0
  installs a `TRUNCATE` guard on journaled tables (#592) that admits only
  such a transaction; without this the clear would be refused on a journaled
  database. The clear is not journaled, as before. Requires ORM 0.187.0 for
  the optional ORM adapter. SQLite is unchanged.

## Unreleased - 0.27.2

- Install from a reviewed Git revision using the package inventory and release manifest.

## Unreleased - 0.27.1

Test-owned PostgreSQL containers are memory-capped; no runtime change.

- The PostgreSQL conformance harness starts its disposable container with a hard
  `--memory 4g --memory-swap 4g` limit. Library code, manifests, restore
  behavior and the public API are unchanged.

## Unreleased - 0.27.0

Declare Rust 1.97.1 as the minimum supported compiler; verify explicit feature graphs in CI.

## 0.26.0 (unreleased)

- Host-held snapshot records (#610). A seal proves the host once wrote a
  manifest, not that the snapshot is still wanted: a pruned snapshot that a
  repository writer put back used to verify, restore and count toward
  retention. `ManifestAuthenticator::with_known_snapshots` (the snapshots that
  are live) and `with_revoked_snapshots` (the snapshots the host deleted) now
  refuse such a snapshot on every manifest read, with a
  `ManifestAuthenticationFailed` error for which the new
  `BackupError::is_snapshot_not_admitted` is true. A revoked id is never
  sealed again.
  Without either record behaviour is unchanged.
- `prune_observed` and `delete_snapshot_observed` report each snapshot id to
  a `SnapshotDeletionObserver` before its first blob is deleted, so the host
  has every deleted id when the call fails partway, is cancelled, or
  completes but cannot release the repository lock. `DeletedSnapshotLog`
  collects the ids in memory. `prune` and `delete_snapshot` are unchanged.
- No existing public type changed: `PruneResult`, `DeleteSnapshotResult` and
  `BackupError` keep their fields and variants.
- `prune` refuses to run while a snapshot the records do not admit is listed.
  `delete_snapshot` removes such a snapshot by id without reading its
  manifest; every other manifest must still verify.
- With ORM 0.165.0 the ORM adapter's `restore_full` restores all tables in one
  transaction on PostgreSQL and SQLite and resets the runtime search index of
  every restored table (#574, #280). Requires ORM 0.165.0 for the optional
  ORM adapter.

## 0.25.0 (unreleased)

**Windows local roots — Action needed (Windows hosts):**
`LocalBackupRepository::new` and `LocalBackupRepository::open_existing` no
longer exist on Windows, so a Windows build that calls them fails to compile.
Call `LocalBackupRepository::new_trusted_windows_root` or
`LocalBackupRepository::open_existing_trusted_windows_root` instead, and only
when the host protects the repository root, its ancestors and descendants from
concurrent mutation. Links are not enforced as a security boundary in this
mode. Hosts that build `LocalStorageBackend` themselves call
`LocalStorageBackend::new_trusted_windows_root`. The no-follow guarantees below
apply to Unix; Unix hosts need no change. Windows conditional creation uses
atomic no-replace rename.

Unix conditional-create fallback retries the temporary unlink and rolls back on
persistent failure, returning an error rather than success with two links. A
failed rollback is a single-attempt error that must not be replayed.

Requires `graphql-orm-storage` 0.16.0, whose Unix local backend refuses keys
through filesystem links and pages listings with bounded work. No backup API
or behavior changes.

- Documented: a full restore reads each object blob from the repository three
  times and each table or change payload twice, by design; restored objects
  keep no content type on local or SMB storage.
  ([#540](https://github.com/Dastari/graphql-orm/issues/540))

## 0.23.0 (unreleased)

- PostgreSQL ORM restores resolve bare mixed-case entity table names with the
  shared ORM renderer. Clearing a restore target and checking its emptiness
  now address the same historically folded table as export/import, instead
  of failing with `42P01`. Requires ORM 0.159.0 for the optional ORM adapter.
  Manifest verification, schema preflight and RLS refusal behavior are unchanged.
- Tests cover a mixed-case PostgreSQL backup/export, target clear, emptiness
  preflight and restore round-trip (#716).

## 0.22.0 (unreleased)

Requires `graphql-orm-storage` 0.14.0, whose SMB handle close is
cancel-safe: a close that times out before its request is sent no longer
leaks the server handle. No backup API or behavior changes.

- Tests: a restore started while a prune holds the repository lock is refused
  and succeeds after it; a restore without the lock that races a prune fails
  before applying anything; objects with the same content written
  concurrently share one stored blob, with exactly one conditional create
  storing it, and all of them verify and restore.
  ([#540](https://github.com/Dastari/graphql-orm/issues/540))

## 0.21.0 (unreleased)

Requires `graphql-orm-storage` 0.13.0. Breaking: manifests whose counts do
not match their entries, and exports that list a table twice, are refused.
See [MIGRATION.md](MIGRATION.md).

- `validate_manifest_entries`, and so every manifest read and seal, refuses
  a manifest whose `table_count` is not its number of full table entries
  (zero for an incremental snapshot), whose `row_count` is not the sum of
  its payload entries' row counts, or that lists a table more than once
  among its tables or its changes. Every writer since the first release
  writes consistent counts.
  ([#540](https://github.com/Dastari/graphql-orm/issues/540))
- Restore refuses a table or change payload whose decoded entry count
  differs from its manifest entry's `row_count`, before anything is applied.
  ([#540](https://github.com/Dastari/graphql-orm/issues/540))
- `create_full_backup` refuses an adapter export that lists a table twice
  before writing anything, and the ORM adapter's `restore_full` refuses such
  an export instead of keeping only the last.
  ([#540](https://github.com/Dastari/graphql-orm/issues/540))
- A `BlobStoreBackupRepository` with a prefix lists `<prefix>/`, never the
  bare prefix, which as a string prefix also listed sibling repositories
  such as `<prefix>-other/` and spent the store's listing limits on them.
  ([#540](https://github.com/Dastari/graphql-orm/issues/540))
- `group_changes_by_table` groups incremental changes in one pass instead of
  scanning the groups for each change.
  ([#540](https://github.com/Dastari/graphql-orm/issues/540))
- `LocalBackupRepository::open_existing` checks its root without blocking
  the runtime. The `local` feature now enables `tokio`'s `fs` support, which
  `graphql-orm-storage`'s `local` feature already required.
  ([#540](https://github.com/Dastari/graphql-orm/issues/540))
- Storage 0.13.0 errors no longer put keys or paths in their messages, and
  its filesystem errors are retryable only for transient kinds; backup
  errors that wrap them inherit both.

## 0.19.0 (unreleased)

Requires `graphql-orm-storage` 0.12.0. See [MIGRATION.md](MIGRATION.md).

- On S3, a repository lock or content object whose conditional create has an
  unknown outcome now fails with a non-retryable error instead of being
  retried inside the SDK, where a retry after a lost success reported the
  writer's own lock as held (storage
  [#657](https://github.com/Dastari/graphql-orm/issues/657)).
- On S3, the first lock acquisition on a backend instance probes the
  provider's `If-None-Match` enforcement and fails closed, acquiring no
  lock, when the provider ignores the condition or the probe cannot
  complete (storage [#478](https://github.com/Dastari/graphql-orm/issues/478)).
- Restore tests cover a sink that returns success before reading an object
  to its end, which fails as unverified, and a change payload swapped after
  verification, which is never applied or compacted. The architecture and
  restore-semantics guides no longer describe SMB as creating restored
  objects at their final key with delete-on-close: since storage 0.11.0 a
  refused object is never readable at its key.
  ([#612](https://github.com/Dastari/graphql-orm/issues/612))
- The `lifecycle_safety` integration test requires the `local` feature, so
  every target builds in the native SMB configuration
  (`--no-default-features --features smb`).
  ([#662](https://github.com/Dastari/graphql-orm/issues/662))

## 0.18.0 (unreleased)

- Pin test-owned PostgreSQL images by digest. No runtime API or data migration.

## 0.17.0 (unreleased)

- `AcceptSealedLegacy` authenticates format-2 content without repository binding;
  use it only with keys never shared across repositories and legacy snapshot ids
  known from host records. Compaction requires an individual `TrustPinned`
  checksum for every format-2 input before creating a format-3 synthetic full.
- `TrustPinned` accepts format 1 and format 2 against independent host-held
  checksums; format 2 also requires its original seal. `TrustUnauthenticated`
  alone accepts format 1 without host-held authentication.
- Backup, incremental and compaction validate the repository identity under the
  lock before exporting or writing payloads. Incremental indexes derive object
  references from the exported changes and fail closed without that contract.

- Full backup derives object references from the exported table rows rather
  than a second database snapshot (#474). Custom indexes must implement
  `objects_from_full_export`; its default fails closed. The ORM index requires
  recorded checksums in those rows; it never backfills them from live bytes.
  Existing streaming source checksum checks remain in place.
- PostgreSQL export, restore emptiness checks and search rebuild refuse reads
  subject to row security instead of silently omitting rows (#526).
- `IncompleteRepositoryListing { reason }` distinguishes inconsistent listings
  from invalid manifest chains in pruning and deletion (#552).
- New format 3 seals bind manifests to an atomically created `repository-id`
  record (#610). Restore and verification compare that identity; hosts must pin
  it outside storage. Format 2 restores require explicit legacy trust.

## 0.16.0 (unreleased)

Requires `graphql-orm-storage` 0.11.0. See [MIGRATION.md](MIGRATION.md).

- On native SMB, content objects and locks written with
  `put_blob_if_not_exists` appear only once complete. Two backups that store
  the same content object at once no longer race on a partly written object:
  the second backup found the key taken while the first was still writing
  it, and could fail if it then read the object, or if the first write failed
  and removed it. ([#475](https://github.com/Dastari/graphql-orm/issues/475))
- The SMB guide describes the lock primitive as a non-replacing hard link of
  a complete temporary file instead of `FILE_CREATE`.

## 0.15.0 (unreleased)

Requires `graphql-orm-storage` 0.10.0. See [MIGRATION.md](MIGRATION.md).

- Storage listing prefixes are plain string prefixes on every provider. A
  `BlobStoreBackupRepository` with a prefix now lists only keys below
  `<prefix>/`; listing the repository `repo` previously also returned keys of
  a sibling prefix such as `repo-other/` unchanged, on S3 and SMB already and
  now on local storage too.
- `prune` and `delete_snapshot` delete only keys inside the snapshot's
  `snapshots/{id}/` directory and the content directory `objects/sha256/`. A
  sibling such as `snapshots/{id}-copy/` or `objects/sha256-legacy/`, which a
  string prefix also matches, is left alone instead of being deleted.

## 0.14.0 (unreleased)

Breaking: lock records, locked restore and verification, write-side capacity
limits and stricter snapshot lifecycle checks. See [MIGRATION.md](MIGRATION.md).

- Snapshot lifecycle (#481): `prune` refuses `KeepPolicy { keep_last: 0 }`
  with the new `InvalidRetentionPolicy` error before touching the repository;
  previously it deleted every snapshot. Full and incremental backups now refuse
  a snapshot id that already has a manifest or any payload with the new
  `SnapshotExists` error, under the lock and before any write; previously a
  reused id overwrote the existing snapshot's table payloads. Compaction
  reports the same error instead of `InvalidManifestChain`. Incremental
  backups load and authenticate the parent's whole chain before exporting or
  writing, and refuse a missing parent or one recorded for another
  application, backend or schema hash.
- Orphaned payloads (#481): a backup, incremental backup or compaction that
  fails or is cancelled before its manifest write removes the snapshot
  payloads it wrote. `prune` removes blobs in `snapshots/{id}/` directories
  that have no manifest, reported as `PruneResult::deleted_orphan_blobs`, and
  aborts if such a directory's manifest is stored but was not listed.
- Restore and verification are locked (#480): `restore_snapshot`,
  `restore_objects`, `verify_manifest_and_objects` and
  `verify_object_checksums` (and their `_with_options` forms) hold the
  repository lock while they read, so a concurrent prune, snapshot deletion or
  compaction can no longer delete the blobs they read. They fail with
  `RepositoryLocked` while another operation holds the lock; restore reports
  it as a validation-stage failure. The lock is exclusive, so these operations
  no longer run concurrently with each other or with backups.
- Read credentials are no longer enough by default: taking the lock writes
  `locks/repository.lock`. Read-only repositories opt out explicitly with
  `RepositoryLockMode::AssumeNoConcurrentWriters` in the new `RestoreOptions`
  (`restore_snapshot_with_options`, `restore_objects_with_options`) or in
  `VerificationOptions::lock_mode`. The caller then guarantees that no prune,
  deletion or compaction runs concurrently.
- Restore and verification accept a `BackupCancellation`
  (`RestoreOptions::cancellation`, `VerificationOptions::cancellation`); a
  cancelled run stops at its next read or apply call and releases the lock.
  Dropping a restore or verification future leaves the lock in place.
- Lock owner records and recovery (#477): the lock blob now holds a
  `RepositoryLockOwner` record (random run id, best-effort host, process id,
  operation, optional `RepositoryLockOptions::owner_label`, acquisition time).
  `RepositoryLocked` carries the holder's record. `read_repository_lock`
  inspects the lock and `break_repository_lock` removes a lock left by a
  crashed run only when it names the operator-confirmed run id and is at least
  `min_age_seconds` old; locks without an owner record still need offline
  removal. Nothing expires automatically. `RepositoryLock::release` leaves a
  lock that no longer names its run in place and returns
  `RepositoryLockNotHeld`; this narrows, but cannot close, the window after an
  operator breaks a live run's lock, so break a lock only after stopping every
  writer. `owner_label` is limited to `MAX_LOCK_OWNER_LABEL_BYTES` (1024)
  bytes without control characters and refused with
  `InvalidRepositoryLockOptions` before any write. Owner records ignore
  unknown fields, so later releases can add fields.
- Cancellation (#477): `BackupExecutionOptions::cancellation` takes a
  `BackupCancellation`. Cancelling it stops a backup, incremental backup or
  compaction at its next safe point, lets object uploads already in flight
  finish without starting new ones, removes its payloads, releases the lock
  and returns `Cancelled`. Dropping the future still leaves the lock, now with
  its owner record. An object upload failure likewise lets the other
  in-flight uploads finish before the error is returned.
- `write_manifest` never overwrites: it creates the manifest with an atomic
  conditional write and fails with `SnapshotExists` for an existing id.
  `write_manifest`, `load_manifest` and `load_manifest_chain` take no lock.
- A completed operation whose lock release fails now returns
  `LockReleaseFailed`, naming the run still holding the lock and, for backups
  and compaction, the committed snapshot, instead of the bare release error.
  A failed or cancelled operation whose release also fails returns the new
  `LockNotReleased`, which keeps both errors and names the run whose lock to
  break; previously the release failure was dropped.
- Write-side capacity limits (#476): backups, incremental backups and
  compaction check every payload against the repository handle's
  `BackupCapacityLimits` before writing, and fail with the new
  `BackupCapacityExceeded` error naming the payload and the
  `BackupCapacityLimitKind`. Decoded per-payload and per-stage sizes and
  declared object sizes are checked before anything is written; compressed
  payloads stop at `buffered_bytes` while they are encoded instead of being
  buffered without bound; manifests larger than `buffered_bytes` are refused.
  Previously a backup could succeed and then fail to restore with the same
  limits.
- New `BackupCapacityLimits::object_bytes` per-object limit, unbounded by
  default. Backups enforce it on declared and streamed sizes, aborting the
  conditional create; object restore, verification and compaction refuse
  stored objects over it. Object restore also caps its second, sink-facing
  read at the limit.

## 0.13.0 (unreleased)

Breaking: manifests are authenticated with a host-held key and restore targets
are constrained. See [MIGRATION.md](MIGRATION.md) and the
[trust model](docs/architecture.md#trust-model).

- Security: restore, object restore, verification, compaction, pruning and
  snapshot deletion trusted any manifest whose plain SHA-256 checksum matched.
  Anyone able to write the backup repository could therefore recompute the
  checksum and choose every restored row, and every live-store key that
  `BlobStoreRestoreObjectSink` overwrote. Manifests are now sealed with
  HMAC-SHA256 under an HKDF-derived key from a host-held `ManifestKey`, and
  every manifest read verifies the seal before using the manifest.
- Added `ManifestKey`, `ManifestAuthenticator` (with key rotation through
  `with_previous_key`), `LegacyManifestPolicy`, `ManifestMac`,
  `authenticate_manifest`, `verify_manifest_authenticity` and
  `validate_manifest_entries`. Repository handles carry the authenticator:
  `LocalBackupRepository::with_manifest_authenticator`,
  `BlobStoreBackupRepository::with_manifest_authenticator`, and the new
  `BackupRepository::manifest_authenticator` method, whose default returns
  `None`. Without an authenticator, every manifest read and write fails with
  `ManifestAuthenticationRequired`, and backups refuse before writing.
- Manifest format version 2 adds the `authentication` seal. Readers reject
  unknown fields and unsupported versions, and bind each manifest to its path:
  `load_manifest` refuses a manifest whose snapshot id differs from the
  requested one. Format 1 (legacy) manifests are refused with
  `LegacyManifestRefused` unless the host selects `TrustPinned` or
  `TrustUnauthenticated`.
- Content keys must match their entries: object keys must be the
  `objects/sha256/...` address of their own digest, and table and change keys
  must be their own snapshot's key for a single-segment table name. Digests
  must be lowercase SHA-256 hex. Backups refuse invalid table names, digests
  and object storage keys before writing.
- `restore_objects` authenticates the manifest it is given, then validates
  every live-store key with `graphql-orm-storage` key rules and the new
  `RestoreObjectSink::check_restore_target` before restoring any object.
- `BlobStoreRestoreObjectSink::new` takes a required `RestoreKeyScope`. The
  sink writes only inside it, creates objects with an atomic conditional write,
  leaves identical existing content in place and fails with
  `RestoreObjectConflict` instead of overwriting different content.
- Restore and compaction check each table and change payload's digest on the
  exact bytes they decode, not only during the earlier verification read, so a
  repository that serves different bytes on a later read cannot inject rows or
  have them sealed into a synthetic full.
- `restore_objects` streams each object through a digest check that fails at
  the end of the stream on a mismatch, so the sink's conditional create aborts
  before committing. Buffering sinks no longer receive mismatched bytes, and a
  sink that returns success without reading the whole object fails with
  `ChecksumMismatch`.
- `prune` and `delete_snapshot` refuse a handle without an authenticator
  before acquiring the repository lock, so they write nothing.
- `compact_chain` refuses a `snapshot_id` that already has a manifest, with
  `InvalidManifestChain`, instead of overwriting that snapshot.
- Snapshot listings recognise only canonical lowercase hyphenated snapshot ids
  in manifest keys.
- New `BackupError` variants: `ManifestAuthenticationRequired`,
  `InvalidManifestKey`, `ManifestAuthenticationFailed`,
  `LegacyManifestRefused`, `UnsupportedManifestFormat`,
  `ManifestSnapshotMismatch`, `InvalidManifestEntry`, `RestoreTargetRejected`
  and `RestoreObjectConflict`.
- `verify_manifest_checksum` and `verify_object_checksums` are unchanged in
  purpose but now documented as integrity checks, not authentication.
  `verify_object_checksums` also validates entry namespaces.

## 0.12.1 (unreleased)

- Security ([GHSA-439h-2cx8-xwgx](https://github.com/Dastari/graphql-orm/security/advisories/GHSA-439h-2cx8-xwgx)): `prune` and `delete_snapshot` derive retention,
  dependency checks and object reachability from the snapshot listing, so a
  truncated listing made them delete live snapshots or their objects. Both now
  fail closed with `InvalidManifestChain`:
  - before deleting any snapshot or object, when a listed manifest's parent is
    stored but was not listed, or when re-listing manifests gives a different
    set (for example, a child that a listing hid would otherwise let its parent
    be deleted or expired); and
  - before the object sweep, when manifests re-listed after snapshot deletion
    are not exactly the retained snapshots. Expired snapshots may already be
    deleted at that point; no object is.

  A listing truncated identically on every read cannot be detected here.
  Storage 0.8.1 fixes the SMB cause: forged unsigned status responses and
  listings that skipped an unreadable directory.
- No API, manifest, repository-format or data migration change.

## 0.12.0 (unreleased)

- Align the optional adapter's concrete ORM public types with ORM 0.80.0 and
  canonical operation catalog 0.6.0. No backup/restore, storage, persistence or
  manifest-format changes; no data migration required.

## 0.11.1 (unreleased)

- Repair the package release identity after the snapshot-format reference gained
  ORM DateTime row-value documentation following the immutable 0.11.0 tag.
- Align the package manifest, workspace requirement, lockfile, installation
  example and generated inventory. No new breaking changes: Rust API, SDL,
  snapshot format, persistence, runtime behavior and feature defaults are unchanged.

## 0.11.0 (unreleased)

Companion ORM: `graphql-orm` **0.71.0**.

- Full snapshots back up and restore composite-key tables, including the
  ORM-owned link tables of many-to-many runtime relations. A composite row's
  identity is the canonical JSON array of its key parts, for example
  `["a","1"]`. Single-column identities are unchanged.
- Breaking (behaviour): `compact_chain` refuses a chain whose incremental
  changes touch a composite-key table, with `InvalidManifestChain`. The change
  journal cannot name composite rows, so compacting such changes would
  resurrect or duplicate rows. Manifests carry no key descriptors, so a table
  counts as composite when every row identity in the base snapshot is such an
  array. Back these tables up with full snapshots.
- Breaking (behaviour, through `graphql-orm` 0.71.0): restores with an orphan
  reference, or an `EmptyDatabase` restore into an occupied table, are refused
  before any table is written.

## 0.10.0 - 2026-10-15

- Breaking: compatibility stream buffering and buffered repository reads default
  to 64 MiB per body; database decoding defaults to 256 MiB per payload and
  512 MiB aggregate decoded bytes per manifest stage. Large legitimate inputs
  require reviewed finite overrides or an explicit unbounded opt-in.
- Added typed capacity failures, bounded incremental zstd decoding and native
  local stream delegation. These byte limits do not guarantee bounded RSS for
  buffered providers, parsed data or accumulated application state.
- Optional ORM object-index metadata backfill now hashes/counts native streams
  without whole-blob collection. Its direct buffered loader has a configurable
  finite cap; native object streaming remains supported beyond that cap.
- New/deduplicated and compacted object entries use observed verified byte sizes.
  Historical sizes remain advisory; restore streams a checksum/count preflight
  and normalizes sink metadata without rewriting existing manifests.

## 0.9.0 - 2026-10-15

- Added typed snapshot-restore failure progress for validation, preparation and
  apply phases, preserving the original error as a source with a safe primary
  display. Earlier reported-complete stages and a possibly partial failed apply
  are explicit; progress is not an automatic resume checkpoint.
- Breaking: `restore_snapshot` failures now return `RestoreStageFailed` around
  the original cause. Update error matches and exhaustive `BackupError` matches.
- Documented disposable staging-target recovery and the separate database/object
  restore boundaries. Whole-chain atomicity or rollback is not promised.
- Added later-stage parse and partial-adapter fault regressions, including dry
  run, rejection of retry into a dirty target and recovery into a fresh target.

## 0.8.0 - 2026-10-14

- Fixed S-005 writer exclusion: existing locks never expire automatically,
  preventing stale takeover from removing a running writer's lock.
- Breaking: lock handles borrow their repository, are no longer cloneable or
  comparable, and release through `release()` with no repository argument.
- Lock release requires explicit single-attempt deletion; custom defaults fail
  closed, S3 disables SDK operation retries and SMB avoids reopening a lock path
  after a possibly applied mutation. Ambiguous failures require offline recovery.
- Uses storage 0.7.0 so custom `BlobStore` conditional creation also fails closed.
- Custom repository conditional creation now fails closed unless an atomic
  implementation is supplied. Built-in local, SMB and S3 creation is retained.
- Documented coordinated upgrade and offline lock recovery in the migration
  guide; snapshot formats and restore preflight are unchanged.

## 0.7.2 - 2026-08-31

- Refreshed the package's maintained workspace handoff to the current ORM,
  storage, and authorization revisions. Backup APIs, snapshot manifests,
  repository layout, restore behavior, and feature defaults are unchanged.
- This patch establishes a new immutable package tag because maintained files
  under the package source tree changed after 0.7.1. No schema or data
  migration is required.

## 0.7.1 - 2026-08-13

- Published the maintained backup configuration catalogue, provider-neutral
  examples, and current monorepo navigation. The manifest wire, repository
  layout, public API, and restore semantics are unchanged.
- Aligned current workspace guidance with `graphql-orm` 0.22.0 and
  `graphql-orm-storage` 0.6.1. No schema or data migration is required.

## 0.7.0

- Consolidated into the `graphql-orm` workspace and aligned the public storage
  type universe with `graphql-orm-storage` 0.6.0 through one workspace path.
- Lock acquisition now treats a winner that is temporarily unreadable after an
  atomic conditional-create collision as locked. It never deletes or replaces
  a lock whose age cannot be proved.
- Retained the backup API, manifest format, repository key layout, and
  fail-closed restore preflight from 0.6.0.

## 0.6.0

- Aligned the optional ORM integration with `graphql-orm` 0.16.0 at reviewed
  commit `dd68a001f47f04178bf3389dd47ee952faa6ecf0`.
- Confirmed that revision's optional `auth-agql` bridge pins `agql-auth`
  0.12.0 at `3f3b0c5365adfbe436514a681d977b600991b797`. Authorization remains
  host-owned, so this crate does not enable or directly depend on
  `agql-auth`.
- Renamed the SQLite and PostgreSQL conformance targets to reflect the
  `graphql-orm` 0.16 type universe.
- The public backup API, manifest format, repository key layout, restore
  preflight, and storage revision are unchanged from 0.5.0.

## 0.5.0

- Aligned the optional `graphql-orm` integration with the reviewed
  `graphql-orm` 0.15.0 commit
  `6beef53633befd90a4d4810887a3e4640dc4ad91`; the reviewed
  `graphql-orm-storage` 0.5.0 revision is unchanged.
- Added `orm-sqlite` and `orm-postgres` convenience features for selecting the
  adapter's exact backend while preserving `orm` for host feature unification.
- Added fail-before-write restore preflight: applying and dry-run restores now
  compare the manifest backend/schema hash with the target adapter before
  target-emptiness checks or imports.
- `GraphqlOrmBackupAdapter::restore_full` now receives the source manifest's
  `GraphqlOrmBackupSchema`, allowing adapters to repeat schema validation at
  the import boundary.
- Adapter-level column policy overrides now reject unknown columns and any
  `Include -> Redact -> Exclude` policy weakening. Effective overrides
  participate in the backup schema hash.
- Applying through `OrmBackupAdapter` now rejects restore contexts that do not
  request both administrative policy and change-journal suppression. Database
  roles and database-native policies remain host responsibilities.
- Added SQLite and disposable-PostgreSQL conformance coverage using two
  dependency-owned private schema modules without generated GraphQL roots.
  The fixture covers a nullable UUID reference, nullable JSON, redaction,
  exclusion, adapter policy overrides, consistent export, manifest
  verification, dependency-ordered empty-target restore, and exact object
  restore through a separate sink.
- The manifest format and repository key layout are unchanged. Backups created
  with adapter-level policy overrides under 0.4.x require the compatibility
  handling described in `MIGRATION.md`.

## 0.4.0

- Enabled native SMB repositories through the storage crate's `smb` feature
  and `BlobStoreBackupRepository`; transport code remains in storage.
- Added backward-compatible streaming methods to `BackupRepository`,
  `BackupObjectIndex`, and `RestoreObjectSink`.
- Full backup, verification, and object restore now stream referenced objects
  and compute checksums incrementally.
- Added Samba lifecycle coverage for full create/load/list, verify, database
  and object restore, prune, delete, and simultaneous repository locking.
- The snapshot format and repository key layout are unchanged.
- Added migration guidance for streaming trait defaults, native-versus-mounted
  SMB configuration, dependency-source identity, release order, and host
  authorization boundaries.
- Pinned `graphql-orm-storage` 0.5.0 to the reviewed native-SMB release commit.

## 0.3.1

- Pinned `graphql-orm` 0.6.1 and `graphql-orm-storage` 0.4.0 to reviewed full
  Git commit revisions so downstream builds do not advance when either
  repository's default branch changes.
- Standardized dependency URLs on the canonical `.git` form so applications
  can use the same source identities and avoid duplicate crate instances.
- This release changes no public Rust API, backup format, snapshot layout, or
  restore behavior.

## 0.3.0

- Added the optional `orm` feature with a generic [`OrmBackupAdapter`] that
  bridges the `graphql-orm` `GraphqlOrmBackupRuntime` implementation on
  `Database` to this crate's `GraphqlOrmBackupAdapter` contract: schema
  snapshots, consistent full export, empty-target detection, and full restore.
  Incremental export/restore report `UnsupportedOperation` until a
  change-journal integration lands.
- Added `OrmBackupAdapter::with_column_backup_policy` so hosts can exclude or
  redact columns whose database types the export cannot round-trip yet (for
  example PostGIS geometry) without editing entity metadata, which would
  change migration-planning inputs. `ColumnBackupPolicy` is re-exported behind
  the `orm` feature.
- Added `OrmBackupAdapter::clear_restore_target` so hosts can replace an
  existing database before an empty-database restore. PostgreSQL clears with
  one `TRUNCATE ... CASCADE`; SQLite suspends `PRAGMA foreign_keys` on a
  dedicated connection around a child-first delete transaction because
  `RESTRICT` foreign keys are enforced immediately on both backends.
- Added `OrmBackupObjectIndex` (also behind `orm`), a `BackupObjectIndex` over
  one backup-enabled object metadata table plus the application's primary
  `BlobStore`. Hosts supply table and column names; rows without a valid
  recorded SHA-256 are hashed from the loaded blob bytes at listing time.
- Added `BlobStoreRestoreObjectSink`, a `RestoreObjectSink` that writes object
  bytes back to a `graphql-orm-storage` `BlobStore` at each object's original
  storage key.
- Added `delete_snapshot` and `DeleteSnapshotResult`: deletes one snapshot
  under the repository writer lock, refuses when another manifest depends on
  it, and removes object blobs no remaining snapshot references.
- Added `BackupError::Database` for database adapter failures with an
  operation-context message.
- Manifest and object verification plus backup object writes now iterate owned
  key/checksum pairs so the returned futures stay fully `Send`-generalizable
  inside async GraphQL resolvers.

## 0.2.0

- Replaced the crate-local filesystem repository internals with
  `graphql-orm-storage` blob stores; added `BlobStoreBackupRepository` so any
  storage blob provider can back a repository.
- Expanded crate documentation.

## 0.1.0

- Initial release: full backups, compressed snapshots and manifest chains,
  restore orchestration, incremental backups and synthetic-full compaction,
  repository locking, and retention pruning.
