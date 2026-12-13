use std::path::{Path, PathBuf};

use bytes::Bytes;
use tempfile::TempDir;

use super::{
    DurabilityStep, KNOWN_DIRECTORY_SYNC_ERRNOS, LocalStorageBackend, directory_sync_unsupported,
    durability_log, is_uploading_temp_file,
};
use crate::{
    BlobPutOptions, BlobStore, MultipartBlobStore, MultipartStartOptions, ObjectMetadata,
    StorageByteStream, StorageError, StreamingObjectStore,
};

type Steps = Vec<(DurabilityStep, PathBuf)>;

fn body() -> StorageByteStream {
    StorageByteStream::from_bytes(Bytes::from_static(b"payload"))
}

fn position(
    steps: &[(DurabilityStep, PathBuf)],
    step: DurabilityStep,
    path: &Path,
) -> Option<usize> {
    steps
        .iter()
        .position(|(recorded, recorded_path)| *recorded == step && recorded_path == path)
}

/// `target` was published from a temporary file beside it, that same
/// file was synced first, and the directory entry was synced afterwards.
fn assert_durably_published(steps: &Steps, target: &Path) {
    let published = position(steps, DurabilityStep::Published, target)
        .unwrap_or_else(|| panic!("{target:?} was never published: {steps:?}"));
    let parent = target.parent().expect("parent");
    let source = match published.checked_sub(1).map(|index| &steps[index]) {
        Some((DurabilityStep::PublishedFrom, source)) => source,
        _ => panic!("{target:?} was not published from a file: {steps:?}"),
    };
    assert!(
        source.parent() == Some(parent) && is_uploading_temp_file(source),
        "{target:?} was published from {source:?}, not a temporary file beside it"
    );
    assert!(
        position(&steps[..published - 1], DurabilityStep::FileSynced, source).is_some(),
        "{target:?} was published before {source:?} was synced: {steps:?}"
    );
    assert!(
        steps[published + 1..]
            .iter()
            .any(|(step, path)| *step == DurabilityStep::DirSynced && path == parent),
        "{target:?}'s directory was not synced after publication: {steps:?}"
    );
}

/// Every directory created for `target` below `root` has a durable entry
/// before `target` is published.
fn assert_new_directories_durable(steps: &Steps, root: &Path, target: &Path) {
    let published = position(steps, DurabilityStep::Published, target).expect("published");
    let mut directory = target.parent().expect("parent");
    while directory != root {
        let parent = directory.parent().expect("parent");
        assert!(
            position(&steps[..published], DurabilityStep::DirSynced, parent).is_some(),
            "entry for new directory {directory:?} was not synced: {steps:?}"
        );
        directory = parent;
    }
}

#[tokio::test]
async fn put_blob_syncs_data_before_rename_and_directories_after() {
    let temp = TempDir::new().expect("temp dir");
    let backend = LocalStorageBackend::new(temp.path());
    let target = temp.path().join("snapshots/a/manifest.json");

    backend
        .put_blob(
            "snapshots/a/manifest.json",
            body(),
            BlobPutOptions::default(),
        )
        .await
        .expect("put blob");

    let steps = durability_log::take_under(temp.path());
    assert_durably_published(&steps, &target);
    assert_new_directories_durable(&steps, temp.path(), &target);
}

#[tokio::test]
async fn put_blob_if_not_exists_syncs_data_before_link_and_directory_after() {
    let temp = TempDir::new().expect("temp dir");
    let backend = LocalStorageBackend::new(temp.path());
    let target = temp.path().join("locks/repository");

    let created = backend
        .put_blob_if_not_exists("locks/repository", body(), BlobPutOptions::default())
        .await
        .expect("conditional put");
    assert!(created.is_some());

    let steps = durability_log::take_under(temp.path());
    assert_durably_published(&steps, &target);
    assert_new_directories_durable(&steps, temp.path(), &target);
}

#[tokio::test]
async fn copy_blob_syncs_the_copy_before_rename_and_directory_after() {
    let temp = TempDir::new().expect("temp dir");
    let backend = LocalStorageBackend::new(temp.path());
    backend
        .put_blob("staging/object", body(), BlobPutOptions::default())
        .await
        .expect("put blob");
    let _ = durability_log::take_under(temp.path());
    let target = temp.path().join("objects/object");

    backend
        .copy_blob("staging/object", "objects/object")
        .await
        .expect("copy blob");

    let steps = durability_log::take_under(temp.path());
    assert_durably_published(&steps, &target);
    assert_new_directories_durable(&steps, temp.path(), &target);
}

#[tokio::test]
async fn delete_blob_syncs_the_directory_after_removal() {
    let temp = TempDir::new().expect("temp dir");
    let backend = LocalStorageBackend::new(temp.path());
    backend
        .put_blob("objects/object", body(), BlobPutOptions::default())
        .await
        .expect("put blob");
    let _ = durability_log::take_under(temp.path());
    let target = temp.path().join("objects/object");

    backend.delete_blob("objects/object").await.expect("delete");
    let steps = durability_log::take_under(temp.path());
    let removed = position(&steps, DurabilityStep::Published, &target).expect("removed");
    assert!(
        position(
            &steps[removed + 1..],
            DurabilityStep::DirSynced,
            target.parent().expect("parent")
        )
        .is_some(),
        "directory not synced after removal: {steps:?}"
    );

    // Deleting the now-missing key, or one in a missing directory, succeeds.
    backend
        .delete_blob("objects/object")
        .await
        .expect("delete missing");
    backend
        .delete_blob_once("missing/object")
        .await
        .expect("delete in missing directory");
}

