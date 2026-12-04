use bytes::Bytes;
use tempfile::TempDir;

use super::{LocalStorageBackend, listing_log};
use crate::{BlobPutOptions, BlobStore, StorageByteStream};

const LIMIT: usize = 10;
/// Deepest directory nesting in the fixture, root included.
const DEPTH: usize = 3;

async fn put(backend: &LocalStorageBackend, key: &str) {
    backend
        .put_blob(
            key,
            StorageByteStream::from_bytes(Bytes::from_static(b"x")),
            BlobPutOptions::default(),
        )
        .await
        .expect("put");
}

/// Pages through the whole store, checking each page's work.
async fn page_through(backend: &LocalStorageBackend, root: &std::path::Path) -> Vec<String> {
    listing_log::take(root);
    let mut keys = Vec::new();
    let mut continuation = None;
    let mut pages = 0;
    loop {
        let page = backend
            .list_blobs_page("", continuation, LIMIT)
            .await
            .expect("page");
        assert!(page.keys.len() <= LIMIT);
        keys.extend(page.keys);
        pages += 1;
        assert!(pages < 1_000, "the listing makes progress");
        continuation = page.next_continuation;
        let work = listing_log::take(root);
        assert_eq!(work.len(), 1, "one recorded walk per page");
        let work = work[0];
        // Reads are bounded by the page, not by the size of the tree:
        // the resume path, and at most twice the page size plus a fixed
        // allowance of directories that hold no keys.
        assert!(
            work.directory_reads <= 2 * LIMIT + 64 + DEPTH,
            "page {pages} read {} directories",
            work.directory_reads
        );
        // Memory is bounded by the page size and depth, not by the size
        // of any directory.
        assert!(
            work.peak_retained <= DEPTH * (LIMIT + 1).max(32),
            "page {pages} held {} entries",
            work.peak_retained
        );
        if continuation.is_none() {
            break;
        }
    }
    keys
}

#[tokio::test]
async fn each_listing_page_does_bounded_work() {
    let temp = TempDir::new().expect("temp dir");
    let root = temp.path().to_path_buf();
    let backend = LocalStorageBackend::new(&root);
    let mut expected = Vec::new();
    // Many directories that hold no keys, before any key.
    for index in 0..200 {
        std::fs::create_dir_all(root.join(format!("a-empty/e{index:03}"))).expect("dir");
    }
    // A large flat directory.
    for index in 0..300 {
        let key = format!("b-flat/f{index:03}");
        put(&backend, &key).await;
        expected.push(key);
    }
    // A sharded tree.
    for shard in 0..20 {
        for index in 0..10 {
            let key = format!("c-tree/d{shard:02}/k{index:02}");
            put(&backend, &key).await;
            expected.push(key);
        }
    }
    expected.sort();

    let keys = page_through(&backend, &root).await;
    assert_eq!(keys, expected, "every key once, in byte order");
}

/// A resumed page reads only the directories on the path to its
/// position, never the subtrees earlier pages covered.
#[tokio::test]
async fn resumed_pages_read_only_the_path_to_their_position() {
    let temp = TempDir::new().expect("temp dir");
    let root = temp.path().to_path_buf();
    let backend = LocalStorageBackend::new(&root);
    for shard in 0..50 {
        for index in 0..LIMIT {
            put(&backend, &format!("tree/d{shard:02}/k{index:02}")).await;
        }
    }
    listing_log::take(&root);
    let mut continuation = None;
    let mut pages = 0;
    loop {
        let page = backend
            .list_blobs_page("tree/", continuation, LIMIT)
            .await
            .expect("page");
        pages += 1;
        assert_eq!(page.keys.len(), LIMIT);
        let work = listing_log::take(&root)[0];
        // The prefix directory, the shard holding the position, the
        // shard the page lists, and the next one for the look-ahead.
        assert!(
            work.directory_reads <= 4,
            "page {pages} read {} directories",
            work.directory_reads
        );
        assert!(work.entries_read <= 50 + 3 * LIMIT, "{work:?}");
        continuation = page.next_continuation;
        if continuation.is_none() {
            break;
        }
    }
    assert_eq!(pages, 50);
}
