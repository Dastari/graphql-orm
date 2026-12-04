#![cfg(all(feature = "local", not(windows)))]
//! Resumable multipart uploads on local storage.

#[path = "../support/multipart_conformance.rs"]
mod multipart_conformance;

use std::sync::Arc;

use graphql_orm_storage::{
    BlobStore, LocalStorageBackend, MultipartBlobStore, MultipartStartOptions,
    MultipartUploadHandle, StorageError, StorageService,
};
use multipart_conformance::{Make, part};
use tempfile::TempDir;

const PART: usize = 256 * 1024;

fn backend(root: &std::path::Path) -> LocalStorageBackend {
    LocalStorageBackend::new(root).with_multipart_max_part_size(2 * PART as u64)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn local_storage_passes_the_multipart_conformance_suite() {
    let temp = TempDir::new().expect("temp dir");
    let root = temp.path().to_path_buf();
    let make: Make = Arc::new(move || Arc::new(backend(&root)) as Arc<dyn MultipartBlobStore>);
    multipart_conformance::run_all(make, "uploads", PART).await;
}

#[tokio::test]
async fn staged_parts_survive_dropping_the_backend_and_stay_out_of_listings() {
    let temp = TempDir::new().expect("temp dir");
    let handle = {
        let first = backend(temp.path());
        let handle = first
            .start_multipart("videos/a.webm", MultipartStartOptions::default())
            .await
            .expect("start");
        first
            .upload_part(&handle, 1, part(1, PART).1)
            .await
            .expect("part one");
        handle
    };
    // A new instance, as after a restart, sees the staged part.
    let second = backend(temp.path());
    let listed = second.list_parts(&handle).await.expect("list");
    assert_eq!(listed.len(), 1);
    let last = second
        .upload_part(&handle, 2, part(2, 10).1)
        .await
        .expect("part two");
    // Staged parts are never visible as blobs.
    let page = second.list_blobs_page("", None, 100).await.expect("blobs");
    assert!(page.keys.is_empty(), "{page:?}");
    second
        .complete_multipart(&handle, &[listed[0].clone(), last])
        .await
        .expect("complete");
    let page = second.list_blobs_page("", None, 100).await.expect("blobs");
    assert_eq!(page.keys, ["videos/a.webm"]);
    // Completion removes the staging area for the upload.
    let staging = temp.path().join(".graphql-orm-storage/multipart");
    let left = std::fs::read_dir(&staging)
        .map(|entries| entries.count())
        .unwrap_or(0);
    assert_eq!(left, 0);
}

#[tokio::test]
async fn forged_upload_ids_name_no_upload() {
    let temp = TempDir::new().expect("temp dir");
    let store = backend(temp.path());
    for upload_id in [
        "../../escape",
        "not-a-uuid",
        "",
        "00000000-0000-0000-0000-000000000000",
    ] {
        let handle = graphql_orm_storage::MultipartUploadHandle {
            backend: graphql_orm_storage::StorageBackend::Local,
            key: "a.bin".into(),
            upload_id: upload_id.into(),
            if_not_exists: false,
        };
        assert!(store.list_parts(&handle).await.is_err());
        store
            .abort_multipart(&handle)
            .await
            .expect("aborting an unknown upload succeeds");
    }
    let wrong_backend = graphql_orm_storage::MultipartUploadHandle {
        backend: graphql_orm_storage::StorageBackend::S3,
        key: "a.bin".into(),
        upload_id: uuid_like(),
        if_not_exists: false,
    };
    assert!(matches!(
        store.list_parts(&wrong_backend).await,
        Err(graphql_orm_storage::StorageError::Multipart {
            kind: graphql_orm_storage::MultipartErrorKind::BackendMismatch,
            ..
        })
    ));
}

fn uuid_like() -> String {
    "6f1c1f3e-55c1-4b44-9a0c-3c6c3b1a9f10".to_string()
}

#[tokio::test]
async fn storage_service_exposes_multipart_only_where_supported() {
    let temp = TempDir::new().expect("temp dir");
    let service = StorageService::new(Arc::new(backend(temp.path())));
    let multipart = service.multipart().expect("local multipart");
    let handle = multipart
        .start_multipart("doc.bin", MultipartStartOptions::default())
        .await
        .expect("start");
    multipart.abort_multipart(&handle).await.expect("abort");
}

#[tokio::test]
async fn a_retry_after_a_crash_past_publishing_recognises_its_own_object() {
    let temp = TempDir::new().expect("temp dir");
    let store = backend(temp.path());
    let start = |store: &LocalStorageBackend, key: &'static str| {
        let store = store.clone();
        async move {
            store
                .start_multipart(
                    key,
                    MultipartStartOptions {
                        if_not_exists: true,
                        ..Default::default()
                    },
                )
                .await
                .expect("start")
        }
    };
    let handle = start(&store, "scans/a.tar").await;
    let (first, body) = part(1, PART);
    let one = store.upload_part(&handle, 1, body).await.expect("part one");
    let (last, body) = part(2, 77);
    let two = store.upload_part(&handle, 2, body).await.expect("part two");
    // The crash happened after the object was published and before the staged
    // parts were removed.
    let mut published = first.clone();
    published.extend(&last);
    std::fs::create_dir_all(temp.path().join("scans")).expect("dir");
    std::fs::write(temp.path().join("scans/a.tar"), &published).expect("publish");
    let outcome = store
        .complete_multipart(&handle, &[one, two])
        .await
        .expect("the retry recognises its own object");
    assert_eq!(outcome.size_bytes, published.len() as u64);
    assert_eq!(
        outcome.sha256_hex.as_deref(),
        Some(graphql_orm_storage::sha256_hex(&published).as_str())
    );
    assert!(
        store.list_parts(&handle).await.is_err(),
        "the staged parts are removed"
    );

    // A different object at the key is still a conflict.
    let other = start(&store, "scans/b.tar").await;
    let (_, body) = part(3, 10);
    let receipt = store.upload_part(&other, 1, body).await.expect("part");
    std::fs::write(temp.path().join("scans/b.tar"), b"someone else").expect("publish");
    assert!(matches!(
        store.complete_multipart(&other, &[receipt]).await,
        Err(graphql_orm_storage::StorageError::PreconditionFailed { .. })
    ));
    assert_eq!(
        store.list_parts(&other).await.expect("parts remain").len(),
        1
    );
}