#[tokio::test]
async fn streamed_objects_and_their_metadata_are_durable() {
    let temp = TempDir::new().expect("temp dir");
    let backend = LocalStorageBackend::new(temp.path());
    let object = backend
        .put_object_stream(
            "bucket",
            "recordings/one",
            None,
            ObjectMetadata::default(),
            body(),
        )
        .await
        .expect("put object stream");
    let object_path = temp.path().join(
        backend
            .object_rel_for(&object.bucket, &object.key)
            .expect("object path"),
    );
    let metadata_path = temp.path().join(
        backend
            .object_metadata_rel_for(&object.bucket, &object.key)
            .expect("metadata path"),
    );

    let steps = durability_log::take_under(temp.path());
    assert_durably_published(&steps, &object_path);
    assert_durably_published(&steps, &metadata_path);
    assert_new_directories_durable(&steps, temp.path(), &object_path);
    assert_new_directories_durable(&steps, temp.path(), &metadata_path);

    backend
        .delete_object("bucket", "recordings/one")
        .await
        .expect("delete object");
    let steps = durability_log::take_under(temp.path());
    for path in [&object_path, &metadata_path] {
        let removed = position(&steps, DurabilityStep::Published, path).expect("removed");
        assert!(
            steps[removed + 1..].iter().any(|(step, synced)| {
                *step == DurabilityStep::DirSynced && Some(synced.as_path()) == path.parent()
            }),
            "directory of {path:?} not synced after removal: {steps:?}"
        );
    }
}

/// Whether `target` is certainly present after a crash at the end of
/// `done`: it was published from a file synced beforehand, and its
/// directory was synced afterwards.
fn durably_present(done: &[(DurabilityStep, PathBuf)], target: &Path) -> bool {
    let Some(published) = position(done, DurabilityStep::Published, target) else {
        return false;
    };
    let parent = target.parent().expect("parent");
    let source_synced = match published.checked_sub(1).map(|index| &done[index]) {
        Some((DurabilityStep::PublishedFrom, source)) => {
            position(&done[..published], DurabilityStep::FileSynced, source).is_some()
        }
        _ => false,
    };
    source_synced
        && done[published + 1..]
            .iter()
            .any(|(step, path)| *step == DurabilityStep::DirSynced && path == parent)
}

/// A crash or power loss at any step of a streamed object's completion
/// never leaves the object present without its metadata, which listings
/// would silently omit (#540). A rename may or may not survive a crash
/// until its directory is synced, so the object may be present as soon
/// as it is renamed, and its metadata counts only once durable.
#[tokio::test]
async fn object_completion_never_exposes_an_object_without_durable_metadata() {
    let temp = TempDir::new().expect("temp dir");
    let backend = LocalStorageBackend::new(temp.path());
    let mut writer = backend
        .create_multipart_object(
            "recordings",
            "sessions/alpha/video.webm",
            None,
            ObjectMetadata::new(),
        )
        .await
        .expect("create writer");
    writer
        .write_chunk(Bytes::from_static(b"payload"))
        .await
        .expect("write");
    let _ = durability_log::take_under(temp.path());
    writer.complete().await.expect("complete");

    let steps = durability_log::take_under(temp.path());
    let object = temp.path().join("recordings/sessions/alpha/video.webm");
    let metadata = temp.path().join(
        ".graphql-orm-storage/object-metadata/recordings/sessions/alpha/video.webm.metadata.json",
    );
    for crash in 0..=steps.len() {
        let done = &steps[..crash];
        let object_may_be_present = position(done, DurabilityStep::Published, &object).is_some();
        assert!(
            !object_may_be_present || durably_present(done, &metadata),
            "a crash after step {crash} can keep the object without its metadata: {done:?}"
        );
    }
    assert!(durably_present(&steps, &object), "{steps:?}");
    assert!(durably_present(&steps, &metadata), "{steps:?}");
}

#[tokio::test]
async fn multipart_completion_makes_new_directories_durable() {
    let temp = TempDir::new().expect("temp dir");
    let backend = LocalStorageBackend::new(temp.path());
    let handle = backend
        .start_multipart("archives/2026/object.bin", MultipartStartOptions::default())
        .await
        .expect("start");
    let steps = durability_log::take_under(temp.path());
    // Staging creates `.graphql-orm-storage/multipart`: both entries are synced.
    let internal = temp.path().join(super::INTERNAL_STORAGE_DIR);
    for directory in [temp.path(), internal.as_path()] {
        assert!(
            position(&steps, DurabilityStep::DirSynced, directory).is_some(),
            "staging directory entry in {directory:?} not synced: {steps:?}"
        );
    }

    let receipt = backend
        .upload_part(&handle, 1, body())
        .await
        .expect("upload part");
    let _ = durability_log::take_under(temp.path());
    backend
        .complete_multipart(&handle, &[receipt])
        .await
        .expect("complete");

    let target = temp.path().join("archives/2026/object.bin");
    let steps = durability_log::take_under(temp.path());
    assert_durably_published(&steps, &target);
    assert_new_directories_durable(&steps, temp.path(), &target);
}

