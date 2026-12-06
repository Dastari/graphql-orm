---
title: graphql-orm-router-protocol changelog
kind: reference
status: active
owner: graphql-orm-router-maintainers
last_reviewed: 2026-12-06
review_by: 2027-02-07
supersedes: []
---

# Changelog

## Unreleased - 0.7.0

- **No action** (refs #1034). Optimize descriptor building, validation, and
  fingerprinting without changing wire format, canonical ordering, fingerprints,
  or public signatures:
  - Stream `fingerprint_json` directly into SHA-256 via `serde_json::to_writer`
    without allocating an intermediate `Vec<u8>` buffer.
  - Eliminate redundant `authorization_fingerprint()` recomputations and deep
    descriptor/extension clones in `SubgraphDescriptorBuilder::build`,
    `SubgraphDescriptor::validate_fingerprints`, and canonical fast paths for
    `authorization_fingerprint`, `combined_fingerprint`, and
    `DescriptorExtension::compute_fingerprint`.
  - Validate GraphQL names and scope-template placeholders directly from `&str`
    without temporary `String` allocations.
  [Migration](MIGRATION.md#060-to-070-streaming-fingerprinting-and-zero-clone-descriptor-builds)

## Unreleased - 0.6.0

- **No action** (refs #1067). Export `DEFAULT_MAX_EXTENSION_PAYLOAD_BYTES`
  (1 MiB) and `MAX_CONFIGURABLE_EXTENSION_PAYLOAD_BYTES` (16 MiB), and add
  bounded opt-in byte-limit APIs
  (`DescriptorExtension::new_with_max_payload_bytes`,
  `SubgraphDescriptorBuilder::max_extension_payload_bytes`,
  `SubgraphDescriptor::from_json_compatible_with_max_extension_payload_bytes`,
  and `SubgraphDescriptor::validate_compatible_with_max_extension_payload_bytes`)
  that enforce an explicit cap between 1 byte and 16 MiB. Existing constructors
  and validators keep the 1 MiB default and protocol wire major 1 unchanged.
  [Migration](MIGRATION.md#050-to-060-bounded-configurable-extension-payload-limits)

## Unreleased - 0.5.0

- **No action.** Bound `DescriptorExtension` validation against excessive JSON
  nesting depth (maximum 124 container levels: `serde_json`'s 127-level
  document limit minus the 3 wrapping container levels of
  `SubgraphDescriptor`'s `extensions[].payload`, so every accepted extension
  payload also decodes over the wire) and replace full-payload `Vec<u8>`
  buffering during size validation with a bounded counting `io::Write` sink
  that stops immediately at the 1 MiB cap.
- **No action.** Make `canonical_json_value` iterative with an explicit
  container stack so canonicalizing extension payloads never risks call-stack
  overflow. Protocol wire format, fingerprints, and public signatures are
  unchanged.
  [Migration](MIGRATION.md#040-to-050-bounded-extension-validation-and-iterative-canonicalization)

## Unreleased - 0.4.0

- Inherit the workspace lint baseline, which forbids unsafe Rust in crate
  targets. The library still requires documentation for its public API.

## Unreleased - 0.3.1

- Install from a reviewed Git revision using the package inventory and release manifest.

## Unreleased - 0.3.0

Declare Rust 1.97.1 as the minimum supported compiler; verify explicit feature graphs in CI.

## 0.2.1 - 2026-08-13

- Published the maintained protocol configuration and example navigation from
  the coordinated documentation overhaul. Protocol wire 1.0 and all public
  data contracts are unchanged; no migration is required.

## 0.2.0 - 2026-08-11

- Added optional project-neutral `DescriptorExtension` values. Each extension
  has a lower-case identity, positive extension-owned version, bounded
  canonical JSON payload, and SHA-256 fingerprint.
- Extensions are canonically ordered and participate in the descriptor
  combined fingerprint but not its authorization fingerprint. An empty
  extension list retains the established protocol-v1 combined fingerprint.
- Protocol wire major 1 remains current. Old JSON without `extensions`
  decodes unchanged; consumers of a named extension are responsible for
  rejecting unsupported or incomplete extension versions.

## 0.1.0 - 2026-08-07

- Added a framework-neutral descriptor builder that validates identity and
  advertisements, canonicalizes metadata, and computes protocol fingerprints
  for host-owned `/.well-known/graphql-router` routes.
- Added a maintained hand-written descriptor example and protocol v1 migration
  guidance.
- Added protocol v1 data declarations for subgraph identity, inert endpoint
  advertisements, capabilities, operations, authorization, scope templates,
  explicit subgraph-only policy, and canonical fingerprints.
- Added compatible-minor decoding and stable incompatible-major and required-
  semantic error categories.
