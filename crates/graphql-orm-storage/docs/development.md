---
title: "Development"
kind: reference
status: active
owner: graphql-orm-storage-maintainers
last_reviewed: 2026-11-15
review_by: 2027-02-01
supersedes: []
---

# Development

`graphql-orm-storage` is a package in the GraphQL ORM workspace. Internal
companion dependencies use workspace path dependencies and the root
`Cargo.lock`; do not introduce internal Git dependencies.

## Common Checks

Run the default local-provider tests:

```bash
cargo test -p graphql-orm-storage
```

Run explicit provider lanes. Do not use workspace `--all-features`:

```bash
cargo fmt --all -- --check
cargo test -p graphql-orm-storage --no-default-features
cargo test -p graphql-orm-storage --no-default-features --features s3
cargo check -p graphql-orm-storage --no-default-features --features azure
cargo check -p graphql-orm-storage --no-default-features --features smb
cargo clippy -p graphql-orm-storage --all-targets -- -D warnings
cargo clippy -p graphql-orm-storage --lib --no-default-features --features s3 -- -D warnings
cargo clippy -p graphql-orm-storage --all-targets --features s3,smb,azure -- -D warnings
```

Build docs with warnings denied:

```bash
RUSTDOCFLAGS="-D warnings" cargo doc -p graphql-orm-storage --no-deps
```

Standalone consumers of the optional providers must also build without this
repository's lockfiles. CI runs this on every change and weekly; run it after
changing a provider dependency:

```bash
python3 scripts/check-storage-fresh-consumers.py
```

## S3 Integration Tests

The real-service round trip is opt-in: it returns without contacting a service
unless `S3_TEST_ENDPOINT` and `S3_TEST_BUCKET` are set. When `S3_TEST_ENDPOINT`
uses `http://` (such as a local MinIO instance), this test harness enables
`S3StorageBackend::with_allow_insecure_http(true)` for the test only; production
`S3StorageBackend::new` callers refuse plaintext `http://` unless they opt in
explicitly. The release-replay regression always creates an owned loopback HTTP
listener and uses fixture credentials; it never reads application/cloud
credentials.

Example MinIO environment:

```bash
S3_TEST_ENDPOINT=http://127.0.0.1:9000 \
S3_TEST_BUCKET=graphql-orm-storage-test \
S3_TEST_REGION=us-east-1 \
S3_TEST_ACCESS_KEY=minioadmin \
S3_TEST_SECRET_KEY=minioadmin \
S3_TEST_PATH_STYLE=true \
cargo test -p graphql-orm-storage --features s3 --no-default-features \
  --test storage_s3 s3_integration::s3_blob_store_round_trip_when_env_is_configured -- --exact
```

Use a dedicated throwaway bucket or prefix. The test writes and deletes objects
under a generated prefix.

## Multipart conformance

`tests/support/multipart_conformance.rs` is one scenario suite run against every
multipart provider: three parts with a ranged read-back, resume from a
persisted handle in a fresh instance, part retry, missing and mismatched
receipts, double abort, stale-upload listing and cleanup, an `if_not_exists`
conflict, part-size and part-number boundaries, concurrent uploads of one part
and completion racing an abort. Local storage runs it by default:

```bash
cargo test -p graphql-orm-storage --test storage_local local_multipart::
```

The S3 run starts its own digest-pinned RustFS container with random
credentials on a loopback port, creates its bucket and removes the container. It
refuses ambient `S3_TEST_*` configuration, and `scripts/run-owned-s3-security-tests.sh`
runs it in CI and release validation:

```bash
cargo test -p graphql-orm-storage --no-default-features --features s3 --test storage_s3 s3_multipart:: -- --ignored
```

## Managed SMB fixture ownership

`tests/samba/run.sh` runs the seven managed protocol, cancellation, encryption,
constrained-write, backup-lifecycle and reconnect cases, followed by two SDK
directory-stream regressions. It creates fresh randomly
named containers and a fresh labelled volume, binds dynamic ports only on
`127.0.0.1`, and passes the exact normal container ID to the restart test. It never
reuses or deletes a pre-existing fixed-name fixture. Cleanup selects only its
random run label, rechecks ownership and removes exact container IDs plus its
owned volume; failures and interrupts use the same cleanup path. The runner
selects unused OS ports and publishes each port explicitly so restarts preserve
the mapping; a competing bind fails startup instead of reusing another service.
The restart test requires a full immutable container ID and explicit run ID from
the harness, and verifies the container's run label before any mutation. Missing
or mismatched ownership fails closed, including manually invoked ignored tests.
After restart the test verifies the original mapping and waits at most 30 seconds
for TCP readiness before exercising the same existing backend's reconnect path.