#[tokio::test]
async fn a_directory_created_by_another_writer_is_made_durable() {
    let temp = TempDir::new().expect("temp dir");
    // Another writer created `shared` and has not synced the root yet.
    std::fs::create_dir(temp.path().join("shared")).expect("create directory");
    let backend = LocalStorageBackend::new(temp.path());

    backend
        .put_blob("shared/one", body(), BlobPutOptions::default())
        .await
        .expect("put blob");
    let steps = durability_log::take_under(temp.path());
    let target = temp.path().join("shared/one");
    let published = position(&steps, DurabilityStep::Published, &target).expect("published");
    assert!(
        position(&steps[..published], DurabilityStep::DirSynced, temp.path()).is_some(),
        "entry for the existing directory was not synced: {steps:?}"
    );

    // A known-durable directory is not synced again, by this backend or a
    // clone of it.
    backend
        .clone()
        .put_blob("shared/two", body(), BlobPutOptions::default())
        .await
        .expect("put blob");
    let steps = durability_log::take_under(temp.path());
    assert!(
        position(&steps, DurabilityStep::DirSynced, temp.path()).is_none(),
        "known-durable directory synced again: {steps:?}"
    );

    // A separate backend does not know the directory is durable.
    LocalStorageBackend::new(temp.path())
        .put_blob("shared/three", body(), BlobPutOptions::default())
        .await
        .expect("put blob");
    let steps = durability_log::take_under(temp.path());
    assert!(position(&steps, DurabilityStep::DirSynced, temp.path()).is_some());

    // A remembered directory that was removed and recreated is synced again.
    std::fs::remove_dir_all(temp.path().join("shared")).expect("remove directory");
    backend
        .put_blob("shared/four", body(), BlobPutOptions::default())
        .await
        .expect("put blob");
    let steps = durability_log::take_under(temp.path());
    assert!(
        position(&steps, DurabilityStep::DirSynced, temp.path()).is_some(),
        "recreated directory was not synced: {steps:?}"
    );
}

#[tokio::test]
async fn conditional_put_syncs_an_existing_entry_and_never_invites_a_retry() {
    let temp = TempDir::new().expect("temp dir");
    let backend = LocalStorageBackend::new(temp.path());
    backend
        .put_blob_if_not_exists("locks/one", body(), BlobPutOptions::default())
        .await
        .expect("create");
    let _ = durability_log::take_under(temp.path());

    let existing = backend
        .put_blob_if_not_exists("locks/one", body(), BlobPutOptions::default())
        .await
        .expect("existing");
    assert!(existing.is_none());
    let steps = durability_log::take_under(temp.path());
    assert!(
        position(
            &steps,
            DurabilityStep::DirSynced,
            &temp.path().join("locks")
        )
        .is_some(),
        "observed entry was not synced: {steps:?}"
    );

    // A failed sync after the link reports a non-retryable error whose
    // outcome is unknown: the key exists, so a retry would find it taken.
    durability_log::fail_next_dir_sync(&temp.path().join("locks"));
    let error = backend
        .put_blob_if_not_exists("locks/two", body(), BlobPutOptions::default())
        .await
        .expect_err("sync failure");
    assert!(matches!(error, StorageError::SingleAttemptFailed { .. }));
    assert!(!error.is_retryable());
    assert!(
        backend
            .put_blob_if_not_exists("locks/two", body(), BlobPutOptions::default())
            .await
            .expect("retry")
            .is_none()
    );
}

#[tokio::test]
async fn a_remembered_directory_is_forgotten_before_it_is_recreated() {
    let temp = TempDir::new().expect("temp dir");
    let backend = LocalStorageBackend::new(temp.path());
    backend
        .put_blob("a/b/one", body(), BlobPutOptions::default())
        .await
        .expect("put blob");
    std::fs::remove_dir_all(temp.path().join("a/b")).expect("remove directory");
    let _ = durability_log::take_under(temp.path());

    // Writer X finds the remembered `a/b` missing and recreates it, but
    // has not made its entry durable yet when writer Y arrives. The
    // injected failure stops X at that point.
    durability_log::fail_next_dir_sync(&temp.path().join("a"));
    backend
        .put_blob("a/b/two", body(), BlobPutOptions::default())
        .await
        .expect_err("writer X stops before syncing the entry");
    assert!(temp.path().join("a/b").is_dir());
    let _ = durability_log::take_under(temp.path());

    // Writer Y finds `a/b` present and must not trust it.
    backend
        .put_blob("a/b/three", body(), BlobPutOptions::default())
        .await
        .expect("writer Y");
    let steps = durability_log::take_under(temp.path());
    let target = temp.path().join("a/b/three");
    let published = position(&steps, DurabilityStep::Published, &target).expect("published");
    assert!(
        position(
            &steps[..published],
            DurabilityStep::DirSynced,
            &temp.path().join("a")
        )
        .is_some(),
        "writer Y trusted the recreated directory: {steps:?}"
    );
}

