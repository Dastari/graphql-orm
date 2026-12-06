---
title: graphql-orm-router-protocol
kind: reference
status: active
owner: graphql-orm-router-maintainers
last_reviewed: 2026-12-06
review_by: 2027-02-07
supersedes: []
---

# graphql-orm-router-protocol

Version 0.7.0 streams protocol JSON fingerprinting directly into SHA-256,
eliminates redundant authorization-fingerprint passes and deep clones during
descriptor building and validation, and validates GraphQL names and scope
templates without temporary `String` allocations while preserving protocol wire
major 1 and identical fingerprints. See
[MIGRATION.md](MIGRATION.md#060-to-070-streaming-fingerprinting-and-zero-clone-descriptor-builds).

Version 0.6.0 exports `DEFAULT_MAX_EXTENSION_PAYLOAD_BYTES` (1 MiB) and
`MAX_CONFIGURABLE_EXTENSION_PAYLOAD_BYTES` (16 MiB) and adds bounded
configurable extension payload validation helpers while preserving the 1 MiB
default and protocol wire major 1. See
[MIGRATION.md](MIGRATION.md#050-to-060-bounded-configurable-extension-payload-limits).

Version 0.5.0 bounds `DescriptorExtension` validation to at most 124 JSON
container levels (`serde_json`'s 127-level document limit minus the 3 wrapping
container levels of `SubgraphDescriptor`'s `extensions[].payload`) and enforces
the 1 MiB payload size cap through a bounded streaming writer, and
canonicalizes extension payloads iteratively without call-stack recursion. See
[MIGRATION.md](MIGRATION.md#040-to-050-bounded-extension-validation-and-iterative-canonicalization).

Version 0.3.0 declares Rust 1.97.1 as the minimum supported compiler. CI verifies
the workspace and explicit backend/provider graphs with Rust 1.97.1.

Versioned, serializable declarations that a GraphQL subgraph advertises to a
compatible router. It works with generated and hand-written Federation
services alike.

It is deliberately data-only: no HTTP server, router runtime, Federation
engine, ORM, database, URL parsing, DNS/network I/O, credential, deployment
override, or application type belongs here. Endpoint strings are inert
advertisements; a router owns SSRF, DNS, credential, and network policy.

Workspace lints forbid unsafe Rust in this crate. The library requires
documentation for its public API.

## Install

Find the package manifest in the
[workspace package inventory](../../docs/reference/workspace-packages.md)
and the released version and source revision in the
[workspace release manifest](../../docs/operations/release/process.md#release-identities).

This unpublished package is Git-only:

```toml
[dependencies]
graphql-orm-router-protocol = { git = "https://github.com/Dastari/graphql-orm.git", rev = "<reviewed-full-40-character-commit-sha>" }
```

## Minimal descriptor route

Build deterministic bytes and let the host framework serve them at
`/.well-known/graphql-router` with `application/json`:

The canonical runnable source is
[`examples/handwritten_descriptor.rs`](examples/handwritten_descriptor.rs):

```sh
cargo run -p graphql-orm-router-protocol --example handwritten_descriptor
```

```rust
use graphql_orm_router_protocol::{CapabilitySet, Fingerprint, SubgraphDescriptorBuilder};

fn descriptor(schema_sdl: &str) -> Result<Vec<u8>, Box<dyn std::error::Error>> {
    let descriptor = SubgraphDescriptorBuilder::new(
        "inventory-service", "inventory", "https://inventory.example/graphql",
        "https://inventory.example/schema.graphql", Fingerprint::sha256(schema_sdl),
    )?.capabilities(CapabilitySet { schema_fingerprints: true, ..CapabilitySet::default() })
      .build()?;
    Ok(serde_json::to_vec(&descriptor)?)
}
# let _ = descriptor("type Query { inventory: Int! }")?;
# Ok::<(), Box<dyn std::error::Error>>(())
```

Add root operation declarations with `operation` and project-neutral extension
payloads with `extension`; the builder canonicalizes and fingerprints output.

## Compatibility and authority boundary

V1 uses `protocolVersion: { "major": 1, "minor": 0 }`. Readers accept later
minor versions in the same major and ignore unknown additive JSON fields.
Semantics that a reader must understand belong in `requiredSemantics`; an
unknown required semantic or different major fails with stable
`ProtocolErrorKind` values.

`SubgraphOnly` remains available for authorization a router cannot represent.
A router allow is advisory defense in depth and never replaces the subgraph's
authoritative guard. Optional extensions are bounded and fingerprinted but do
not change authorization semantics by themselves.

## Reference and verification

Public model types are field-documented in source. `UnrepresentablePolicy` and
`UnrepresentablePolicyCode` are the protocol's policy-declaration reference in
[`src/model.rs`](src/model.rs); they declare information a router must leave to
the subgraph, not a router-side authorization grant. Golden generated-style and
hand-written descriptors live in [`tests/fixtures`](tests/fixtures). See the
[migration guide](MIGRATION.md) and [changelog](CHANGELOG.md) for protocol
compatibility.

```sh
cargo test --manifest-path crates/graphql-orm-router-protocol/Cargo.toml
cargo clippy --manifest-path crates/graphql-orm-router-protocol/Cargo.toml --all-targets -- -D warnings
RUSTDOCFLAGS="-D warnings -D missing_docs" cargo doc --manifest-path crates/graphql-orm-router-protocol/Cargo.toml --no-deps
```