The additional `smb_directory_stream` tests use the actual SDK's
`Directory::query_with_options` on that same owned normal share. A small response
buffer and exact long filenames establish multibatch enumeration through EOF,
with no duplicates. A separate test observes a real entry, drops the stream and
caller ownership, and bounds eventual release of the directory `Arc` through a
`Weak` reference polled every 10 ms. This is drop-liveness coverage: the public SDK
does not expose producer idle state, so the test does not claim deterministic
reproduction of the lost-wake schedule or immediate server-side close. Both use
a current-thread runtime and attempt task-owned path cleanup before reporting
Result errors; unexpected panic or process termination uses the runner's owned
container and volume cleanup fallback.

The `smb_handle_close` tests also use the actual SDK on the owned normal share.
One connects with a credit backlog of 8 and starts a 4 MiB read, whose credit
charge of 64 the connection can never grant, so it waits at the head of the
fair credit semaphore and every later request queues behind it. A handle's
close then waits for a credit and is cancelled; the test checks that the
handle is still open on the server (an exclusive open fails with a sharing
violation), drops it, and requires an exclusive open of the same path to
succeed on the same session within five seconds. A second runs on a
current-thread runtime it builds itself: it cancels the close inside
`Runtime::block_on`, drops the handle after `block_on` returns (no runtime
current), and requires the next `block_on` to release the handle through the
connection's cleanup queue so an exclusive open succeeds on the same session.
It then drops a handle after `Client::close`, and a client and handle after
their runtime shut down, and requires none of those drops to panic. The third
disconnects the tree, stops the connection under the session and requires
`Client::close` to report the failed logoff and connection close. All refuse
to run without the runner's fixture identity; they remove their task-owned
files or mark them delete-on-close.

The daemon-free ownership regression suite substitutes private fake Docker/Cargo
executables and checks startup collisions, exact-ID cleanup, ownership changes,
a lost create response, failed temporary-file inspection and missing native
test matches. Every selected Cargo command must execute exactly its expected
ignored test and report one pass; a zero-match exit or unrelated test is not
coverage. Restart diagnostics may split the native test-start line without
invalidating a successful completion. Docker or remote `find` failure during
temporary-file inspection fails the runner and preserves its error status; it
is never treated as a clean share. These runner evidence checks do not change
the library API or provider behavior. Run it with:

```bash
python3 crates/graphql-orm-storage/tests/samba/test_run.py
```

Local execution defaults to `SMB_TEST_PULL_POLICY=never`: provision and review a
cached image beforehand. `SMB_TEST_IMAGE` selects the reviewed image reference.
Disposable hosted CI explicitly uses `SMB_TEST_PULL_POLICY=missing`. The script
does not change Docker daemon or application resources. Under a host resource
wrapper, keep setup, all tests and cleanup in one admitted invocation; its Docker
shim remains responsible for resource limits and may require cached images even
when the harness permits pulling missing images.

## Owned HTTPS transport fixture

The [HTTPS fixture test](../tests/storage_s3/s3_https_transport.rs) uses OpenSSL and Python
only for test-owned infrastructure. It creates temporary CA/server certificates,
starts the [loopback-only server](../tests/s3/owned_https_fixture.py) on an assigned
port, and verifies both a trusted CA and rejection of an unrelated CA. Each
client runs in a fresh child process with a private `SSL_CERT_FILE`/`SSL_CERT_DIR`;
the parent test environment and system certificate store are unchanged. Child
processes and temporary files are cleaned up by the test's ownership guards.

Run it explicitly on a host with `openssl` and `python3`:

```bash
cargo test -p graphql-orm-storage --no-default-features --features s3 \
  --test storage_s3 s3_https_transport::owned_https_transport_fixture -- --ignored --exact
```

The child entry point is an implementation detail; invoke the parent fixture
above. No Docker, cloud account, external endpoint or application secret is used.
The HTTP loopback regressions run from the `s3_integration` module in `storage_s3`.
The [buffer budget tests](../tests/storage_s3/s3_buffer_budget.rs) hold part
responses on their own loopback server to check how many parts an automatic
multipart write keeps in flight, and that refused or cancelled writes abort.

The all-targets provider Clippy command above enables local defaults and Azure
so its local example and Azure placeholder test helpers are compiled in their
supported configurations. Use the library-only command for an isolated S3 lane.

## Documentation

The root `README.md` should stay short. Long-form material belongs in `docs/`
and should be linked from the README or `docs/README.md`.

Public Rust APIs should have rustdoc comments. Public fallible functions should
include a `# Errors` section.

## Versioning

When public APIs or documentation examples change, update:

- `Cargo.toml`
- `Cargo.lock`
- README/docs snippets that show a concrete crate version
