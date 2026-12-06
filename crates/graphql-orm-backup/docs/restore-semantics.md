---
title: "Restore Semantics"
kind: reference
status: active
owner: graphql-orm-backup-maintainers
last_reviewed: 2026-12-04
review_by: 2027-02-01
supersedes: []
---

# Restore Semantics

## Externally managed databases

Use the ORM's
[external backup and restore setting](../../../docs/reference/graphql-orm/backup-runtime.md#externally-managed-backup-and-restore)
for databases whose backup and restore are owned by another product.
`OrmBackupAdapter` returns `BackupError::BackupRestoreExternallyManaged`
(code `BACKUP_RESTORE_EXTERNALLY_MANAGED`) before reading or writing the
database or the snapshot repository. This covers full and incremental
backups, target checks and clears, and both applying and dry-run restores.
`OrmBackupObjectIndex` also refuses when its database has opted in.

## Supported Modes

The default applying mode restores into an empty target:

```rust
RestoreMode::EmptyDatabase
```

Dry-run restore is also supported:

```rust
RestoreMode::DryRun
```

Dry run loads and validates the manifest chain, verifies payload checksums, decompresses table and
change payloads, compares the manifest backend/schema hash with the target, and
parses JSON Lines without calling database restore methods.

In-place restore and replacement remain future work.

## Restore Context

Restore runs under an explicit context:

```rust
pub struct RestoreContext {
    pub mode: RestoreMode,
    pub disable_policies: bool,
    pub disable_change_journal: bool,
}
```

The default empty restore context requests application-policy and
change-journal suppression because restore is an administrative data
operation, not a GraphQL user mutation. `OrmBackupAdapter` rejects applying
contexts that do not request both.

The ORM row importer does not use generated GraphQL/repository mutation paths.
The flags do not authorize restore, change the connection's database role, or
bypass database-native row-level security. Those remain host responsibilities.

## Trust

Restore trusts a manifest only after verifying its host-keyed seal, its
snapshot id against its path, its format version and its entry namespaces.
See the [trust model](architecture.md#trust-model). Without a configured
`ManifestAuthenticator` restore fails with `ManifestAuthenticationRequired`
before reading any manifest. Unauthenticated legacy manifests are refused
with `LegacyManifestRefused` unless the host opts in with a
`LegacyManifestPolicy`.

## Safety Rules

- Load and validate the selected manifest chain before writing.
- Authenticate every manifest in the chain and bind it to its path before
  writing.
- Verify object checksums before final success. By default `restore_snapshot`
  verifies every unique object blob referenced across the manifest chain before
  writing to the database; opt out with `restore_snapshot_with_config` and
  `RestoreObjectVerification::SkipObjects` only when the host verifies or
  restores objects separately (`verify_manifest_and_objects` or
  `restore_objects`) before publishing the staging database.
- Verify table and change payload checksums against the stored compressed
  bytes, both during chain validation preflight (streaming SHA-256 and
  `buffered_bytes` limit, without decompression) and again on the exact bytes
  buffered for decoding.
- Decompress table payloads only after checksum verification.
- Refuse a manifest backend/schema hash that differs from the target before
  checking emptiness or writing.
- Refuse `EmptyDatabase` restore when the database adapter reports a non-empty target.
- Preserve primary keys.
- Preserve created and updated timestamps where entities define them.
- Restore rows in dependency order.
- Do not emit change journal entries during restore.
- Do not run normal GraphQL row policies during restore.
- Refuse non-empty target databases in `EmptyDatabase` mode.
- Refuse a snapshot the host's snapshot records do not admit (a revoked id, or
  one missing from the known-snapshot list) before writing.

## Canonical PostgreSQL key compatibility

The canonical backup schema identity includes the live PostgreSQL type and
type modifier for each single-column primary key in the backup. Dry-run and
applying restore return `CanonicalKeyStorageMismatch` when those key entries
match by table and column and a storage type or modifier differs. The error
identifies the affected table and column. Differences in the set of key
entries return `RestoreSchemaMismatch`. Both errors occur before checking
target emptiness or writing data.

## Atomicity

What a failed restore leaves behind depends on the database adapter:

| Target | Full restore (`restore_full`) | After a failure |
| --- | --- | --- |
| PostgreSQL, SQLite through `OrmBackupAdapter` | One transaction for all tables, including the row-count and row-hash checks | The target is unchanged; retry without cleanup |
| SQL Server, or any host-written adapter | Whatever the adapter implements; may commit table by table | The target may be partly restored |

An adapter that cannot restore in one transaction should keep readers and
writers away from the target while it restores, and leave evidence of a
restore that did not finish. Stored-size and SHA-256 checksum checks still run
before any write, but full-stage decompression, `decompressed_bytes`/`stage_bytes`
limit checks, JSON decoding, and manifest row-count verification run lazily per
table as `restore_full` pulls each table from `BackupTableExportSource`. A
failure in a later table therefore arrives after earlier tables have already
been handed to `restore_full`: `OrmBackupAdapter` on PostgreSQL and SQLite
rolls back atomically, whereas custom host adapters without a single write
transaction must roll back or discard and recreate the staging target
externally. For SQL Server, `graphql-orm` provides both:
`Database::begin_restore` returns a guard that holds an exclusive application
lock which every ORM transaction and statement takes in shared mode, and
records a marker row that keeps them refused after a crash until
`resume_restore` and `finish`. Run the adapter's restore statements through
that guard.

A chain restore is still several stages: the full stage, then each incremental
stage. Only the full stage of `OrmBackupAdapter` is atomic; the orchestration
does not hold a transaction across stages and reports how far a failed chain
got in `RestoreFailureProgress`.

`OrmBackupAdapter` also clears the runtime search index of every restored
table and marks it `building`, in the restore's transaction. Backfill those
indexes before serving search.

## Object Restore

Database restore and object restore are separate. `restore_snapshot` restores table/change payloads
through `GraphqlOrmBackupAdapter`. `restore_objects` loads verified object blobs and passes them to
a caller-supplied `RestoreObjectSink` so applications can choose how to rehydrate their primary
object store.

Before restoring any object, `restore_objects` authenticates the manifest it
is given, requires every object's live-store key to be a valid
`graphql-orm-storage` key (no empty, `.` or `..` segments, absolute paths,
backslashes or NUL), and calls `RestoreObjectSink::check_restore_target` for
every object. A rejected key fails with `RestoreTargetRejected` before the
sink receives bytes.

`BlobStoreRestoreObjectSink` takes a `RestoreKeyScope`. It writes only keys
below the scope's prefixes (whole segments: `media` permits `media/a` but not
`media-old/a`), or anywhere in the store for `RestoreKeyScope::entire_store()`,
which suits a store that holds only restored objects. It creates each object
with an atomic conditional write and never overwrites: a key that already
holds the same bytes is left in place, and a key that holds different bytes
fails with `RestoreObjectConflict`. Restore into an empty staging namespace.

