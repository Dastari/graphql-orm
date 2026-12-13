//! Resumable multipart uploads on a test-owned S3-compatible server.
//!
//! The ignored test starts a digest-pinned RustFS container with random
//! credentials on a loopback port, creates its own bucket, runs the shared
//! conformance suite and removes the container. It never reads ambient S3
//! configuration:
//!
//! ```sh
//! cargo test -p graphql-orm-storage --no-default-features --features s3 --test storage_s3 s3_multipart:: -- --ignored
//! ```

#[path = "../support/listing_contract.rs"]
mod listing_contract;
#[path = "../support/multipart_conformance.rs"]
mod multipart_conformance;

use std::{process::Command, sync::Arc, time::Duration};

use futures_util::StreamExt;
use secrecy::ExposeSecret;

use graphql_orm_storage::{
    BlobPutOptions, BlobStore, MultipartBlobStore, MultipartErrorKind, MultipartStartOptions,
    MultipartUploadHandle, S3StorageBackend, S3StorageConfig, StorageBackend, StorageByteStream,
    StorageError,
};
use multipart_conformance::{Make, part};
use uuid::Uuid;

/// RustFS, an Apache-2.0 S3-compatible server, pinned by digest.
const S3_IMAGE: &str =
    "rustfs/rustfs@sha256:ed9210d6411d77ffceb70d94b964a3cb7d225983368bc25bebe01e995293dcc2";
const PART: usize = 5 * 1024 * 1024;

struct OwnedS3 {
    container_id: String,
    config: S3StorageConfig,
}

