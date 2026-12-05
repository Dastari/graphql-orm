use std::path::{Path, PathBuf};

use bytes::Bytes;
use tempfile::TempDir;

use super::{LocalStorageBackend, race_hook};
use crate::{BlobPutOptions, BlobStore, StorageByteStream, collect_storage_stream};

struct Fixture {
    _owned: TempDir,
    root: PathBuf,
    outside: PathBuf,
    backend: LocalStorageBackend,
}

async fn fixture() -> Fixture {
    let owned = TempDir::new().expect("temp dir");
    let root = owned.path().join("root");
    let outside = owned.path().join("outside");
    std::fs::create_dir_all(&outside).expect("outside");
    std::fs::write(outside.join("x"), b"outside").expect("outside file");
    let backend = LocalStorageBackend::new(&root);
    backend
        .put_blob(
            "dir/x",
            StorageByteStream::from_bytes(Bytes::from_static(b"inside")),
            BlobPutOptions::default(),
        )
        .await
        .expect("seed");
    Fixture {
        _owned: owned,
        root,
        outside,
        backend,
    }
}

/// Once the operation has resolved `dir`, moves it to `moved` and puts a
/// link to the outside directory in its place.
fn swap_after_resolution(root: &Path, outside: &Path) {
    let (root, outside) = (root.to_path_buf(), outside.to_path_buf());
    race_hook::set(&root.clone(), move || {
        std::fs::rename(root.join("dir"), root.join("moved")).expect("move directory");
        std::os::unix::fs::symlink(&outside, root.join("dir")).expect("link");
    });
}

fn outside_untouched(fixture: &Fixture) {
    let names: Vec<_> = std::fs::read_dir(&fixture.outside)
        .expect("outside")
        .map(|entry| entry.expect("entry").file_name())
        .collect();
    assert_eq!(names, ["x"], "nothing created outside the root");
    assert_eq!(
        std::fs::read(fixture.outside.join("x")).expect("outside file"),
        b"outside"
    );
}

#[tokio::test]
async fn a_write_keeps_the_directory_it_resolved() {
    let fixture = fixture().await;
    swap_after_resolution(&fixture.root, &fixture.outside);
    fixture
        .backend
        .put_blob(
            "dir/new",
            StorageByteStream::from_bytes(Bytes::from_static(b"written")),
            BlobPutOptions::default(),
        )
        .await
        .expect("the write completes in the directory it resolved");
    outside_untouched(&fixture);
    assert_eq!(
        std::fs::read(fixture.root.join("moved/new")).expect("written"),
        b"written"
    );
}

#[tokio::test]
async fn a_read_keeps_the_directory_it_resolved() {
    let fixture = fixture().await;
    swap_after_resolution(&fixture.root, &fixture.outside);
    let read = fixture.backend.get_blob("dir/x").await.expect("read");
    assert_eq!(
        collect_storage_stream(read.body).await.expect("body"),
        Bytes::from_static(b"inside"),
        "the read never reaches the outside file"
    );
    // A new operation resolves the link and is refused.
    let again = fixture.backend.get_blob("dir/x").await.map(|_| ());
    assert!(
        matches!(again, Err(crate::StorageError::InvalidStorageKey { .. })),
        "{again:?}"
    );
}

#[tokio::test]
async fn a_delete_keeps_the_directory_it_resolved() {
    let fixture = fixture().await;
    swap_after_resolution(&fixture.root, &fixture.outside);
    fixture.backend.delete_blob("dir/x").await.expect("delete");
    outside_untouched(&fixture);
    assert!(!fixture.root.join("moved/x").exists());
}