#[tokio::test]
async fn multipart_refuses_a_temp_shaped_key_without_creating_directories() {
    let temp = TempDir::new().expect("temp dir");
    let backend = backend(temp.path());
    let reserved = format!("reserved/.{}.uploading", uuid::Uuid::new_v4());

    assert!(matches!(
        backend
            .start_multipart(&reserved, MultipartStartOptions::default())
            .await,
        Err(StorageError::InvalidStorageKey { .. })
    ));
    assert!(!temp.path().join("reserved").exists());

    // A persisted handle naming such a key (for example, one started by an
    // earlier version) is refused at completion before any directory is made.
    let started = backend
        .start_multipart("videos/ok.webm", MultipartStartOptions::default())
        .await
        .expect("start");
    let receipt = backend
        .upload_part(&started, 1, part(1, PART).1)
        .await
        .expect("upload part");
    let crafted = MultipartUploadHandle {
        key: reserved.clone(),
        ..started.clone()
    };
    assert!(matches!(
        backend.complete_multipart(&crafted, &[receipt]).await,
        Err(StorageError::InvalidStorageKey { .. })
    ));
    assert!(!temp.path().join("reserved").exists());
    assert!(!temp.path().join("videos/ok.webm").exists());
    backend.abort_multipart(&started).await.expect("abort");
}