`restore_objects` invokes `RestoreObjectSink::restore_object_stream`
concurrently across up to `DEFAULT_OBJECT_CONCURRENCY` (8) objects at a time by
default. Effective sink concurrency is bounded by both
`RestoreObjectsConfig::object_concurrency` (through
`restore_objects_with_config`) and `RestoreObjectSink::max_concurrency`
(configurable on `BlobStoreRestoreObjectSink` via `with_max_concurrency`).
Sinks relying on the buffered default of `restore_object_stream` may therefore
buffer up to `concurrency × buffered_byte_limit()` bytes at once; set
concurrency to `1` for non-reentrant or strictly sequential sinks. After the
first failure or cancellation, `restore_objects` stops scheduling new object
writes while awaiting writes already in flight before releasing the repository
lock.

The object stream handed to a sink fails at its end when its bytes do not
match the manifest digest, and `restore_objects` then returns
`ChecksumMismatch`. A bundled `BlobStore` discards such a write, and none of
them makes the refused object readable at its key: local storage and SMB
write a hidden temporary file and publish it only after the whole body, and
S3 sends its committing request only after the body ends. Before
`graphql-orm-storage` 0.11.0, SMB created the object at its final key with
delete-on-close set, so a concurrent reader of the live store could read it
until the delete took effect
([#475](https://github.com/Dastari/graphql-orm/issues/475)). Buffering sinks
never receive the bytes. A custom streaming sink must likewise discard a
body whose stream ends in an error. A sink that returns success without
reading the whole stream also fails with `ChecksumMismatch`.

`BlobStoreRestoreObjectSink` passes each object's manifest `mime_type` as the
`content_type` of its write. S3 stores it. Local and SMB storage ignore it,
since a file has no content type there, so an object restored to them keeps
its bytes and key but no content type; serve the type from the host's own
object records. This is accepted behaviour.

### Repository reads

A full restore reads each table or change payload from the repository twice:
once during `Validation` preflight (streaming SHA-256 and `buffered_bytes`
check across the entire chain, without decompression or JSON decoding, so a
corrupt or oversized later incremental is refused before any adapter write) and
again on the exact bytes buffered for streaming zstd and JSONL decoding (per
table on demand inside `restore_full` for applying full stages, and during
`Preparation` for `DryRun` and incremental stages).

By default (`RestoreObjectVerification::VerifyBeforeWrite`), `restore_snapshot`
also verifies each unique object `content_key` across the manifest chain once
during `Validation` (deduplicated across manifests, with `repository-id` checked
once per chain), and `restore_objects` then deduplicates its preflight
size/digest verification across unique `content_key`s in the manifest before
opening a digest-checked stream per object entry for the sink with bounded
concurrency. Hosts that verify or restore objects separately before publishing
the staging database can opt into `RestoreObjectVerification::SkipObjects` via
`restore_snapshot_with_config` to avoid downloading object blobs during
`restore_snapshot`.

This is accepted and intended. A repository can serve different bytes on a
later read than it served to preflight verification, so every read whose bytes
are used is checked again, and an object's verified size is known before the
sink sees any of it. Plan restore time and repository egress for twice the
database payload bytes plus up to three reads of unique object bytes (or twice
the unique object bytes when `RestoreObjectVerification::SkipObjects` is used
with `restore_objects`, plus one additional read per duplicate object entry
during sink streaming). A single verified streaming pass for objects would need
a sink that can stage and roll back unverified bytes, which the
`RestoreObjectSink` contract does not require.

A successful database restore does not imply that external objects,
credentials, provider continuations, application reconciliation, or runtime
readiness exist. Hosts must verify and reconcile those separately.

## Future Replacement Mode

Future in-place restore must require:

- explicit operator confirmation
- pre-restore backup
- application quiescing or maintenance mode
- rollback strategy
- audit event
