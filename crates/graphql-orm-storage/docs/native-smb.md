---
title: "Native SMB2/SMB3 Blob Storage"
kind: reference
status: active
owner: graphql-orm-storage-maintainers
last_reviewed: 2026-12-03
review_by: 2027-02-01
supersedes: []
---

# Native SMB2/SMB3 Blob Storage

The `smb` feature provides `SmbStorageBackend`, a direct network `BlobStore`.
It does not use a mapped drive, OS mount, `mount.cifs`, Samba CLI, privileged
container, C library, or FFI.

## Client selection

The backend uses the MIT-licensed pure-Rust `smb` (smb-rs) client. Storage
0.7.4 owns a direct-path copy of registry version 0.10.2 under `vendor/smb`.
Only the directory-stream runtime hunks from upstream commit
`f4524d032c8951cc288e1c8231ad68588583abda` are backported: retained notification
permits avoid a lost wake, and an idle producer observes receiver closure.
An already in-flight request is not promised immediate cancellation.

Storage 0.8.1 adds one owner-local security patch for
[GHSA-439h-2cx8-xwgx](https://github.com/Dastari/graphql-orm/security/advisories/GHSA-439h-2cx8-xwgx),
recorded as `PATCHES/ghsa-439h-2cx8-xwgx.patch`. It is not an upstream
backport: upstream smb-rs has the same ordering. See
[response verification](#response-verification).

Storage 0.9.0 adds a second owner-local patch,
`PATCHES/resource-bounds-and-server-identity.patch`, applied after the first. It
bounds the client state a server can make the worker hold, closes a connection
whose transport failed instead of retrying it in a loop, refuses a directory
reply larger than the buffer it requested, adds an optional server-GUID pin to
`ConnectionConfig`, and wraps the password in its zeroizing secret before any
fallible step. See [server identity](#server-identity) and
[resource bounds](#resource-bounds).

Storage 0.10.0 adds a third owner-local patch,
`PATCHES/server-response-errors.patch`. Four server-reachable panics become
typed errors: a transform nested inside a decrypted or decompressed payload
(`InvalidMessage`), an async response header without an async ID
(`InvalidMessage`), a file opened on a printer share (`UnsupportedOperation`;
dropping the handle closes it), and a session key shorter than 16 bytes
(`InvalidState`). MS-SMB2 would right-pad a short session key with zeros; the
client fails closed instead of deriving signing and encryption keys from it.

Storage 0.13.0 adds `PATCHES/share-access-override.patch`, applied after the
test-only `PATCHES/test-image-digest.patch`. `FileCreateArgs` gains an optional
share-access override; without one, a create keeps the share type's default.
The temporary-file sweep uses it to open a candidate exclusively, so a file
another handle still has open is skipped rather than deleted.

Storage 0.14.0 adds `PATCHES/cancel-safe-close.patch`, applied last. Upstream
`ResourceHandle::close` marked a handle closed before sending CLOSE, and the
destructor skips a closed handle, so a close that was cancelled or failed
before CLOSE was sent, for example an operation timeout while the request
waited for a credit, left the server handle open for the rest of the session.
A handle is now marked closed only once CLOSE has been handed to the
connection; until then it stays open, and dropping it sends CLOSE in the
background on the same session. A second close while one is in progress is
refused. Destructors never need a current Tokio runtime: a dropped handle
offers its CLOSE, without blocking, to a per-connection cleanup queue that one
task on the connection's runtime drains, so a handle dropped after
`Runtime::block_on` returned is closed once that runtime runs again. The
queue is bounded: it holds at most 256 pending closes, runs them one at a
time, and abandons a close that has not finished within the connection's
timeout, for example one whose credits are never granted. A queued close
holds only a weak reference, so it never keeps the connection, session or
socket alive, and the queue ends, dropping pending closes, when the
connection is closed or its last owner drops. A close refused because the
queue is full or shut down, abandoned at its deadline, or dropped at shutdown
is counted and logged at debug level; the server releases that handle when
the session ends. Tree, session and connection destructors spawn their disconnect, logoff
and worker stop only on a current runtime, and otherwise log and leave them
to the server, instead of panicking. `Client::close` now attempts every tree disconnect, channel close,
logoff and connection close, returns the first failure and logs the others,
instead of stopping at the first failed tree disconnect and ignoring the
rest. The managed Samba suite stalls a close behind a request whose credit
charge the connection cannot grant, cancels it, drops the handle and checks
that an exclusive open of the same path then succeeds on the same session. A
second case cancels the close inside `Runtime::block_on` and drops the handle
on a thread with no runtime, then checks that an exclusive open succeeds on
the same session and that drops after the session closed, or after the
runtime shut down, do not panic. A third checks that `Client::close` reports
a failed logoff and connection close.

Storage 0.15.0 adds `PATCHES/bounded-destructor-cleanup.patch`, applied last.
The tree and session destructors spawned TREE_DISCONNECT and LOGOFF as
detached tasks with no deadline that held the session, and through it the
connection, strongly. With the connection's credits exhausted they waited
forever, so a CLOSE that the cleanup queue abandoned at its deadline, and
that dropped the last tree reference, kept the session, connection and socket
alive. Both now go through the same per-connection cleanup queue as handle
CLOSE: offered without blocking and without a runtime, run one at a time on
the connection's runtime, each within the connection's timeout. A queued
TREE_DISCONNECT holds only a weak reference to the session, and a queued
LOGOFF only a weak reference to the connection and the session's signing
state, so neither keeps the session, connection or socket alive; one whose
session or connection is gone by the time it runs is skipped, because the
logoff or the end of the connection releases it on the server. The connection
handler's destructor, which shuts the queue down, stops its worker on the
connection's runtime within the same deadline, and a stop that reaches it
aborts the worker's receive and send loops, which releases the socket even
when a write never completes. Before or during negotiation, for example after
a cancelled negotiation, or when the stop cannot be handed to a runtime, the
destructor aborts both loops at once through task abort handles, which work on
any thread without a current runtime, so dropping a connection in any state
never panics and always closes its socket. Aborting the worker first marks it
stopped and fails every waiting request with `ConnectionStopped`; each
request also races a closed signal that the abort and the worker stop set, so
none can register in between and wait forever. Every abandoned, refused or skipped step is
counted and logged at debug level. The vendored notification task, which
storage disables, holds its connection weakly. In-crate regression tests use
real connection, channel, session and tree handlers over a server that
grants no credits: a CLOSE that times out and drops the last tree reference
leaves the session and connection freed within the deadline with no task
left; a deferred TREE_DISCONNECT and LOGOFF each time out and release what
they hold; a worker stop blocked in a socket write is abandoned at its
deadline and drops the socket; and a connection whose negotiation was
cancelled after its worker started, dropped outside any runtime while that
runtime lives, or inside it while negotiating, ends both loops and drops the
socket.
The protocol/authentication companions, cryptographic versions and feature
selection remain pinned to the existing 0.10.2 family; this is not an adoption
of the newer SDK's crypto graph.

[Provenance](../vendor/smb/PROVENANCE.json) records the registry archive checksum,
original file hashes, the immutable backport and local patches, and the
MIT-license source. `python3 scripts/verify-smb-backport.py --archive <smb-0.10.2.crate>`
reverses every patch offline and compares the result with the archive.
`scripts/test-smb-vendor.sh` runs the vendored unit tests, including the
regression tests for the local patches, on a temporary copy with the archived
lockfile under `--locked`. CI runs both. The exact upstream
license is retained as [LICENSE](../vendor/smb/LICENSE). The archive's original
`Cargo.lock` is preserved as `Cargo.lock.upstream` for provenance only; the
workspace lockfile governs builds. The six original upstream Markdown files
remain verbatim under the narrow documentation exception in
[ADR-0012](../../../docs/decisions/ADR-0012-owner-local-third-party-source-documentation.md).
The root exclusion and the dependency manifest's empty `[workspace]` isolate
this third-party package; it does not add a tenth workspace member. Cargo 1.97
treats literal parent members as overriding nested exclusions, so the root uses
the exact-set member pattern `crates/graphql-orm-storag[e]`: it matches the same
single storage directory while allowing the vendor exclusion to take effect.

This workspace is consumed from Git: Cargo resolves the direct relative path
inside the same reviewed Git source, without a root-only `[patch]` requirement.
A future crates.io packaging flow needs a separate dependency review; do not let
Cargo's registry fallback silently replace this backport with unpatched 0.10.2.

`cargo audit` does not audit non-default-registry dependencies, including
workspace path dependencies and downstream Git-origin dependencies. Preserve normal selected-graph
audits, and separately look up the original registry `smb` 0.10.2 identity and
archive checksum against the **same frozen advisory database**. Retain that raw
result and explicitly assess each advisory against the backported source and
selected features. Neither this supplemental lookup nor the two-hunk patch is a
clean audit result or an advisory waiver. Re-run this review for any vendor update.

A future update must review the archive, patch applicability, license and selected
dependency graph again. Remove this backport when a compatible maintained
upstream release contains the fix and passes the owned consumer and Samba lanes;
do not silently substitute an unpatched registry dependency.

It supplies SMB 2.0.2 through 3.1.1 (never SMB1), pure-Rust NTLM credentials
with optional domain/workgroup, signing, SMB3 encryption, flush/close,
replacing rename, non-replacing hard links, recursive enumeration, delete, async
requests, and SMB credit concurrency. Kerberos, SMB1, guest/anonymous sessions,
QUIC, RDMA, and application-managed DFS namespaces are outside this backend's
supported contract. Optional Kerberos support is tracked in
[#585](https://github.com/Dastari/graphql-orm/issues/585).

## Configuration

```rust,no_run
use std::time::Duration;
use graphql_orm_storage::{SmbDialect, SmbStorageBackend, SmbStorageConfig};
use secrecy::SecretString;

# async fn example() -> Result<(), graphql_orm_storage::StorageError> {
let mut config = SmbStorageConfig::new(
    "files.example.org",
    "backups",
    "backup-service",
    SecretString::from("runtime secret"),
);
config.domain = Some("EXAMPLE".to_string());
config.root_prefix = Some("repositories/production".to_string());
// SMB 3.1.1 is the default minimum. Lower it only for a server that cannot
// negotiate SMB 3.1.1; see "Dialect" below.
config.min_dialect = SmbDialect::Smb3_1_1;
config.require_encryption = true;
config.connect_timeout = Duration::from_secs(10);
config.operation_timeout = Duration::from_secs(60);
let store = SmbStorageBackend::connect(config).await?;
# Ok(())
# }
```

Port 445 and the SMB 3.1.1 minimum are defaults. Every authenticated session
is signed, and `require_signing` must stay `true`: `validate`, `connect` and
`probe` refuse `false` with a non-retryable configuration error, because the
client cannot turn signing off. Encryption may be required. Guest fallback is
refused. Server/share fields are names, not local
paths, UNC paths, or SMB URLs.

`root_prefix` and blob keys are `/`-separated relative keys. Empty segments,
`.`, `..`, absolute paths, backslashes, NUL, platform prefixes, the reserved
`.graphql-orm-storage` namespace and `:` are rejected. Windows servers, and
Samba with `streams_xattr`, treat `:` as an alternate data stream separator,
so `a:b` would open stream `b` of the file `a`; listings skip names with `:`.

Set `portable_keys` to `true` for a share on a Windows server, or one that
Windows clients also use. New writes must then create a path, `root_prefix`
included, that passes `validate_portable_blob_key`, which also refuses the
characters `< > " | ? *`, control characters, a component ending in `.` or a
space, and reserved device names such as `CON`, `NUL.txt` or `COM1`, in any
ASCII case. A refused write fails with `InvalidStorageKey` before any request.
Reads, deletes and listings keep the ordinary validation, so objects written
before the mode was enabled stay listed, readable and deletable. The mode does
not resolve case-folding or Unicode-normalisation aliasing: keys that differ
only in case, or only in normalisation, can name one file on such a server.
By default, and on Samba's default `case sensitive = auto` for SMB2 and SMB3
clients, `Report.bin` and `report.bin` name one file, so a write to either
replaces the other.

Call `SmbStorageBackend::with_canonical_keys(true)` after `connect` to refuse
that aliasing on new writes. Keys must then pass
`validate_canonical_blob_key`: portable, as above, and lowercase ASCII, so no
two distinct keys can name one file. The written path, `root_prefix`
included, must also be portable; the prefix need not be lowercase, since
every key shares it. A refused `put_blob`, `put_blob_if_not_exists` or
`copy_blob` destination fails with `InvalidStorageKey` before any request.
Reads, deletes and listings keep the ordinary validation, so objects written
earlier, including two spellings stored before the mode was enabled, stay
readable, listed and deletable. The default is unchanged. See
[canonical keys](blob-store.md#key-safety) for why lowercase ASCII rather than
NFC with a case fold, and why there is no per-write collision check.

`BlobPutOptions::content_type` is ignored: SMB files have no content type,
and the backend keeps no metadata beside them. See
[content type](blob-store.md#content-type).
Samba's default `mangled names = yes` lists a stored name that Windows cannot
represent under an 8.3 alias, such as `CSHOFG~F.TXT` for `CON.txt`, with or
without this mode.
Passwords use `SecretString`, are redacted from `Debug`, and never enter errors
or probe results. The backend moves the password straight into the SMB
client's zeroizing secret, and no plain copy outlives the connection call.
Hosts own encrypted persistence, rotation, authorization, and audit; this crate
does not serialize credentials.

### Dialect

The client offers only the dialects from `min_dialect` up, and a connection
whose server selects a lower dialect fails with a non-retryable
`SecurityNegotiation` error before session setup. The vendored client's
negotiation check enforces this and has its own regression test; the
backend's check of the negotiated dialect after connecting is only a backstop.
A server that supports none of the offered dialects refuses the negotiation
itself, which the backend reports as a non-retryable `Protocol` error. Either
way, no credentials are sent.

The default minimum is SMB 3.1.1, the only dialect whose negotiation is bound
to the session by pre-authentication integrity. The vendored client does not
send `FSCTL_VALIDATE_NEGOTIATE_INFO`, so with a lower minimum an on-path party
could make a server that supports SMB 3.1.1 negotiate an earlier offered
dialect undetected. Signing stays mandatory and required encryption is still
enforced at any dialect, but SMB 3.0 and 3.0.2 offer only AES-CCM encryption
and no opportunistic encryption. Set `min_dialect` to `SmbDialect::Smb3_0` or
`Smb3_0_2` only for a server that cannot negotiate SMB 3.1.1, and prefer
`require_encryption` there.

## Authentication

Authentication is NTLM only (`ntlm,!kerberos,!pku2u`). NTLM does not
authenticate the server before the client answers its challenge. A party that
answers for the configured server name cannot complete the session, because the
final `SESSION_SETUP` response must be signed with a key derived from the
password. It has, however, received the NTLM challenge response, which can be
attacked offline to recover the password or relayed to another service.

Operators should therefore:

- use a dedicated, single-purpose service account with access only to the
  backup share;
- give it a long, randomly generated password that is not used anywhere else,
  so an offline attack is impractical, and rotate it if exposure is suspected;
- restrict the network path to the file server, and require SMB signing on
  every other service that accepts the account, so a relayed response is
  rejected; and
- set [`expected_server_guid`](#server-identity) so a changed server is
  refused before authentication.

## Server identity

Every connection negotiates first and reads the server GUID before session
setup sends the NTLM response. The first successful connection pins that GUID,
or the operator pins it in advance with `SmbStorageConfig::expected_server_guid`;
`SmbProbeResult::server_guid` reports the value to record. The pin is enforced
inside the vendored client's negotiation, for every connection it makes,
including the connection made after DNS is resolved again on reconnect.

A server reporting another GUID is refused with a non-retryable
`SecurityNegotiation` error, and only the `NEGOTIATE` request has been sent to
it. The reconnect stops at the first refusal instead of trying again. A later
operation that needs a connection negotiates again and is refused the same way,
without sending credentials. The backend never adopts the new identity: replacing or rebuilding the server
requires constructing a new backend, with a new pin, after the operator has
confirmed the change.

The server GUID is not secret and is not authenticated during negotiation. For
example, Samba derives it from the server's NetBIOS name. The pin detects a
different server answering for the configured name, such as a failover or
redirection to another host, and stops the credential exchange from being
repeated against it on every transient failure. It does not stop an impostor
that has observed and copies the real server's GUID; only server
authentication, such as Kerberos, does that. A cluster whose nodes report
different GUIDs under one name will refuse reconnects to another node; pin one
node's name instead.

## Response verification

The vendored client verifies a session response's signature or encryption
before it evaluates the response status. A message that is not signed when
signing is required, or not encrypted when encryption is required, is rejected
with the client's typed `UnverifiedMessage` error, reported as a
`SecurityNegotiation` error, and its status is never acted on. Before 0.8.1, the
status was checked first, so an on-path party without credentials could answer
a pending request with an unsigned error such as `STATUS_OBJECT_NAME_NOT_FOUND`,
even with `require_encryption = true`.

Only the MS-SMB2 3.2.5.1.3 exemptions remain, and only for a status the caller
does not accept, so an unsigned response can only fail a request: an interim
`STATUS_PENDING`, and a `SESSION_SETUP` response before session setup completes.
A rejected response leaves its request's outcome unknown, so the error is not
retryable; verify the affected key before relying on it.

Interim `STATUS_PENDING` responses are consumed before session verification,
so they are treated as untrusted. Responses are delivered by message ID, and an
interim's header session ID is not authenticated, so each interim is checked
against the session the request was sent on. An interim is discarded if it
names another session, if the request's session is unknown to the connection,
or if it is unencrypted while that session requires encryption. On a
signing-only session an unsigned interim for the request's session is
accepted, as the specification allows, but it can only extend the wait: it
never completes the request, and a final response with a different async ID, or
a synchronous one, is still delivered and verified. Forged interims can
therefore delay a request until `operation_timeout`, but not change its
outcome. On a signing-only session the async ID used to cancel a request is the
latest accepted interim's, which an on-path party can overwrite; this backend
does not cancel requests.

Because guest and anonymous sessions are refused, a not-found status is
authenticated. `blob_exists` returning `false`, `head_blob` returning `None`,
and deletion of an absent key returning `Ok` therefore reflect the server.

Listing fails closed. Only a missing configured root lists as empty. If a
directory reported by enumeration is not found, or does not open as a
directory, the listing fails with a non-retryable `Protocol` error instead of
silently omitting its subtree. This backend never removes directories, so this
indicates outside modification of the share.

## Reparse points and links

Normal `BlobStore` operations (`get_blob`, `get_blob_range`, `head_blob`,
`blob_exists`, `put_blob`, `put_blob_if_not_exists`, `copy_blob`, `delete_blob`,
`delete_blob_once`, `list_blobs`, and `list_blobs_page`), directory creation,
and temporary-file writes open SMB handles with `FILE_OPEN_REPARSE_POINT` and
check the opened handle's `FileBasicInformation` attributes before reading,
writing, listing, renaming, linking, or deleting. Any handle whose attributes
report `FILE_ATTRIBUTE_REPARSE_POINT` is closed and rejected with a
non-retryable `StorageProviderErrorKind::Protocol` error. Directory enumeration
uniformly skips entries reporting `FILE_ATTRIBUTE_REPARSE_POINT` in both normal
listing and temporary-file sweep modes, so reparse points are neither listed nor
entered.

Residual SMB protocol limits:

- SMB2 has no `openat(dirfd, component)` relative-open primitive for ordinary
  key paths. `FILE_OPEN_REPARSE_POINT` prevents following a reparse point at
  the opened component, and SMB2 servers reject intermediate symbolic links
  with `STATUS_STOPPED_ON_SYMLINK` (which this client never follows), but an
  intermediate directory converted into an NTFS junction or mount point after
  parent validation or concurrently with a leaf open is resolved server-side.
- Servers that resolve POSIX symbolic links transparently without setting
  `FILE_ATTRIBUTE_REPARSE_POINT` (such as Samba with default
  `follow symlinks = yes` for intra-share symlinks) present targets as ordinary
  files or directories. Keep Samba's `wide links = no` default (and prefer
  `follow symlinks = no` when the share is dedicated to blob storage), and
  restrict share write permissions to trusted storage accounts.

## Resource bounds

A server, or a party that can reach the client's socket, controls what the
client receives. The backend bounds the resources that input can consume:

| Bound | Default | Configuration | When exceeded |
| --- | --- | --- | --- |
| Listing depth below the root prefix | 64 | `max_listing_depth` | Non-retryable `Protocol` error |
| Entries one listing enumerates | 1,000,000 | `max_listing_entries` | Non-retryable `Protocol` error |
| Bytes of names and paths one listing accumulates | 256 MiB | `max_listing_bytes` | Non-retryable `Protocol` error |
| Duration of one complete listing, including its retry | 15 minutes | `listing_timeout` | Non-retryable `Timeout` error |
| Length of one listed name | 255 UTF-16 code units | Fixed (MS-FSCC component limit) | Non-retryable `Protocol` error |
| Length of one key, written or listed | 4,096 bytes | Fixed | Write: `InvalidStorageKey`; listing: non-retryable `Protocol` error |
| Length of one key component, written | 255 UTF-16 code units | Fixed (MS-FSCC component limit) | `InvalidStorageKey` |
| One `QUERY_DIRECTORY` reply | The requested output buffer | Fixed in the vendored client | Non-retryable `Protocol` error |
| Pages in one `list_blobs_page` continuation chain | 1,024 pages and `max_listing_entries` keys | Fixed; entries follow `max_listing_entries` | Non-retryable `Protocol` error |
| Request message IDs awaiting a response | 8,192 | Fixed in the vendored client | Oldest is forgotten |
| Responses held before a task receives them | 256 | Fixed in the vendored client | Oldest is dropped |
| Probe file read | 16 bytes | Fixed | Non-retryable `Protocol` error |

Listings decode each name strictly. A name that is not valid UTF-16, or that
`validate_blob_key` refuses, such as the reserved `.graphql-orm-storage`
namespace at the root, cannot be a key: it is counted against the limits and
skipped, and the listing does not enter such a directory. Every key below it
would contain the same component. Decoding such names lossily would let two
distinct names merge into one key that opens neither file. This is not a
partial listing: every name a key can address is still listed, and a
directory that enumeration reported but that fails to open still fails the
listing.

A listing that reaches a limit fails instead of returning a partial listing,
because callers such as backup pruning treat a listing as complete. The depth
limit stops a self-nesting directory, such as a server-side link to an
ancestor, which would otherwise be listed forever; `operation_timeout` still
bounds each request. Raise the limits for repositories that legitimately
exceed them.

The byte budget counts the text of every name enumerated and every path the
listing builds, plus a fixed 64-byte allowance per entry for its allocation,
and it is never released during the listing, so it overestimates what is held.
Without it, deep directories with long names followed by many short names in
the deepest one would repeat the long parent path in every key within the
entry and depth limits. Names longer than a valid component and keys longer
than 4,096 bytes fail the listing; the backend also refuses to write such a key,
or a key with a component longer than 255 UTF-16 code units, so everything it
writes can be listed back. The limits apply to the caller's key: `put_blob`
writes first to a temporary `.<uuid>.uploading` name beside the target, which
may be up to 48 bytes longer than a key at the limit, and listings allow an
interrupted upload's temporary file that extra length before filtering it out.
The temporary name does not include the target's name, so it fits the
255-unit component limit for every valid name, and its random v4 UUID keeps it
unique. Temporary files left by earlier versions, named
`.<name>.<uuid>.uploading`, are still recognised and filtered. Only these two
dot-prefixed forms, with a lowercase hyphenated UUID, are temporary: a key such
as `report.<uuid>.uploading` is listed like any other, and writing a key whose
name has a temporary form fails with `InvalidStorageKey`. The backend does not
sweep interrupted uploads' temporary files. A server may
refuse a long path itself; Samba on Linux, for example, rejects paths near
4,096 bytes with `STATUS_OBJECT_NAME_INVALID`.

The vendored client refuses a `QUERY_DIRECTORY` reply larger than the output
buffer it requested before decoding its entries, so one reply cannot expand
into more entries than the budget counts. The reply's bytes are still received
in full first, within the transport's 16 MiB frame limit. When a listing stops
at a limit, the backend closes the open directory handle before returning the
error.

`listing_timeout` is one deadline for the whole listing. If an attempt fails
with a retryable error, the backend reconnects and lists once more, and the
reconnect and the second attempt share the same deadline.

A listing enters only the directories that can hold keys with its prefix:
for the prefix `a/b`, it enumerates the root, `a`, and every directory whose
path starts with `a/b`, such as `a/b/` and `a/bc/`, but no other subtree. The
limits above apply to what it enumerates. `list_blobs` lists those
directories once and filters the names by prefix. `list_blobs_page` reads
only the directories needed for a page and its lookahead key. A continuation
records the last returned key, so resuming skips every subtree that sorts
entirely before it. Each visited directory still has to be enumerated and
sorted because SMB does not report entries in key order. A flat directory is
therefore re-read for each of its pages.

Tokens are opaque and begin with `smb1:`. A chain fails after 1,024 pages or
after returning more than `max_listing_entries` keys. The backend rejects a
malformed token or an exhausted chain before listing the share.

The worker accepts a response only for a message ID this client sent and that
has not been answered. A response to any other ID, including one sent before
authentication, is discarded without being stored. An interim
`STATUS_PENDING` keeps its ID outstanding for the final response.

The worker closes the connection when its transport fails, for example after
a connection reset, instead of retrying the failed socket in a loop, and after
64 consecutive messages that fail to process. Requests waiting on that
connection fail at once with `ConnectionLost`, which triggers the bounded
reconnect.

Connections do not follow DFS referrals, so the client connects only to the
configured server, and server-to-client notifications are disabled. The backend
takes no leases or oplocks that need them.

`probe` checks that the declared size of the probe file equals the 16 bytes it
wrote and reads no more than that. `collect_storage_stream` preallocates at
most 8 MiB from a size hint; it still collects the whole body, so use it only
for bodies whose size the caller bounds.

## Atomicity and streaming

Normal writes create parents, stream to a UUID temporary file in the same
remote directory, flush, close, and rename over the final key. Failures attempt
to remove that unique temporary file, and listings filter its strict name form.

Conditional writes stream to a UUID temporary file in the same way, then make
it also reachable at the final key with `FileLinkInformation` and
`ReplaceIfExists` false, and remove the temporary name. Creating a link fails
atomically when the name exists: Samba calls `link(2)`, which fails with
`EEXIST`, and the server answers `STATUS_OBJECT_NAME_COLLISION`, which becomes
`Ok(None)`. The key appears only with its complete content, so `Ok(None)`
means another writer's complete object holds it, and concurrent writers on
separate connections get exactly one `Ok(Some(_))`. This primitive backs
repository locks and content-addressed deduplication. The file system behind
the share must support hard links: a server that refuses the link request,
for example with `STATUS_NOT_SUPPORTED`, makes `put_blob_if_not_exists` fail
with a non-retryable error, and there is no fallback to another publish
method. A rename without replacement is not used: older Samba releases
implement it as an existence check followed by a replacing rename, so two
writers could both succeed. The managed Samba suite races four writers on
separate connections over 25 keys and checks that exactly one wins each key
with its complete content, and checks readers during a conditional write.

Deleting a name removes only that name, on Samba and on NTFS, so removing
the temporary name after the link leaves the object at the key. The write
handle clears delete-on-close before it sends the link, so closing it
preserves the published object.

Uploads consume `StorageByteStream` incrementally and hash in stream order
while writing. The backend splits large input items and coalesces small items
up to a request limit, and pipelines up to four non-overlapping WRITE requests
per upload (bounded by `max_transfer_concurrency`, holding at most 4 MiB in
flight per upload) before flushing and publishing. It flushes a partially
filled batch at end of stream or after waiting up to 5 ms for more input. SMB2
`MaxWriteSize` is the WRITE payload limit and excludes protocol, signing, and
encryption framing. For interoperability, the backend additionally caps each
request at 1 MiB and rounds larger limits down to a 64 KiB SMB2 credit
boundary. It handles partial acknowledgements per batch by advancing both the
slice and file offset without overlapping sibling writes, rejects a zero-byte
acknowledgement for a non-empty request, and drains in-flight writes on
non-retryable or source-stream errors before closing the handle. If any
drained sibling hits a retryable timeout or transport error, the upload still
returns the root error while scheduling connection recovery so a degraded
connection is not kept.

New files are marked delete-on-close until the complete body is hashed and
flushed. Cancellation guards close and remove owned temporary files. A
temporary file remains guarded through publication; cancellation during the
rename or link removes only the unique temporary name, never a published
target or another writer's object. Because the vendored `smb-rs` client
charges SMB2 credits on send (16 credits per 1 MiB WRITE) and only returns
them when the awaiting request future receives its response, dropping an
upload future while pipelined WRITE requests are in flight can leak up to 64
credits on that connection. To prevent cancelled uploads from starving the
shared 128-credit connection, the write cleanup guard schedules connection
recovery alongside handle close and temporary-file removal whenever an upload
is dropped with WRITE requests in flight. The trade-off is that cancelling an
upload mid-pipeline triggers a reconnect (replacing the shared client for
later operations and clearing the directory cache), whereas cancelling an
upload with no WRITE requests in flight closes and removes the temporary file
without reconnecting.

Parent directories use a bounded 4,096-entry per-backend cache and a per-path
single-flight coordinator. The first object opens or creates each ancestor;
later objects under a known parent issue no directory CREATE requests. A
successful reconnect or path-not-found response clears cached directory facts
before safe reconstruction.

Downloads read up to the negotiated maximum READ size, capped at 1 MiB per
request. `max_transfer_concurrency` bounds the READ and WRITE requests in
flight: each request takes a transfer permit and releases
it when the response arrives, so a download whose consumer stops reading, or
an upload whose body stops yielding, holds an open handle but no permit and
never blocks other transfers. Connection and
operation deadlines are separate. Retryable timeouts and connection failures
replace the shared client by generation, so later operations do not inherit a
poisoned smb-rs worker. Directory creation, opens, listings, deletion, and the
CREATE of a unique temporary name may be retried because they are idempotent.
Stream writes are not replayed. A publishing link is not replayed after an
ambiguous response: a link that already succeeded would fail against its own
object. When the link's response is lost, times out or cannot be verified,
`put_blob_if_not_exists` reports the unknown outcome as non-retryable
`SingleAttemptFailed` and leaves the temporary file alone, hidden from
listings. Only a verified, non-transient status shows that no link was made;
the temporary file is then removed. An unsigned `STATUS_PENDING` interim
response, which the client accepts without verification, counts as an
unknown outcome. Callers retry failed uploads with a fresh stream.

Opening an existing key whose file another handle is deleting returns
`STATUS_DELETE_PENDING`. For `get_blob`, `blob_exists`, `head_blob` and
deletion the backend reports that key as missing: the file disappears once its
last handle closes, so it is already gone for readers, and deleting it again
succeeds as it would once the delete completes. This happens, for example,
while a cancelled upload's temporary file is cleaned up through
delete-on-close. Creating such a key keeps reporting the status as a
non-retryable `Protocol` error, never as a conditional-create conflict.

If the response to a conditional write's link is lost, the key may hold
this writer's complete object or none, and its temporary file remains.

`SmbStorageBackend::sweep_temp_files(quiesced, older_than)` removes
temporary files that a lost process or connection left behind, and returns an
`SmbTempSweepReport` of what it removed and skipped. It is a maintenance
operation on a repository tree the host controls. `quiesced` is an
`SmbRepositoryQuiesced` the host constructs with
`SmbRepositoryQuiesced::confirmed_by_host()` to state that, for the whole
sweep, no other party modifies the repository tree at all: no uploads, no
renames or deletions, and no directory or reparse-point changes, from any
host or process. Never run the sweep on a share where an untrusted party has
write access to the repository tree. Age alone cannot protect an upload in
progress, because an upload can pause past any age and then resume.

The sweep runs on its own SMB connection, not the backend's shared one. It
walks the root prefix within the listing limits and deadline, and considers
only files named exactly `.<uuid>.uploading`, or `.<name>.<uuid>.uploading`
as versions before 0.9.0 wrote, whose last-write time is at least `older_than`
before the server's current time. It reads that time from a file it creates
under the root prefix, with a temporary name listings hide, and removes
through the same handle, so this host's clock is never compared with the
server's. A caller's key that merely ends in `.uploading`, and a file without
a last-write time, is kept. `older_than` must be at least one hour.

The checks below are defence in depth behind that precondition, not a
replacement for it:

- The sweep walks depth-first and holds the directory chain it works in.
  Every directory from the share root down to the one being processed, root
  prefix included, stays open from its enumeration through the removal of its
  candidates and the descent into its children; at most `max_listing_depth`
  directories below the root are held, and a deeper tree fails the sweep.
  Each held handle is opened with `FILE_OPEN_REPARSE_POINT`, checked on the
  handle to be a plain directory and not a reparse point, and opened without
  `FILE_SHARE_DELETE`. A directory that cannot be held that way is skipped
  with everything below it and counted in `skipped_directories`; it is never
  opened by path alone. Entries the server reports with the reparse
  attribute are skipped and counted.
- Immediately before each candidate is opened, the sweep asks the held parent
  directory's handle, not its path, whether it has become a reparse point,
  and skips that directory's remaining candidates, counted, if it has.
- Each candidate is opened with no share access and without following a
  reparse point; a file another handle has open fails with a sharing
  violation and is skipped, and a file whose type, size or last-write time
  differs from what enumeration saw is skipped. A candidate that passes is
  removed through that same handle, once; an error after the removal request
  may have reached the server is a non-retryable single-attempt error.
- The sweep's connection belongs to a current-thread runtime on a thread of
  its own, which owns its socket. If the sweep is cancelled, times out or
  fails part-way, dropping it stops that runtime, which closes the socket,
  so the server releases every handle it held even when an individual close
  was interrupted, and whether or not the caller's runtime still makes
  progress. At the end the sweep disconnects the tree, logs off and closes
  the connection itself. Every cleanup step that fails, closing a handle or
  any of those teardown steps, on a normal finish or an error path, is
  counted in `cleanup_failures`. A close is counted before it is awaited and
  cleared only once confirmed, so a close cancelled by the sweep's deadline
  stays counted.

What these checks stop: on a server that enforces share modes for every
client of the share, another SMB client cannot rename, delete or replace a
directory the sweep holds, a file another handle has open is not removed,
and a reparse point the server reports is never followed. What they do not
stop: an SMB client with write access can empty a held directory and set a
reparse point on it, which needs only write access to an empty directory, so
a candidate path could then resolve outside the root; the parent re-check
narrows that window but cannot close it. Changes made directly on the
server's file system, outside SMB, bypass share modes altogether. A server
that resolves links itself and presents them as ordinary directories, as
Samba does for symbolic links by default, gives the client nothing to detect.
These are why the precondition above is required. Samba refuses links that
leave the share (`wide links = no`), and the sweep skips those.

The sweep removes files as it goes. When a later subtree fails, a request
fails or a listing limit or the deadline is reached, the sweep returns an
`SmbTempSweepError` holding the first error and the report of what it had
done by then: files it removed remain removed and are counted, as are
cleanup failures. It converts into the `StorageError` alone.

The managed Samba suite holds a candidate's directory at a barrier between
enumeration and removal and checks that a second SMB session cannot rename
it, that a file whose size changes at the barrier is kept, that a directory
another client holds with delete access is skipped, that the sweep's
reference time is the server's, and that cancelling a sweep at the barrier
releases its held directories, also when the cancelled sweep's runtime is
never driven again. A second case severs the sweep's session at the barrier
and checks that the error reports the file removed before it and the failed
cleanup steps, and that a later sweep removes the rest. Two more cases use
the test-only close barrier: one stalls a directory's close until the
deadline expires and checks that the report counts it, and one fails a
candidate's close after its removal and checks that it is counted and
reported as a single-attempt error. Samba 4.12 reports no reparse points to SMB2
clients, so junctions and reparse handles are covered by decision-level unit
tests, and the shared host clock means a skewed client clock is covered by a
unit test only. The barrier is available only with the test-only
`smb-sweep-test-hooks` feature, which applications must not enable.

Removing a stalled upload's temporary file makes that upload fail; it never
removes a published object, because publishing is a rename or a hard link,
and removing the temporary name of a conditional create whose outcome was
unknown leaves an object linked at its key in place. Cleanup of temporary
files is best effort, so completed snapshots must still be verified. Backup
manifests are written last and do not advertise incomplete payload sets.

## Probe and troubleshooting

`SmbStorageBackend::probe` connects, negotiates, authenticates, opens the share,
optionally creates the prefix, lists it, round-trips random bytes, compares, and
deletes the probe. Its result reports the negotiated dialect, signing and
encryption state, maximum read/write/transact sizes, the effective bounded
WRITE payload and the server GUID, in addition to reachability and read/write
facts.

`SmbStorageBackend::diagnostics` returns a redaction-safe snapshot suitable for
polling during long backups. It includes active/completed/failed uploads,
acknowledged bytes, WRITE and partial-response counts, reconnect generations,
directory cache hits, remote directory CREATE requests, and coalesced waits.
With the `smb` feature, structured `tracing` events also report connection,
reconnect, upload start/progress/completion, and failure events. These surfaces
do not include passwords, usernames, endpoints, or configuration debug output.

Use `StorageProviderErrorKind`, which distinguishes connectivity,
authentication, security negotiation, missing share, permission, missing path,
capacity, collision, timeout, connection loss, and protocol failures. Never put
runtime configuration or credentials in support bundles.

## Managed Samba tests

Run `crates/graphql-orm-storage/tests/samba/run.sh` from the workspace root for
the owned Samba protocol and complete backup lifecycle suite. It uses `cargo`
by default. Set `SMB_TEST_CARGO` to an executable path to run all thirteen
Cargo/test invocations through a host's resource-controlled Cargo runner:

```sh
SMB_TEST_CARGO=/absolute/path/to/run-cargo-bounded.sh \
  crates/graphql-orm-storage/tests/samba/run.sh
```

The setting accepts one executable, including a path containing spaces, rather
than a shell command with arguments. The host supplies the runner's toolchain
and resource environment; the suite retains its owned fixture lifecycle and
cleanup.

The constrained-write server also caps its dialect at SMB 3.0
(`server max protocol = SMB3_00`), so the suite checks that the default
minimum refuses it and that an explicit `SmbDialect::Smb3_0` opt-in connects.
The suite also runs the provider listing contract shared with the local and
S3 tests.

The fixture image defaults to the reviewed index digest
`dperson/samba@sha256:66088b78a19810dd1457a8f39340e95e663c728083efa5fe7dc0d40b2478e869`.
Local runs never pull (`SMB_TEST_PULL_POLICY=never`), so that exact reference
must already be cached; disposable CI sets `SMB_TEST_PULL_POLICY=missing`.
`SMB_TEST_IMAGE` may select another image only by digest
(`name@sha256:<64 hex digits>`); a tag reference is refused with exit status
64 before any Docker call. Changing the default digest is a reviewed test
change recorded in the changelog.

## Manual compatibility plan

For each target, create/verify/restore/delete/prune a full backup with a
multi-gigabyte object, interrupt one transfer, and race two lock acquisitions:

- Windows Server 2022/2025 and a Windows 11-hosted share;
- current Samba with workgroup, signing, and encryption modes;
- a common NAS such as Synology DSM or QNAP QTS with SMB3 enabled;
- Linux, Windows, and macOS hosts; and
- x86-64 and ARM64 where deployed.

Record dialect, security mode, filesystem, reconnect behavior, and flush/rename
limitations without recording usernames or secrets.

## Lock release

Backup lock release uses `BlobStore::delete_blob_once`: the handle is opened,
disposition is attempted and the same handle is closed, without reopening the
path after either mutation step may have succeeded. Ordinary blob deletion
retains its reconnect/retry behavior. A timeout or lost response during lock
release leaves its outcome unknown; do not retry deletion by key. Offline lock
recovery requires quiescing all writers, handles and in-flight requests.

Conditional-create cleanup is handle-only too. Its guard retains no shared key
for fallback deletion after closing the original handle, including failure and
Drop paths. An ambiguous arm/disarm or close can leave an orphan lock for offline
recovery. Unique temporary-upload cleanup retains its ordinary by-key behavior.