#[tokio::test]
async fn tampered_part_receipt_cannot_read_outside_upload_directory_on_complete() {
    let outside = TempDir::new().expect("outside dir");
    let secret_bytes = b"outside-store-secret-payload";
    let secret_path = outside.path().join("secret.txt");
    std::fs::write(&secret_path, secret_bytes).expect("write outside secret");

    let temp = TempDir::new().expect("store root");
    let store = backend(temp.path());

    for (label, tampered_data_file) in [
        (
            "absolute",
            secret_path.to_str().expect("utf-8 secret path").to_string(),
        ),
        (
            "relative",
            format!(
                "../../../../{}",
                secret_path
                    .to_str()
                    .expect("utf-8 secret path")
                    .trim_start_matches('/')
            ),
        ),
    ] {
        let handle = store
            .start_multipart(
                &format!("uploads/{label}.bin"),
                MultipartStartOptions::default(),
            )
            .await
            .expect("start");
        let _original = store
            .upload_part(&handle, 1, part(1, 16).1)
            .await
            .expect("upload part");

        let receipt_path = temp
            .path()
            .join(".graphql-orm-storage/multipart")
            .join(&handle.upload_id)
            .join("part-00001.json");
        let secret_sha = graphql_orm_storage::sha256_hex(secret_bytes);
        let tampered_receipt = serde_json::json!({
            "receipt": {
                "part_number": 1,
                "size_bytes": secret_bytes.len(),
                "sha256": secret_sha,
                "provider_tag": secret_sha,
            },
            "data_file": tampered_data_file,
        });
        std::fs::write(
            &receipt_path,
            serde_json::to_vec(&tampered_receipt).expect("serialize tampered receipt"),
        )
        .expect("write tampered receipt");

        let mismatched = graphql_orm_storage::PartReceipt {
            part_number: 1,
            size_bytes: secret_bytes.len() as u64,
            sha256: secret_sha.clone(),
            provider_tag: secret_sha,
        };
        let completed = store.complete_multipart(&handle, &[mismatched]).await;
        assert!(
            completed.is_err(),
            "{label}: tampered data_file must be refused on complete_multipart"
        );
        assert!(
            !store
                .blob_exists(&format!("uploads/{label}.bin"))
                .await
                .expect("exists"),
            "{label}: outside file must never be published as a blob"
        );
    }
}

#[tokio::test]
async fn tampered_part_receipt_cannot_unlink_outside_upload_directory_on_replace() {
    let outside = TempDir::new().expect("outside dir");
    let outside_abs = outside.path().join("outside-abs.txt");
    let outside_rel = outside.path().join("outside-rel.txt");
    std::fs::write(&outside_abs, b"keep-me-abs").expect("write outside abs");
    std::fs::write(&outside_rel, b"keep-me-rel").expect("write outside rel");

    let temp = TempDir::new().expect("store root");
    let store = backend(temp.path());

    for (label, outside_path, tampered_data_file) in [
        (
            "absolute",
            &outside_abs,
            outside_abs
                .to_str()
                .expect("utf-8 outside path")
                .to_string(),
        ),
        (
            "relative",
            &outside_rel,
            format!(
                "../../../../../../../{}",
                outside_rel
                    .to_str()
                    .expect("utf-8 outside path")
                    .trim_start_matches('/')
            ),
        ),
    ] {
        let handle = store
            .start_multipart(
                &format!("replace/{label}.bin"),
                MultipartStartOptions::default(),
            )
            .await
            .expect("start");
        store
            .upload_part(&handle, 1, part(1, 16).1)
            .await
            .expect("upload initial part");

        let receipt_path = temp
            .path()
            .join(".graphql-orm-storage/multipart")
            .join(&handle.upload_id)
            .join("part-00001.json");
        let sha = graphql_orm_storage::sha256_hex(b"dummy");
        let tampered_receipt = serde_json::json!({
            "receipt": {
                "part_number": 1,
                "size_bytes": 5,
                "sha256": sha,
                "provider_tag": sha,
            },
            "data_file": tampered_data_file,
        });
        std::fs::write(
            &receipt_path,
            serde_json::to_vec(&tampered_receipt).expect("serialize tampered receipt"),
        )
        .expect("write tampered receipt");

        // Replacing part 1 must never unlink the file referenced by the tampered receipt.
        let _ = store.upload_part(&handle, 1, part(2, 16).1).await;
        assert!(
            outside_path.exists(),
            "{label}: replacing a part must not unlink outside file"
        );
    }
}