#[tokio::test]
async fn a_failed_directory_sync_is_retried_by_the_next_write() {
    let temp = TempDir::new().expect("temp dir");
    let backend = LocalStorageBackend::new(temp.path());
    durability_log::fail_next_dir_sync(temp.path());
    let error = backend
        .put_blob("fresh/one", body(), BlobPutOptions::default())
        .await
        .expect_err("sync failure");
    assert!(matches!(error, StorageError::Io { .. }));
    let _ = durability_log::take_under(temp.path());

    // `fresh` now exists, but its entry was never synced.
    backend
        .put_blob("fresh/one", body(), BlobPutOptions::default())
        .await
        .expect("retry");
    let steps = durability_log::take_under(temp.path());
    assert!(
        position(&steps, DurabilityStep::DirSynced, temp.path()).is_some(),
        "entry left unsynced by the failed write was not synced: {steps:?}"
    );
}

#[test]
fn only_unsupported_directory_sync_errors_are_tolerated() {
    // Tolerated only where the errno values are confirmed.
    for code in [9, 22] {
        assert_eq!(
            directory_sync_unsupported(&std::io::Error::from_raw_os_error(code)),
            KNOWN_DIRECTORY_SYNC_ERRNOS
        );
    }
    if KNOWN_DIRECTORY_SYNC_ERRNOS {
        assert_eq!(
            std::io::Error::from_raw_os_error(22).kind(),
            std::io::ErrorKind::InvalidInput,
            "EINVAL has the expected value"
        );
    }
    for code in [1, 5, 13, 28, 30] {
        assert!(!directory_sync_unsupported(
            &std::io::Error::from_raw_os_error(code)
        ));
    }
}

#[tokio::test]
async fn multipart_post_publication_sync_failure_is_single_attempt() {
    let temp = TempDir::new().expect("temp dir");
    let backend = LocalStorageBackend::new(temp.path());
    backend
        .put_blob("objects/warm", body(), BlobPutOptions::default())
        .await
        .expect("prepare durable parent");
    let upload = backend
        .start_multipart("objects/item", MultipartStartOptions::default())
        .await
        .expect("start upload");
    let receipt = backend
        .upload_part(&upload, 1, body())
        .await
        .expect("store part");
    durability_log::fail_next_dir_sync(&temp.path().join("objects"));

    let error = backend
        .complete_multipart(&upload, &[receipt])
        .await
        .expect_err("post-publication sync failure");
    assert!(matches!(error, StorageError::SingleAttemptFailed { .. }));
    assert!(!error.is_retryable());
    assert!(
        backend
            .blob_exists("objects/item")
            .await
            .expect("check publication")
    );
}

#[tokio::test]
async fn local_blob_reads_report_lengths_and_use_larger_frames() {
    use futures_util::StreamExt;

    let temp = TempDir::new().expect("temp dir");
    let backend = LocalStorageBackend::new(temp.path());
    let bytes = Bytes::from(vec![42; 128 * 1024]);
    backend
        .put_blob(
            "file",
            StorageByteStream::from_bytes(bytes.clone()),
            BlobPutOptions::default(),
        )
        .await
        .unwrap();

    let blob = backend.get_blob("file").await.unwrap();
    assert_eq!(blob.body.size_hint(), Some(bytes.len() as u64));
    let first = blob.body.into_inner().next().await.unwrap().unwrap();
    assert!(first.len() > 4096);
    assert_eq!(first, bytes.slice(..first.len()));

    let range = backend
        .get_blob_range("file", (bytes.len() as u64 - 1)..u64::MAX)
        .await
        .unwrap();
    assert_eq!(range.body.size_hint(), Some(1));
    assert_eq!(
        crate::collect_storage_stream(range.body)
            .await
            .unwrap()
            .as_ref(),
        [42]
    );
}

