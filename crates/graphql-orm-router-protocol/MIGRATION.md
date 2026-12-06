---
title: graphql-orm-router-protocol migration guide
kind: reference
status: active
owner: graphql-orm-router-maintainers
last_reviewed: 2026-12-06
review_by: 2027-02-07
supersedes: []
---

# graphql-orm-router-protocol migration guide

## 0.6.0 to 0.7.0: streaming fingerprinting and zero-clone descriptor builds

**No action.** Protocol wire major 1, canonical JSON output, SHA-256
fingerprints, validation errors, and public API signatures are unchanged.
Descriptor fingerprinting now streams canonical JSON directly into SHA-256
without buffering, `SubgraphDescriptorBuilder::build` and fingerprint validation
avoid redundant authorization-fingerprint passes and deep descriptor/extension
clones, and GraphQL-name / scope-template validation avoids temporary `String`
allocations.

## 0.5.0 to 0.6.0: bounded configurable extension payload limits

**No action.** Protocol wire major 1, fingerprints, canonical ordering, and the
default 1 MiB cap enforced by `DescriptorExtension::new`,
`SubgraphDescriptor::from_json_compatible`, and
`SubgraphDescriptor::validate_compatible` are unchanged. Hosts that exchange
larger descriptor extensions may opt into an explicit bounded byte cap up to
`MAX_CONFIGURABLE_EXTENSION_PAYLOAD_BYTES` (16 MiB) using
`DescriptorExtension::new_with_max_payload_bytes`,
`SubgraphDescriptorBuilder::max_extension_payload_bytes`,
`SubgraphDescriptor::from_json_compatible_with_max_extension_payload_bytes`,
and `SubgraphDescriptor::validate_compatible_with_max_extension_payload_bytes`.
Zero and limits above 16 MiB fail closed with
`ProtocolErrorKind::InvalidDescriptor`.

## 0.4.0 to 0.5.0: bounded extension validation and iterative canonicalization

**No action.** Protocol wire major 1, canonical JSON output, fingerprints, and
public API signatures are unchanged. `DescriptorExtension` validation now
rejects extension payloads nested deeper than 124 JSON containers
(`serde_json`'s 127-level document limit minus the 3 wrapping container levels
of `SubgraphDescriptor`'s `extensions[].payload`, ensuring every accepted
payload decodes over the wire) with `ProtocolErrorKind::InvalidDescriptor`,
enforces the 1 MiB payload size limit through a bounded streaming counter
without allocating a serialization buffer, and canonicalizes JSON payloads
iteratively without call-stack recursion.

## 0.3.1 to 0.4.0

**No action.** Build-time lints and API documentation require no host changes.

## 0.3.0 to 0.3.1: install documentation

**No action.** The README now shows how to select a reviewed Git revision.
No data migration is needed.

## 0.3.0

**Action needed:** build with Rust 1.97.1 or newer. No data migration is needed.

## Crate 0.2.0 to 0.2.1 (protocol major remains 1)

Version 0.2.1 publishes maintained protocol documentation and navigation. The
wire format, required-semantics behavior, public data contracts, and protocol
major remain unchanged. No descriptor or persisted-data migration is required;
Git consumers should update selected monorepo packages to the same reviewed
full revision and regenerate `Cargo.lock`.

## Crate 0.1.0 to 0.2.0 (protocol major remains 1)

`SubgraphDescriptor` adds an optional `extensions` vector. Constructor users
can call `SubgraphDescriptorBuilder::extension`; direct Rust struct literals
must supply `extensions: Vec::new()`. Existing JSON payloads omit the field and
remain compatible. Empty extensions preserve the prior combined fingerprint.

An extension producer constructs `DescriptorExtension::new(name, version,
payload)`. The protocol owns canonical ordering, size/identity validation, and
fingerprinting but does not interpret payloads. A consumer that understands a
named extension must decode its inner version itself and reject unsupported or
incomplete payloads. The router treats unknown optional extensions as inert,
fingerprint-bound metadata.

Version 0.1 introduces protocol major 1. Producers publish one canonical
`SubgraphDescriptor` from their finished schema and operation catalogue.
Framework users may use `SubgraphDescriptorBuilder`; hand-written services may
construct the same serializable declarations directly.

Readers accept later additive minor versions in major 1 and ignore unknown
fields. Producers must list any semantic a reader cannot safely ignore in
`requiredSemantics`; an unknown required semantic or different major fails
admission. Endpoint strings are advertisements, not trusted deployment
overrides or credential containers.

A future incompatible wire change requires a new protocol major, new golden
fixtures, and explicit migration instructions here. No such transition exists
yet.
