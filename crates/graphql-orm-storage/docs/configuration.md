---
title: "Storage configuration and limits"
kind: reference
status: active
owner: graphql-orm-storage-maintainers
last_reviewed: 2026-12-16
review_by: 2027-02-01
supersedes: []
---

# Storage configuration and limits

Windows local storage requires explicit `LocalStorageBackend::new_trusted_windows_root`
construction for a host-protected tree; `new` does not exist on Windows. This mode does
not enforce links as a security boundary. Unix keeps its no-follow boundary.
See the storage [trust boundary documentation](blob-store.md#local-filesystem-trust-boundary).

This is the complete public configuration and request-type index for this
crate. The linked Rust source is canonical for a field's exact type and error
contract; no default is implied where a type has no `Default` implementation.

## Provider features

| Feature | Default | Public entry point | Status |
| --- | --- | --- | --- |
| `local` | Yes | `LocalStorageBackend` | Supported baseline provider. |
| `s3` | No | `S3StorageBackend`, `S3StorageConfig` | Supported S3-compatible provider. |
| `smb` | No | `SmbStorageBackend`, `SmbStorageConfig` | Supported native SMB2/SMB3 provider. |
| `azure` | No | `AzureBlobStorageConfig` | Explicit unsupported placeholder; operations return `UnsupportedBackend`. |

`local` and `s3` use no implicit remote credentials. Pass credentials only at
process construction; do not serialize, log, or place secrets in source.

## Public configuration catalogue

| Type | Use | Defaults and limits |
| --- | --- | --- |
| [`S3StorageConfig`](../src/s3.rs) | `endpoint_url`, `region`, `bucket`, optional `key_prefix`, `access_key_id`, `secret_access_key`, and explicit `path_style`. | The `secrecy::SecretString` key is redacted from `Debug` and zeroized when the config, including any backend-held copy, is dropped. Serde can deserialize the config from a string-valued `secret_access_key` field. The config has no `Serialize` implementation. `S3StorageBackend::new` refuses plaintext `http://` unless `with_allow_insecure_http(true)` is called and configures default 10 s connect, 60 s read, and 300 s per-attempt operation timeouts (overridable via builder methods). Multipart part size is internal (currently 8 MiB), not a host contract. |
| [`S3CapacityMode`](../src/s3.rs) | Opt-in capacity observation semantics for `S3StorageBackend::with_capacity_mode`. | Defaults to `Unsupported`. Opt into `ProviderManaged` only when the host verified provider-managed capacity and enforces a finite service-owned quota separately. |
| [`SmbStorageConfig`](../src/smb.rs) | `server`, `port`, `share`, optional `root_prefix`/`domain`, `username`, secret `password`, dialect, signing/encryption, timeouts, transfer concurrency, optional `expected_server_guid`, listing limits (`max_listing_depth`, `max_listing_entries`, `max_listing_bytes`, `listing_timeout`). | `new` defaults: port 445, SMB 3.1.1 minimum (lower it explicitly only for servers that cannot negotiate 3.1.1; see [dialect](native-smb.md#dialect)), signing on, encryption off, 10 s connect, 60 s operation, 8 transfers, server GUID pinned on first connection, listing depth 64, 1,000,000 listing entries, 256 MiB of listed names, 15 min listing deadline including its retry. Port, timeouts, concurrency and listing limits must be positive; a pinned GUID must not be nil; encryption requires SMB 3.0+. See [server identity](native-smb.md#server-identity) and [resource bounds](native-smb.md#resource-bounds). |
| [`SmbProbeOptions`](../src/smb.rs) | `create_prefix` controls whether a probe creates a missing root prefix. | Defaults false. Use only a test-owned or operator-approved share. |
| [`AzureBlobStorageConfig`](../src/azure.rs) | Future Azure declaration fields. | Not operational; all backend operations return `UnsupportedBackend`. |
| [`BlobPutOptions`](../src/blob.rs) | Optional `content_type`. | Defaults to `None`; conditional create is `put_blob_if_not_exists`, not an option flag. S3 stores the content type; local and SMB storage ignore it (see [content type](blob-store.md#content-type)). |
| [`StoragePutRequest`](../src/object.rs) | Buffered `namespace`, optional `file_name`/`mime_type`, and `bytes`. | No defaults; ID, safe key, checksum, size, and timestamp are generated. |
| [`StoragePutStreamRequest`](../src/object.rs) | Streaming `namespace`, optional `file_name`/`mime_type`, and `body`. | No defaults; same generated metadata as buffered writes. |

## Safety rules

The host is responsible for clearing plaintext S3 credentials in config
text, environment variable values, and intermediate `String` buffers.
Storage zeroizes the key held by each `S3StorageConfig` on drop.

Keys are relative `/`-separated identifiers; validation rejects absolute paths,
traversal, backslashes, NULs, and platform prefixes. `BlobStore` calls expose
provider errors through `StorageError`; use `is_retryable()` only as a retry
signal, never as permission to replay a non-idempotent upload stream. For
conditional repository locks, use the atomic `put_blob_if_not_exists` primitive.

See [BlobStore](blob-store.md), [streaming](streaming.md), and [native SMB](native-smb.md).
