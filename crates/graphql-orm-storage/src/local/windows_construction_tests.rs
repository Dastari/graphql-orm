use super::LocalStorageBackend;
use crate::BlobStore;

/// `LocalStorageBackend::new` does not exist on Windows; the trusted-root
/// constructor is the only one and touches nothing.
#[test]
fn trusted_construction_does_not_touch_the_root() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("not-created");
    let _trusted = LocalStorageBackend::new_trusted_windows_root(&root);
    assert!(!root.exists());
}

#[tokio::test]
async fn local_blob_listing_skips_windows_aliases() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap();
    let alias = root.join("file.");
    let alias_dir = root.join("directory.");
    std::fs::create_dir(&alias_dir).unwrap();
    std::fs::write(alias_dir.join("unaddressable"), b"fixture").unwrap();
    std::fs::write(&alias, b"fixture").unwrap();
    std::fs::write(root.join("file"), b"fixture").unwrap();
    let backend = LocalStorageBackend::new_trusted_windows_root(&root);
    let keys = backend.list_blobs("").await.unwrap();
    std::fs::remove_file(alias).unwrap();
    std::fs::remove_file(alias_dir.join("unaddressable")).unwrap();
    std::fs::remove_dir(alias_dir).unwrap();
    assert_eq!(keys, ["file"]);
}