#[tokio::test]
async fn multipart_lock_refuses_hard_linked_lock_file() {
    let temp = TempDir::new().expect("store root");
    let external_file = temp.path().join("external-lock-target.txt");
    std::fs::write(&external_file, b"external").expect("write external file");

    let store = backend(temp.path());
    let handle = store
        .start_multipart("locked/hardlink.bin", MultipartStartOptions::default())
        .await
        .expect("start");

    let lock_path = temp
        .path()
        .join(".graphql-orm-storage/multipart")
        .join(format!("{}.lock", handle.upload_id));
    std::fs::hard_link(&external_file, &lock_path).expect("hard link lock file");

    let result = store.upload_part(&handle, 1, part(1, 16).1).await;
    assert!(
        matches!(result, Err(StorageError::InvalidStorageKey { .. })),
        "hard-linked lock file must be refused: {result:?}"
    );
}

#[tokio::test]
async fn multipart_lock_refuses_fifo_lock_file() {
    let temp = TempDir::new().expect("store root");
    let store = backend(temp.path());
    let handle = store
        .start_multipart("locked/fifo.bin", MultipartStartOptions::default())
        .await
        .expect("start");

    let lock_path = temp
        .path()
        .join(".graphql-orm-storage/multipart")
        .join(format!("{}.lock", handle.upload_id));
    let status = std::process::Command::new("mkfifo")
        .arg(&lock_path)
        .status()
        .expect("run mkfifo");
    assert!(status.success(), "mkfifo failed");

    let result = tokio::time::timeout(
        std::time::Duration::from_secs(5),
        store.upload_part(&handle, 1, part(1, 16).1),
    )
    .await
    .expect("opening FIFO lock file must not block");
    assert!(
        result.is_err(),
        "pre-planted FIFO lock file must be refused: {result:?}"
    );
}

#[tokio::test]
async fn abort_multipart_with_wrong_key_leaves_upload_intact() {
    let temp = TempDir::new().expect("store root");
    let store = backend(temp.path());
    let owner_handle = store
        .start_multipart("owner/file.bin", MultipartStartOptions::default())
        .await
        .expect("start");
    let (bytes, body) = part(1, 32);
    let receipt = store
        .upload_part(&owner_handle, 1, body)
        .await
        .expect("upload part");

    let wrong_key_handle = MultipartUploadHandle {
        key: "other/file.bin".to_string(),
        ..owner_handle.clone()
    };
    store
        .abort_multipart(&wrong_key_handle)
        .await
        .expect("abort with mismatched key is a no-op");

    let listed = store
        .list_parts(&owner_handle)
        .await
        .expect("owner upload must remain intact after mismatched abort");
    assert_eq!(listed, vec![receipt.clone()]);

    let outcome = store
        .complete_multipart(&owner_handle, &[receipt])
        .await
        .expect("owner upload still completes");
    assert_eq!(outcome.size_bytes, bytes.len() as u64);
}

#[tokio::test]
async fn complete_multipart_refuses_symlink_at_destination_key() {
    let outside = TempDir::new().expect("outside dir");
    let outside_target = outside.path().join("target.bin");
    std::fs::write(&outside_target, b"original-outside").expect("write outside target");

    let temp = TempDir::new().expect("store root");
    let store = backend(temp.path());
    let handle = store
        .start_multipart("dest/leaf.bin", MultipartStartOptions::default())
        .await
        .expect("start");
    let (_, body) = part(1, 32);
    let receipt = store
        .upload_part(&handle, 1, body)
        .await
        .expect("upload part");

    let dest_dir = temp.path().join("dest");
    std::fs::create_dir_all(&dest_dir).expect("create dest dir");
    let dest_link = dest_dir.join("leaf.bin");
    std::os::unix::fs::symlink(&outside_target, &dest_link).expect("create destination symlink");

    let result = store.complete_multipart(&handle, &[receipt]).await;
    assert!(
        matches!(result, Err(StorageError::InvalidStorageKey { .. })),
        "complete_multipart must refuse symlink at destination key: {result:?}"
    );
    assert!(
        std::fs::symlink_metadata(&dest_link)
            .expect("symlink metadata")
            .file_type()
            .is_symlink(),
        "symlink leaf must not be replaced"
    );
    assert_eq!(
        std::fs::read(&outside_target).expect("read outside target"),
        b"original-outside"
    );
}