/// Verifies that the instrumented blocking filesystem helpers
/// (`ensure_internal_dir`, `aliases_internal_dir`, `open_root`,
/// `Dir::open_root`, `Dir::open_root_nofollow`, `locate_blocking`,
/// `prepare_blocking`, `sync_dir`, and `sync_dir_blocking`) never run inline on
/// the async runtime thread across local `BlobStore`, `MultipartBlobStore`,
/// `StreamingObjectStore`, and `sweep_temp_files` operations.
#[tokio::test(flavor = "current_thread")]
async fn local_operations_keep_instrumented_blocking_fs_helpers_off_async_worker() {
    use std::time::Duration;

    use super::async_poll_guard::run_guarded;

    let temp = TempDir::new().expect("temp dir");
    let backend = LocalStorageBackend::new(temp.path());

    run_guarded(backend.put_blob("dir/a.bin", body(), BlobPutOptions::default()))
        .await
        .expect("put_blob");
    let _ = run_guarded(backend.sweep_temp_files(Duration::ZERO))
        .await
        .expect("sweep_temp_files");

    run_guarded(backend.put_blob_if_not_exists("dir/b.bin", body(), BlobPutOptions::default()))
        .await
        .expect("put_blob_if_not_exists")
        .expect("created");
    run_guarded(backend.copy_blob("dir/a.bin", "dir/c.bin"))
        .await
        .expect("copy_blob");
    assert!(
        run_guarded(backend.blob_exists("dir/a.bin"))
            .await
            .expect("blob_exists")
    );
    assert!(
        run_guarded(backend.head_blob("dir/a.bin"))
            .await
            .expect("head_blob")
            .is_some()
    );
    let blob = run_guarded(backend.get_blob("dir/a.bin"))
        .await
        .expect("get_blob");
    drop(blob);
    let range = run_guarded(backend.get_blob_range("dir/a.bin", 0..2))
        .await
        .expect("get_blob_range");
    drop(range);
    let page = run_guarded(backend.list_blobs_page("dir/", None, 10))
        .await
        .expect("list_blobs_page");
    assert_eq!(page.keys, ["dir/a.bin", "dir/b.bin", "dir/c.bin"]);
    run_guarded(backend.delete_blob("dir/c.bin"))
        .await
        .expect("delete_blob");
    run_guarded(backend.delete_blob_once("dir/b.bin"))
        .await
        .expect("delete_blob_once");

    let handle =
        run_guarded(backend.start_multipart("dir/multi.bin", MultipartStartOptions::default()))
            .await
            .expect("start_multipart");
    let receipt = run_guarded(backend.upload_part(&handle, 1, body()))
        .await
        .expect("upload_part");
    run_guarded(backend.complete_multipart(&handle, &[receipt]))
        .await
        .expect("complete_multipart");
    let _ = run_guarded(backend.list_incomplete_multipart("", None, 10))
        .await
        .expect("list_incomplete_multipart");

    let info = run_guarded(backend.put_object_stream(
        "media",
        "clip.bin",
        None,
        ObjectMetadata::new(),
        body(),
    ))
    .await
    .expect("put_object_stream");
    assert_eq!(info.key, "clip.bin");
    let _ = run_guarded(backend.get_object_metadata("media", "clip.bin"))
        .await
        .expect("get_object_metadata");
    let _ = run_guarded(backend.get_object_range("media", "clip.bin", 0..2))
        .await
        .expect("get_object_range");
    let objects = run_guarded(backend.list_objects("media", ""))
        .await
        .expect("list_objects");
    assert_eq!(objects.len(), 1);
    run_guarded(backend.delete_object("media", "clip.bin"))
        .await
        .expect("delete_object");
}

#[tokio::test]
async fn writes_recreate_removed_internal_dir_before_alias_checks() {
    let temp = TempDir::new().expect("temp dir");
    let backend = LocalStorageBackend::new(temp.path());
    let cloned = backend.clone();
    let internal = temp.path().join(super::INTERNAL_STORAGE_DIR);

    backend
        .put_blob("dir/first.bin", body(), BlobPutOptions::default())
        .await
        .expect("first write");
    assert!(internal.is_dir(), "first write creates internal dir");

    // Remove only the internal directory and verify a subsequent write via a
    // clone still recreates it so alias checks detect the internal namespace.
    std::fs::remove_dir_all(&internal).expect("remove internal dir");
    assert!(!internal.exists());
    assert!(
        !cloned.aliases_internal_dir(super::INTERNAL_STORAGE_DIR),
        "missing internal dir cannot be compared for aliasing"
    );

    cloned
        .put_blob("dir/second.bin", body(), BlobPutOptions::default())
        .await
        .expect("second write");
    assert!(
        internal.is_dir(),
        "subsequent write must recreate removed internal dir"
    );
    assert!(
        cloned.aliases_internal_dir(super::INTERNAL_STORAGE_DIR),
        "recreated internal dir must restore alias detection"
    );
    assert!(matches!(
        cloned.check_root_name(super::INTERNAL_STORAGE_DIR),
        Err(StorageError::InvalidStorageKey { .. })
    ));

    // Wipe and recreate the entire storage root (for example during a restore),
    // then verify a write targeting the internal namespace recreates the
    // internal directory before name/alias checks and rejects the key.
    std::fs::remove_dir_all(temp.path()).expect("wipe storage root");
    std::fs::create_dir(temp.path()).expect("recreate storage root");
    assert!(!internal.exists());

    let rejected = backend
        .put_blob(
            ".graphql-orm-storage/object-metadata/media/clip.bin.metadata.json",
            body(),
            BlobPutOptions::default(),
        )
        .await;
    assert!(matches!(
        rejected,
        Err(StorageError::InvalidStorageKey { .. })
    ));
    assert!(
        internal.is_dir(),
        "write after root wipe must recreate internal dir before name checks"
    );
    assert!(matches!(
        backend
            .check_root_name(".graphql-orm-storage/object-metadata/media/clip.bin.metadata.json"),
        Err(StorageError::InvalidStorageKey { .. })
    ));
}