impl OwnedS3 {
    fn start() -> Self {
        for variable in ["S3_TEST_ENDPOINT", "S3_TEST_BUCKET", "AWS_ENDPOINT_URL"] {
            assert!(
                std::env::var_os(variable).is_none_or(|value| value.is_empty()),
                "refusing ambient {variable}; this test owns its S3 server"
            );
        }
        let token = Uuid::new_v4().simple().to_string();
        let access_key = format!("owner{}", &token[..12]);
        let secret_key = format!("secret{token}");
        let output = Command::new("docker")
            .args([
                "run",
                "--detach",
                "--rm",
                "--name",
                &format!("graphql-orm-storage-s3-{token}"),
                "--label",
                &format!("graphql-orm.test-owner={token}"),
                "--publish",
                "127.0.0.1::9000",
                "--env",
                &format!("RUSTFS_ACCESS_KEY={access_key}"),
                "--env",
                &format!("RUSTFS_SECRET_KEY={secret_key}"),
                S3_IMAGE,
            ])
            .output()
            .expect("run docker");
        assert!(
            output.status.success(),
            "failed to start the owned S3 server: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        let container_id = String::from_utf8(output.stdout)
            .expect("id")
            .trim()
            .to_string();
        let port = Command::new("docker")
            .args(["port", &container_id, "9000/tcp"])
            .output()
            .expect("docker port");
        let address = String::from_utf8(port.stdout).expect("port");
        let address = address
            .lines()
            .next()
            .expect("published port")
            .trim()
            .to_string();
        Self {
            container_id,
            config: S3StorageConfig {
                endpoint_url: format!("http://{address}"),
                region: "us-east-1".to_string(),
                bucket: format!("multipart-{}", &token[..16]),
                key_prefix: Some(format!("conformance-{}", &token[..8])),
                access_key_id: access_key,
                secret_access_key: secret_key.into(),
                path_style: true,
            },
        }
    }

    async fn create_bucket(&self) {
        let credentials = aws_credential_types::Credentials::new(
            self.config.access_key_id.clone(),
            self.config.secret_access_key.expose_secret(),
            None,
            None,
            "owned-s3",
        );
        let client = aws_sdk_s3::Client::from_conf(
            aws_sdk_s3::config::Builder::new()
                .region(aws_sdk_s3::config::Region::new(self.config.region.clone()))
                .credentials_provider(credentials)
                .endpoint_url(self.config.endpoint_url.clone())
                .force_path_style(true)
                .build(),
        );
        for _ in 0..120 {
            if client
                .create_bucket()
                .bucket(&self.config.bucket)
                .send()
                .await
                .is_ok()
            {
                return;
            }
            tokio::time::sleep(Duration::from_millis(500)).await;
        }
        panic!("the owned S3 server did not become ready");
    }
}

impl Drop for OwnedS3 {
    fn drop(&mut self) {
        let _ = Command::new("docker")
            .args(["rm", "--force", &self.container_id])
            .output();
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "starts a test-owned S3-compatible container"]
async fn owned_s3_passes_the_multipart_conformance_suite() {
    let server = OwnedS3::start();
    server.create_bucket().await;
    let config = server.config.clone();
    let make: Make = Arc::new(move || {
        Arc::new(
            S3StorageBackend::new(config.clone())
                .with_allow_insecure_http(true)
                .with_multipart_max_part_size(PART as u64 + 1024),
        ) as Arc<dyn MultipartBlobStore>
    });
    multipart_conformance::run_all(make.clone(), "uploads", PART).await;
    a_retry_after_a_lost_completion_response_recognises_the_object(&make).await;
    misconfigured_storage_is_never_an_unknown_upload(&server.config).await;
    key_prefixes_sharing_a_bucket_stay_apart(&server.config).await;
    let store = S3StorageBackend::new(server.config.clone()).with_allow_insecure_http(true);
    the_conditional_create_probe_passes_and_cleans_up(&store).await;
    copy_blob_round_trips_special_character_keys(&store).await;
    a_failed_body_aborts_its_multipart_upload(&store).await;
    a_cancelled_put_aborts_its_multipart_upload(&store).await;
    automatic_multipart_completes_in_part_order(&store).await;
    listing_contract::prefixes_are_string_prefixes(&store, "listing").await;
    listing_contract::the_internal_namespace_is_reserved(&store).await;
}

async fn copy_blob_round_trips_special_character_keys(store: &S3StorageBackend) {
    let cases = [
        ("copy/query?versionId=fake1", b"query payload".as_slice()),
        ("copy/hash#frag.txt", b"hash payload".as_slice()),
        (
            "copy/pct%20plus+space file.txt",
            b"percent plus space".as_slice(),
        ),
        ("copy/café/日本語.txt", b"unicode payload".as_slice()),
    ];
    for (index, (from, payload)) in cases.iter().enumerate() {
        let to = format!("copy/dest-{index}.bin");
        store
            .put_blob(
                from,
                StorageByteStream::from_bytes(*payload),
                BlobPutOptions::default(),
            )
            .await
            .unwrap_or_else(|err| panic!("put {from:?}: {err:?}"));
        store
            .copy_blob(from, &to)
            .await
            .unwrap_or_else(|err| panic!("copy {from:?} -> {to:?}: {err:?}"));
        let body = store.get_blob(&to).await.expect("get copied");
        let bytes = graphql_orm_storage::collect_storage_stream(body.body)
            .await
            .expect("collect copied");
        assert_eq!(bytes.as_ref(), *payload, "copied payload for {from:?}");
        store.delete_blob(from).await.expect("cleanup source");
        store.delete_blob(&to).await.expect("cleanup dest");
    }
}

/// The owned server enforces `If-None-Match: *` on both committing
/// requests, so the probe passes and leaves neither an object nor an upload.
async fn the_conditional_create_probe_passes_and_cleans_up(store: &S3StorageBackend) {
    store
        .probe_conditional_create()
        .await
        .expect("the owned S3 server enforces conditional creates");
    let left: Vec<String> = store
        .list_blobs("")
        .await
        .expect("list")
        .into_iter()
        .filter(|key| key.starts_with(".graphql-orm-probe-"))
        .collect();
    assert!(left.is_empty(), "probe objects left: {left:?}");
    assert_eq!(
        incomplete_uploads(store, ".graphql-orm-probe-").await,
        Vec::<String>::new()
    );
}

/// More than one automatic multipart part, so a part is uploaded first.
const AUTOMATIC_PART: usize = 8 * 1024 * 1024;

async fn automatic_multipart_completes_in_part_order(store: &S3StorageBackend) {
    let chunks = [
        bytes::Bytes::from(vec![1; AUTOMATIC_PART]),
        bytes::Bytes::from(vec![2; AUTOMATIC_PART]),
        bytes::Bytes::from(vec![3; AUTOMATIC_PART]),
        bytes::Bytes::from_static(b"end"),
    ];
    let expected = chunks.concat();
    let key = "streamed/ordered.bin";
    let outcome = store
        .put_blob(
            key,
            StorageByteStream::new(Box::pin(futures_util::stream::iter(chunks.map(Ok)))),
            BlobPutOptions::default(),
        )
        .await
        .expect("automatic multipart put");
    assert_eq!(outcome.size_bytes, expected.len() as u64);
    assert_eq!(
        outcome.sha256_hex,
        graphql_orm_storage::sha256_hex(&expected)
    );
    let loaded = store.get_blob(key).await.expect("get object").body;
    assert_eq!(loaded.size_hint(), Some(outcome.size_bytes));
    let loaded = graphql_orm_storage::collect_storage_stream(loaded)
        .await
        .unwrap();
    assert_eq!(loaded.as_ref(), expected);
    store.delete_blob(key).await.expect("cleanup");
}

async fn incomplete_uploads(store: &S3StorageBackend, prefix: &str) -> Vec<String> {
    store
        .list_incomplete_multipart(prefix, None, 100)
        .await
        .expect("list uploads")
        .uploads
        .into_iter()
        .map(|upload| upload.handle.key)
        .collect()
}

async fn a_failed_body_aborts_its_multipart_upload(store: &S3StorageBackend) {
    for if_not_exists in [false, true] {
        let body = StorageByteStream::new(Box::pin(futures_util::stream::iter([
            Ok(bytes::Bytes::from(vec![7_u8; AUTOMATIC_PART + 1])),
            Err(StorageError::Provider {
                backend: "test".into(),
                message: "the body failed".into(),
                retryable: false,
            }),
        ])));
        let key = "aborted/failed-body.bin";
        let result = if if_not_exists {
            store
                .put_blob_if_not_exists(key, body, BlobPutOptions::default())
                .await
                .map(drop)
        } else {
            store
                .put_blob(key, body, BlobPutOptions::default())
                .await
                .map(drop)
        };
        assert!(
            matches!(&result, Err(StorageError::Provider { message, .. }) if message == "the body failed"),
            "{result:?}"
        );
        assert!(!store.blob_exists(key).await.expect("exists"));
        assert_eq!(
            incomplete_uploads(store, "aborted").await,
            Vec::<String>::new(),
            "a failed body must abort its multipart upload (if_not_exists: {if_not_exists})"
        );
    }
}

async fn a_cancelled_put_aborts_its_multipart_upload(store: &S3StorageBackend) {
    let body = StorageByteStream::new(Box::pin(
        futures_util::stream::iter([Ok(bytes::Bytes::from(vec![7_u8; AUTOMATIC_PART + 1]))])
            .chain(futures_util::stream::pending()),
    ));
    let writer = store.clone();
    let put = tokio::spawn(async move {
        writer
            .put_blob("cancelled/put.bin", body, BlobPutOptions::default())
            .await
    });
    // Wait until the first part is uploaded, then cancel the write.
    let start_deadline = std::time::Instant::now() + Duration::from_secs(30);
    let mut part_uploaded = false;
    while std::time::Instant::now() < start_deadline {
        let uploads = store
            .list_incomplete_multipart("cancelled", None, 100)
            .await
            .expect("list uploads")
            .uploads;
        if let Some(upload) = uploads.first()
            && !store
                .list_parts(&upload.handle)
                .await
                .unwrap_or_default()
                .is_empty()
        {
            part_uploaded = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(
        part_uploaded,
        "the multipart upload never uploaded its first part"
    );
    put.abort();
    assert!(put.await.expect_err("cancelled").is_cancelled());
    let cleanup_deadline = std::time::Instant::now() + Duration::from_secs(30);
    while std::time::Instant::now() < cleanup_deadline {
        if incomplete_uploads(store, "cancelled").await.is_empty() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    panic!("a cancelled put left its multipart upload behind");
}

async fn a_retry_after_a_lost_completion_response_recognises_the_object(make: &Make) {
    let store = make();
    let key = "uploads/lost-response.bin";
    let handle = store
        .start_multipart(key, MultipartStartOptions::default())
        .await
        .expect("start");
    let (_, body) = part(1, PART);
    let one = store.upload_part(&handle, 1, body).await.expect("part one");
    let (_, body) = part(2, 10);
    let two = store.upload_part(&handle, 2, body).await.expect("part two");
    let receipts = [one, two];
    let first = store
        .complete_multipart(&handle, &receipts)
        .await
        .expect("complete");
    assert_eq!(first.sha256_hex, None);
    // The response was lost; the caller retries with the same receipts.
    let retried = make()
        .complete_multipart(&handle, &receipts)
        .await
        .expect("the retry recognises the published object");
    assert_eq!(retried.size_bytes, first.size_bytes);
    // Receipts that don't describe the published object stay unknown.
    let mut other = receipts.clone();
    other[1].size_bytes += 1;
    assert!(matches!(
        store.complete_multipart(&handle, &other).await,
        Err(StorageError::Multipart {
            kind: MultipartErrorKind::UnknownUpload,
            ..
        })
    ));
    store.delete_blob(key).await.expect("cleanup");
}

async fn misconfigured_storage_is_never_an_unknown_upload(config: &S3StorageConfig) {
    let store = S3StorageBackend::new(S3StorageConfig {
        bucket: format!("{}-missing", config.bucket),
        ..config.clone()
    })
    .with_allow_insecure_http(true);
    let handle = MultipartUploadHandle {
        backend: StorageBackend::S3,
        key: "uploads/a.bin".into(),
        upload_id: "an-upload".into(),
        if_not_exists: false,
    };
    let aborted = store.abort_multipart(&handle).await;
    assert!(
        aborted.is_err() && !matches!(aborted, Err(StorageError::Multipart { .. })),
        "aborting against a missing bucket must fail: {aborted:?}"
    );
    assert!(!matches!(
        store.list_parts(&handle).await,
        Ok(_) | Err(StorageError::Multipart { .. })
    ));
}

async fn key_prefixes_sharing_a_bucket_stay_apart(config: &S3StorageConfig) {
    let tenant = |prefix: &str| {
        S3StorageBackend::new(S3StorageConfig {
            key_prefix: Some(prefix.to_string()),
            ..config.clone()
        })
        .with_allow_insecure_http(true)
    };
    let (proj, project2) = (tenant("proj"), tenant("project2"));
    let mine = proj
        .start_multipart("mine.bin", MultipartStartOptions::default())
        .await
        .expect("start");
    let theirs = project2
        .start_multipart("theirs.bin", MultipartStartOptions::default())
        .await
        .expect("start");
    proj.put_blob(
        "mine.txt",
        StorageByteStream::from_bytes(&b"mine"[..]),
        BlobPutOptions::default(),
    )
    .await
    .expect("put");
    project2
        .put_blob(
            "theirs.txt",
            StorageByteStream::from_bytes(&b"theirs"[..]),
            BlobPutOptions::default(),
        )
        .await
        .expect("put");

    let uploads = proj
        .list_incomplete_multipart("", None, 100)
        .await
        .expect("list uploads");
    let keys = uploads
        .uploads
        .iter()
        .map(|upload| upload.handle.key.as_str())
        .collect::<Vec<_>>();
    assert_eq!(keys, ["mine.bin"]);
    let blobs = proj
        .list_blobs_page("", None, 100)
        .await
        .expect("list blobs");
    assert_eq!(blobs.keys, ["mine.txt"]);
    let blobs = project2
        .list_blobs_page("", None, 100)
        .await
        .expect("list blobs");
    assert_eq!(blobs.keys, ["theirs.txt"]);

    proj.abort_multipart(&mine).await.expect("abort");
    project2.abort_multipart(&theirs).await.expect("abort");
    proj.delete_blob("mine.txt").await.expect("cleanup");
    project2.delete_blob("theirs.txt").await.expect("cleanup");
}