/// Verifies every staged part receipt in `steps` obeys strict crash-safety
/// ordering: its `.data` file was synced and its directory entry synced before
/// the receipt rename, its temporary receipt file was synced before the rename,
/// and the upload directory was synced again after the rename.
fn assert_part_receipt_durability(steps: &Steps, upload_dir: &Path, part_number: u32) {
    let receipt_path = upload_dir.join(format!("part-{part_number:05}.json"));
    let data_prefix = format!("part-{part_number:05}.");
    let published_indices: Vec<usize> = steps
        .iter()
        .enumerate()
        .filter_map(|(index, (step, path))| {
            (*step == DurabilityStep::Published && path == &receipt_path).then_some(index)
        })
        .collect();
    assert!(
        !published_indices.is_empty(),
        "receipt {receipt_path:?} was never published: {steps:?}"
    );
    for published in published_indices {
        let temp_receipt = match published.checked_sub(1).map(|index| &steps[index]) {
            Some((DurabilityStep::PublishedFrom, source)) => source,
            _ => panic!("receipt {receipt_path:?} was not published from a temp file: {steps:?}"),
        };
        assert!(
            position(
                &steps[..published - 1],
                DurabilityStep::FileSynced,
                temp_receipt
            )
            .is_some(),
            "receipt {receipt_path:?} published before temp {temp_receipt:?} was synced: {steps:?}"
        );
        let data_synced = steps[..published]
            .iter()
            .enumerate()
            .rev()
            .find_map(|(index, (step, path))| {
                (*step == DurabilityStep::FileSynced
                    && path.parent() == Some(upload_dir)
                    && path
                        .file_name()
                        .and_then(|name| name.to_str())
                        .is_some_and(|name| {
                            name.starts_with(&data_prefix) && name.ends_with(".data")
                        }))
                .then_some(index)
            })
            .unwrap_or_else(|| {
                panic!(
                    "part {part_number} data file was not synced before receipt publish: {steps:?}"
                )
            });
        assert!(
            steps[data_synced + 1..published]
                .iter()
                .any(|(step, path)| *step == DurabilityStep::DirSynced && path == upload_dir),
            "upload dir was not synced between part {part_number} data sync and receipt publish: {steps:?}"
        );
        assert!(
            steps[published + 1..]
                .iter()
                .any(|(step, path)| *step == DurabilityStep::DirSynced && path == upload_dir),
            "upload dir was not synced after receipt {receipt_path:?} publish: {steps:?}"
        );
    }
}

#[tokio::test]
async fn multipart_upload_part_preserves_strict_crash_ordering() {
    let temp = TempDir::new().expect("temp dir");
    let backend = LocalStorageBackend::new(temp.path());
    let handle = backend
        .start_multipart("uploads/single.bin", MultipartStartOptions::default())
        .await
        .expect("start");
    let upload_dir = temp
        .path()
        .join(super::INTERNAL_STORAGE_DIR)
        .join("multipart")
        .join(&handle.upload_id);
    let _ = durability_log::take_under(temp.path());

    let first = backend
        .upload_part(
            &handle,
            1,
            StorageByteStream::from_bytes(Bytes::from_static(b"first-attempt")),
        )
        .await
        .expect("upload part 1");
    let steps = durability_log::take_under(temp.path());
    assert_part_receipt_durability(&steps, &upload_dir, 1);

    let replacement = backend
        .upload_part(
            &handle,
            1,
            StorageByteStream::from_bytes(Bytes::from_static(b"second-attempt")),
        )
        .await
        .expect("replace part 1");
    assert_ne!(first.sha256, replacement.sha256);
    let steps = durability_log::take_under(temp.path());
    assert_part_receipt_durability(&steps, &upload_dir, 1);

    let data_files: Vec<_> = std::fs::read_dir(&upload_dir)
        .expect("read upload dir")
        .filter_map(Result::ok)
        .filter(|entry| {
            entry
                .file_name()
                .to_str()
                .is_some_and(|name| name.ends_with(".data"))
        })
        .collect();
    assert_eq!(
        data_files.len(),
        1,
        "superseded part data file should be removed after post-rename sync"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn multipart_concurrent_upload_parts_batch_directory_syncs_and_preserve_ordering() {
    let temp = TempDir::new().expect("temp dir");
    let backend = LocalStorageBackend::new(temp.path());
    let handle = backend
        .start_multipart("uploads/batched.bin", MultipartStartOptions::default())
        .await
        .expect("start");
    let multipart_root = temp
        .path()
        .join(super::INTERNAL_STORAGE_DIR)
        .join("multipart");
    let upload_dir = multipart_root.join(&handle.upload_id);
    let lock_path = multipart_root.join(format!("{}.lock", handle.upload_id));
    let _ = durability_log::take_under(temp.path());

    // Hold the upload's advisory lock while 8 concurrent uploads finish writing
    // their data and temporary receipt files and enqueue on the batcher.
    let lock_file = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(&lock_path)
        .expect("open lock file");
    lock_file.lock().expect("hold advisory lock");

    let committer = backend.multipart_committer(&handle.upload_id);
    let part_count = 8_u32;
    let mut tasks = Vec::new();
    for part_number in 1..=part_count {
        let store = backend.clone();
        let upload = handle.clone();
        let payload = Bytes::from(vec![u8::try_from(part_number).unwrap(); 4096]);
        tasks.push(tokio::spawn(async move {
            store
                .upload_part(&upload, part_number, StorageByteStream::from_bytes(payload))
                .await
        }));
    }

    // Wait until all 8 concurrent uploads have finished writing their data and
    // temporary receipt files and submitted to the batcher while the advisory
    // lock is held.
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(15);
    while committer.submitted_len() < part_count as usize {
        assert!(
            std::time::Instant::now() < deadline,
            "timed out waiting for concurrent parts to enqueue (submitted: {})",
            committer.submitted_len()
        );
        tokio::time::sleep(std::time::Duration::from_millis(5)).await;
    }

    drop(lock_file);

    let mut receipts = Vec::new();
    for task in tasks {
        receipts.push(task.await.expect("join part task").expect("upload part"));
    }
    receipts.sort_by_key(|receipt| receipt.part_number);

    let steps = durability_log::take_under(temp.path());
    let dir_sync_count = steps
        .iter()
        .filter(|(step, path)| *step == DurabilityStep::DirSynced && path == &upload_dir)
        .count();
    assert!(
        dir_sync_count <= 4,
        "expected batched directory syncs (<= 4 for 8 parts, unbatched would be 16), got {dir_sync_count}: {steps:?}"
    );
    for part_number in 1..=part_count {
        assert_part_receipt_durability(&steps, &upload_dir, part_number);
    }

    let outcome = backend
        .complete_multipart(&handle, &receipts)
        .await
        .expect("complete batched upload");
    let expected: Vec<u8> = (1..=part_count)
        .flat_map(|n| vec![u8::try_from(n).unwrap(); 4096])
        .collect();
    assert_eq!(outcome.size_bytes, expected.len() as u64);
    assert_eq!(
        outcome.sha256_hex.as_deref(),
        Some(crate::sha256_hex(&expected).as_str())
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn multipart_concurrent_same_part_replacement_in_one_batch_reclaims_superseded_data() {
    let temp = TempDir::new().expect("temp dir");
    let backend = LocalStorageBackend::new(temp.path());
    let handle = backend
        .start_multipart(
            "uploads/replace-batch.bin",
            MultipartStartOptions::default(),
        )
        .await
        .expect("start");
    let multipart_root = temp
        .path()
        .join(super::INTERNAL_STORAGE_DIR)
        .join("multipart");
    let upload_dir = multipart_root.join(&handle.upload_id);
    let lock_path = multipart_root.join(format!("{}.lock", handle.upload_id));

    backend
        .upload_part(
            &handle,
            1,
            StorageByteStream::from_bytes(Bytes::from_static(b"initial")),
        )
        .await
        .expect("initial part 1");

    let lock_file = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(&lock_path)
        .expect("open lock file");
    lock_file.lock().expect("hold advisory lock");

    let committer = backend.multipart_committer(&handle.upload_id);
    let candidates = [
        Bytes::from_static(b"candidate-1"),
        Bytes::from_static(b"candidate-2"),
        Bytes::from_static(b"candidate-3"),
    ];
    let mut tasks = Vec::new();
    for payload in &candidates {
        let store = backend.clone();
        let upload = handle.clone();
        let body = payload.clone();
        tasks.push(tokio::spawn(async move {
            store
                .upload_part(&upload, 1, StorageByteStream::from_bytes(body))
                .await
        }));
    }

    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(15);
    while committer.submitted_len() < candidates.len() {
        assert!(
            std::time::Instant::now() < deadline,
            "timed out waiting for replacements to enqueue (submitted: {})",
            committer.submitted_len()
        );
        tokio::time::sleep(std::time::Duration::from_millis(5)).await;
    }

    drop(lock_file);

    for task in tasks {
        task.await.expect("join").expect("replace part 1");
    }

    let listed = backend.list_parts(&handle).await.expect("list parts");
    assert_eq!(listed.len(), 1);
    let data_files: Vec<_> = std::fs::read_dir(&upload_dir)
        .expect("read upload dir")
        .filter_map(Result::ok)
        .filter(|entry| {
            entry
                .file_name()
                .to_str()
                .is_some_and(|name| name.ends_with(".data"))
        })
        .collect();
    assert_eq!(
        data_files.len(),
        1,
        "all superseded data files must be reclaimed after batched replacements"
    );

    let outcome = backend
        .complete_multipart(&handle, &listed)
        .await
        .expect("complete");
    let stored = crate::collect_storage_stream(
        backend
            .get_blob("uploads/replace-batch.bin")
            .await
            .expect("get")
            .body,
    )
    .await
    .expect("collect");
    assert!(
        candidates
            .iter()
            .any(|candidate| candidate.as_ref() == stored.as_ref()),
        "published bytes must match one complete candidate, not an interleaving"
    );
    assert_eq!(
        outcome.sha256_hex.as_deref(),
        Some(crate::sha256_hex(&stored).as_str())
    );
}

#[tokio::test]
async fn multipart_upload_part_dir_sync_failures_preserve_safety() {
    let temp = TempDir::new().expect("temp dir");
    let backend = LocalStorageBackend::new(temp.path());
    let handle = backend
        .start_multipart("uploads/sync-fail.bin", MultipartStartOptions::default())
        .await
        .expect("start");
    let upload_dir = temp
        .path()
        .join(super::INTERNAL_STORAGE_DIR)
        .join("multipart")
        .join(&handle.upload_id);

    // 1. Pre-rename dir sync failure: no receipt is committed and temporary
    //    staging files are cleaned up.
    durability_log::fail_next_dir_sync(&upload_dir);
    let err = backend
        .upload_part(
            &handle,
            1,
            StorageByteStream::from_bytes(Bytes::from_static(b"aborted-by-sync")),
        )
        .await
        .expect_err("pre-rename dir sync failure");
    assert!(matches!(err, StorageError::Io { .. }), "{err:?}");
    assert!(
        backend.list_parts(&handle).await.expect("list").is_empty(),
        "pre-rename sync failure must not commit a receipt"
    );
    let leftovers: Vec<_> = std::fs::read_dir(&upload_dir)
        .expect("read upload dir")
        .filter_map(Result::ok)
        .filter(|entry| {
            entry
                .file_name()
                .to_str()
                .is_some_and(|name| name.ends_with(".data") || name.ends_with(".tmp"))
        })
        .collect();
    assert!(
        leftovers.is_empty(),
        "pre-rename sync failure must clean up uncommitted files: {leftovers:?}"
    );

    // Commit an initial part 1 cleanly.
    backend
        .upload_part(
            &handle,
            1,
            StorageByteStream::from_bytes(Bytes::from_static(b"committed-v1")),
        )
        .await
        .expect("commit part 1");

    // 2. Post-rename dir sync failure during replacement (skip the pre-rename
    //    sync, fail the post-rename sync): both old and new `.data` files must
    //    be retained because the rename already executed.
    durability_log::fail_dir_sync_after_skipping(&upload_dir, 1);
    let err = backend
        .upload_part(
            &handle,
            1,
            StorageByteStream::from_bytes(Bytes::from_static(b"replacement-v2")),
        )
        .await
        .expect_err("post-rename dir sync failure");
    assert!(matches!(err, StorageError::Io { .. }), "{err:?}");
    let data_files: Vec<_> = std::fs::read_dir(&upload_dir)
        .expect("read upload dir")
        .filter_map(Result::ok)
        .filter(|entry| {
            entry
                .file_name()
                .to_str()
                .is_some_and(|name| name.ends_with(".data"))
        })
        .collect();
    assert_eq!(
        data_files.len(),
        2,
        "post-rename sync failure must retain both old and new data files"
    );
}

#[tokio::test]
async fn multipart_single_part_completion_detects_tampered_data_and_reports_sha256() {
    let temp = TempDir::new().expect("temp dir");
    let backend = LocalStorageBackend::new(temp.path());

    // Tampered single-part data file must still fail with ReceiptMismatch.
    let tampered = backend
        .start_multipart("uploads/tampered-one.bin", MultipartStartOptions::default())
        .await
        .expect("start tampered");
    let receipt = backend
        .upload_part(
            &tampered,
            1,
            StorageByteStream::from_bytes(Bytes::from_static(b"original-bytes")),
        )
        .await
        .expect("upload part");
    let upload_dir = temp
        .path()
        .join(super::INTERNAL_STORAGE_DIR)
        .join("multipart")
        .join(&tampered.upload_id);
    let data_path = std::fs::read_dir(&upload_dir)
        .expect("read upload dir")
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .find(|path| path.extension().and_then(|ext| ext.to_str()) == Some("data"))
        .expect("staged part data file");
    std::fs::write(&data_path, b"corruptedbytes").expect("tamper data file");

    let err = backend
        .complete_multipart(&tampered, &[receipt])
        .await
        .expect_err("tampered part must fail completion");
    assert!(
        matches!(
            err,
            StorageError::Multipart {
                kind: crate::MultipartErrorKind::ReceiptMismatch,
                ..
            }
        ),
        "expected ReceiptMismatch, got {err:?}"
    );
    assert!(
        !backend
            .blob_exists("uploads/tampered-one.bin")
            .await
            .expect("exists")
    );

    // Untampered single-part upload computes the exact object SHA-256 in one pass.
    let clean = backend
        .start_multipart("uploads/clean-one.bin", MultipartStartOptions::default())
        .await
        .expect("start clean");
    let payload = b"single-part-payload";
    let receipt = backend
        .upload_part(
            &clean,
            1,
            StorageByteStream::from_bytes(Bytes::from_static(payload)),
        )
        .await
        .expect("upload clean part");
    let outcome = backend
        .complete_multipart(&clean, &[receipt])
        .await
        .expect("complete clean single-part upload");
    assert_eq!(outcome.size_bytes, payload.len() as u64);
    assert_eq!(
        outcome.sha256_hex.as_deref(),
        Some(crate::sha256_hex(payload).as_str())
    );
}
