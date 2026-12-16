use sha2::{Digest, Sha256};

use super::*;

fn not_found() -> StorageError {
    remote_error(
        StorageProviderErrorKind::RemotePathNotFound,
        "list",
        "Object Name Not Found",
        false,
    )
}

#[test]
fn listing_skips_only_a_missing_configured_root() {
    listing_open_failure("", false, not_found()).expect("missing root lists as empty");
    listing_open_failure("root", false, not_found()).expect("missing root lists as empty");
    listing_not_directory("root", false).expect("root file lists as empty");
}

#[test]
fn listing_fails_closed_for_a_missing_enumerated_directory() {
    let error = listing_open_failure("snapshots/1234", true, not_found())
        .expect_err("an enumerated directory must not be skipped");
    assert_eq!(
        provider_error_kind(&error),
        Some(StorageProviderErrorKind::Protocol)
    );
    assert!(!error.is_retryable());
    assert!(!is_not_found(&error), "must not read as an absent key");
    assert!(error.to_string().contains("listing is incomplete"));

    let error = listing_not_directory("snapshots/1234", true)
        .expect_err("an enumerated directory must open as a directory");
    assert!(error.to_string().contains("listing is incomplete"));
}

#[test]
fn listing_propagates_other_open_failures() {
    for discovered in [false, true] {
        let error = listing_open_failure(
            "objects",
            discovered,
            remote_error(
                StorageProviderErrorKind::PermissionDenied,
                "list",
                "Access Denied",
                false,
            ),
        )
        .expect_err("permission failures are not skipped");
        assert_eq!(
            provider_error_kind(&error),
            Some(StorageProviderErrorKind::PermissionDenied)
        );
    }
}

#[test]
fn rejected_unverified_responses_are_security_failures() {
    let error = map_smb_error(
        "head",
        smb::Error::UnverifiedMessage("not signed".to_string()),
    );
    assert_eq!(
        provider_error_kind(&error),
        Some(StorageProviderErrorKind::SecurityNegotiation)
    );
    assert!(!error.is_retryable());
    assert!(!is_not_found(&error));

    // Other unexpected messages stay protocol failures.
    let error = map_smb_error(
        "head",
        smb::Error::InvalidMessage("Expected server-to-redir message".to_string()),
    );
    assert_eq!(
        provider_error_kind(&error),
        Some(StorageProviderErrorKind::Protocol)
    );
}

#[derive(Default)]
struct RecordingWriter {
    bytes: std::sync::Mutex<Vec<u8>>,
    offsets: std::sync::Mutex<Vec<u64>>,
    request_lengths: std::sync::Mutex<Vec<usize>>,
    partial_limit: Option<usize>,
    zero_on_request: Option<u64>,
    requests: AtomicU64,
}

#[async_trait]
impl SmbBlockWriter for RecordingWriter {
    async fn write_block(&self, bytes: Arc<[u8]>, offset: u64) -> Result<usize, StorageError> {
        let request = self.requests.fetch_add(1, Ordering::Relaxed);
        self.offsets.lock().expect("offset lock").push(offset);
        self.request_lengths
            .lock()
            .expect("request length lock")
            .push(bytes.len());
        if self.zero_on_request == Some(request) {
            return Ok(0);
        }
        let count = self.partial_limit.unwrap_or(bytes.len()).min(bytes.len());
        let start = usize::try_from(offset).expect("offset fits usize");
        let end = start + count;
        let mut data = self.bytes.lock().expect("bytes lock");
        if data.len() < end {
            data.resize(end, 0);
        }
        data[start..end].copy_from_slice(&bytes[..count]);
        Ok(count)
    }
}

async fn write_test_stream(
    writer: &RecordingWriter,
    stream: StorageByteStream,
    request_limit: usize,
) -> Result<BlobWriteOutcome, StorageError> {
    let cancelled_in_flight = AtomicBool::new(false);
    write_stream_to_writer(
        writer,
        stream,
        request_limit,
        write::WRITE_PIPELINE_DEPTH,
        &SmbDiagnosticCounters::default(),
        None,
        &cancelled_in_flight,
    )
    .await
    .map_err(|failure| failure.error)
}

async fn simulate_cached_directory(cache: &DirectoryCache, path: &str, remote_creates: &AtomicU64) {
    if cache.contains(path).await {
        return;
    }
    let (gate, _) = cache.gate(path).await;
    let _permit = gate.acquire_owned().await.expect("directory gate");
    if cache.contains(path).await {
        return;
    }
    remote_creates.fetch_add(1, Ordering::Relaxed);
    tokio::task::yield_now().await;
    cache.insert(path.to_string()).await;
}

fn config() -> SmbStorageConfig {
    SmbStorageConfig::new(
        "files.example.test",
        "backups",
        "backup-user",
        SecretString::from("correct horse battery staple"),
    )
}

#[test]
fn configuration_defaults_are_secure() {
    let config = config();
    assert_eq!(config.port, 445);
    assert_eq!(config.min_dialect, SmbDialect::Smb3_1_1);
    assert_eq!(
        client_config(&config, None).connection.min_dialect,
        Some(Dialect::Smb0311)
    );
    assert!(config.require_signing);
    assert!(!config.require_encryption);
    assert!(config.validate().is_ok());
}

#[test]
fn listing_limits_and_server_pin_defaults_and_validation() {
    let defaults = config();
    assert_eq!(defaults.max_listing_depth, DEFAULT_MAX_LISTING_DEPTH);
    assert_eq!(defaults.max_listing_entries, DEFAULT_MAX_LISTING_ENTRIES);
    assert_eq!(defaults.listing_timeout, DEFAULT_LISTING_TIMEOUT);
    assert_eq!(defaults.max_listing_bytes, DEFAULT_MAX_LISTING_BYTES);
    assert_eq!(defaults.expected_server_guid, None);
    for update in [
        (|config: &mut SmbStorageConfig| config.max_listing_depth = 0) as fn(&mut SmbStorageConfig),
        |config| config.max_listing_entries = 0,
        |config| config.listing_timeout = Duration::ZERO,
        |config| config.max_listing_bytes = 0,
        |config| config.expected_server_guid = Some(Uuid::nil()),
    ] {
        let mut config = config();
        update(&mut config);
        assert!(config.validate().is_err(), "{config:?}");
    }
}

/// A scripted directory tree for [`walk_listing`]. It records each entry
/// in the budget as the SMB source does.
struct FakeListing<F> {
    entries: F,
    delay: Duration,
    directories_listed: AtomicU64,
    paths_listed: std::sync::Mutex<Vec<String>>,
}

impl<F: Fn(&str) -> Vec<(String, bool)>> FakeListing<F> {
    fn new(entries: F) -> Self {
        Self {
            entries,
            delay: Duration::ZERO,
            directories_listed: AtomicU64::new(0),
            paths_listed: std::sync::Mutex::new(Vec::new()),
        }
    }

    fn paths_listed(&self) -> Vec<String> {
        let mut paths = self.paths_listed.lock().expect("paths").clone();
        paths.sort();
        paths
    }
}

#[async_trait]
impl<F: Fn(&str) -> Vec<(String, bool)> + Send + Sync> ListingSource for FakeListing<F> {
    async fn list_directory(
        &self,
        path: &str,
        _discovered: bool,
        budget: &mut ListingBudget,
    ) -> Result<Option<Vec<ListedEntry>>, StorageError> {
        self.directories_listed.fetch_add(1, Ordering::SeqCst);
        self.paths_listed
            .lock()
            .expect("paths")
            .push(path.to_string());
        if !self.delay.is_zero() {
            tokio::time::sleep(self.delay).await;
        }
        let mut listed = Vec::new();
        for (name, directory) in (self.entries)(path) {
            budget.record_entry(&name)?;
            listed.push(ListedEntry {
                name,
                directory,
                last_write: None,
                size: 0,
            });
        }
        Ok(Some(listed))
    }
}

fn limits(max_depth: usize, max_entries: usize, timeout: Duration) -> ListingLimits {
    ListingLimits {
        max_depth,
        max_entries,
        max_bytes: usize::MAX,
        timeout,
    }
}

/// Lists as `collect_keys` does, within one deadline.
async fn bounded_listing<S: ListingSource>(
    source: &S,
    root: String,
    limits: ListingLimits,
) -> Result<Vec<String>, StorageError> {
    within_listing_deadline(limits.timeout, walk_listing(source, root, "", limits)).await
}

fn assert_partial_listing_refused(error: &StorageError, reason: &str) {
    match error {
        StorageError::RemoteProvider {
            operation,
            message,
            retryable,
            ..
        } => {
            assert_eq!(operation, "list");
            assert!(!retryable, "a listing limit must not be retried: {message}");
            assert!(message.contains(reason), "{message}");
            assert!(message.contains("refusing to return a partial listing"));
        }
        other => panic!("unexpected error: {other:?}"),
    }
}

#[tokio::test]
async fn self_nesting_directory_listing_terminates_at_the_depth_limit() {
    // Every directory contains itself, as a server-side loop would.
    let source = FakeListing::new(|_| vec![("loop".to_string(), true)]);
    let error = bounded_listing(
        &source,
        "root".to_string(),
        limits(16, usize::MAX, Duration::from_secs(30)),
    )
    .await
    .expect_err("a self-nesting listing must fail");
    assert_partial_listing_refused(&error, "maximum directory depth of 16");
    assert_eq!(source.directories_listed.load(Ordering::SeqCst), 17);
}

#[tokio::test]
async fn listing_entry_limit_bounds_a_flooding_directory() {
    let source = FakeListing::new(|path| {
        if path.is_empty() {
            (0..10)
                .map(|index| (format!("directory-{index}"), true))
                .collect()
        } else {
            (0..1_000)
                .map(|index| (format!("file-{index}"), false))
                .collect()
        }
    });
    let error = bounded_listing(
        &source,
        String::new(),
        limits(64, 2_500, Duration::from_secs(30)),
    )
    .await
    .expect_err("an oversized listing must fail");
    assert_partial_listing_refused(&error, "more than 2500 entries");
    assert_eq!(source.directories_listed.load(Ordering::SeqCst), 4);
}

#[tokio::test(start_paused = true)]
async fn listing_deadline_bounds_a_slow_endless_listing() {
    let mut source = FakeListing::new(|_| vec![("loop".to_string(), true)]);
    source.delay = Duration::from_millis(5);
    let started = tokio::time::Instant::now();
    let error = bounded_listing(
        &source,
        String::new(),
        limits(usize::MAX, usize::MAX, Duration::from_millis(100)),
    )
    .await
    .expect_err("a listing that cannot finish must time out");
    assert!(started.elapsed() < Duration::from_secs(5));
    assert_partial_listing_refused(&error, "did not complete within");
    assert!(matches!(
        error,
        StorageError::RemoteProvider {
            kind: StorageProviderErrorKind::Timeout,
            ..
        }
    ));
}

#[tokio::test]
async fn listing_byte_budget_bounds_long_nested_names() {
    // Deeply nested long names, then many short names in the deepest
    // directory: every key repeats the long parent path. The names alone
    // fit the budget; the repeated parent path does not.
    const DEPTH: usize = 8;
    const FILES: usize = 2_000;
    let source = FakeListing::new(|path| {
        let depth = path.split('/').filter(|part| !part.is_empty()).count();
        if depth < DEPTH {
            vec![("n".repeat(200), true)]
        } else {
            (0..FILES)
                .map(|index| (format!("{index}"), false))
                .collect()
        }
    });
    let names: usize = DEPTH * (200 + LISTED_PATH_OVERHEAD)
        + (0..FILES)
            .map(|index| format!("{index}").len() + LISTED_PATH_OVERHEAD)
            .sum::<usize>();
    let parent_path = DEPTH * 201;
    let budget = 1024 * 1024;
    assert!(names < budget / 4, "the names alone must fit the budget");
    assert!(names + FILES * parent_path > budget);

    let mut limits = limits(64, usize::MAX, Duration::from_secs(30));
    limits.max_bytes = budget;
    let error = bounded_listing(&source, String::new(), limits)
        .await
        .expect_err("a listing larger than its byte budget must fail");
    assert_partial_listing_refused(&error, "more than 1048576 bytes of names");

    // The same tree with short directory names fits.
    let short = FakeListing::new(|path| {
        let depth = path.split('/').filter(|part| !part.is_empty()).count();
        if depth < DEPTH {
            vec![("d".to_string(), true)]
        } else {
            (0..FILES)
                .map(|index| (format!("{index}"), false))
                .collect()
        }
    });
    let files = bounded_listing(&short, String::new(), limits)
        .await
        .expect("the short-named tree fits");
    assert_eq!(files.len(), FILES);
}

#[tokio::test]
async fn listing_rejects_a_name_longer_than_a_component() {
    // 255 UTF-16 code units is the MS-FSCC limit; a supplementary-plane
    // character is two units.
    let source = FakeListing::new(|_| vec![("\u{1F600}".repeat(128), false)]);
    let error = bounded_listing(
        &source,
        String::new(),
        limits(64, 10, Duration::from_secs(30)),
    )
    .await
    .expect_err("an over-long name must fail the listing");
    assert_partial_listing_refused(&error, "longer than 255 UTF-16 code units");

    let source = FakeListing::new(|_| vec![("n".repeat(255), false)]);
    let files = bounded_listing(
        &source,
        String::new(),
        limits(64, 10, Duration::from_secs(30)),
    )
    .await
    .expect("a name at the limit is listed");
    assert_eq!(files.len(), 1);
}

#[tokio::test]
async fn listing_rejects_a_key_longer_than_the_maximum() {
    let source = FakeListing::new(|_| vec![("n".repeat(250), true)]);
    let error = bounded_listing(
        &source,
        String::new(),
        limits(64, usize::MAX, Duration::from_secs(30)),
    )
    .await
    .expect_err("an over-long path must fail the listing");
    assert_partial_listing_refused(&error, "path longer than 4096 bytes");
}

#[tokio::test]
async fn listing_keys_are_relative_to_the_root_prefix() {
    let source = FakeListing::new(|path| match path {
        "repositories/nightly" => vec![("a".to_string(), true), ("top.bin".to_string(), false)],
        "repositories/nightly/a" => vec![("one.bin".to_string(), false)],
        other => panic!("unexpected directory {other}"),
    });
    let mut files = bounded_listing(
        &source,
        "repositories/nightly".to_string(),
        limits(8, 100, Duration::from_secs(30)),
    )
    .await
    .expect("listing");
    files.sort();
    assert_eq!(files, ["a/one.bin", "top.bin"]);
}

#[tokio::test(start_paused = true)]
async fn one_deadline_covers_the_listing_retry() {
    let attempts = AtomicU64::new(0);
    let started = tokio::time::Instant::now();
    let result: Result<(), StorageError> = within_listing_deadline(
        Duration::from_millis(150),
        retry_listing_once(|| async {
            attempts.fetch_add(1, Ordering::SeqCst);
            tokio::time::sleep(Duration::from_millis(100)).await;
            Err(remote_error(
                StorageProviderErrorKind::ConnectionLost,
                "list",
                "connection lost",
                true,
            ))
        }),
    )
    .await;
    // Per-attempt deadlines would allow 2 x 100 ms and return the
    // connection error; one deadline stops the retry at 150 ms.
    assert!(started.elapsed() < Duration::from_millis(195));
    assert_eq!(attempts.load(Ordering::SeqCst), 2);
    let error = result.expect_err("the listing must time out");
    assert_partial_listing_refused(&error, "did not complete within");
}

#[tokio::test]
async fn listing_retries_once_after_a_retryable_failure() {
    let attempts = AtomicU64::new(0);
    let result = retry_listing_once(|| async {
        if attempts.fetch_add(1, Ordering::SeqCst) == 0 {
            Err(remote_error(
                StorageProviderErrorKind::ConnectionLost,
                "list",
                "connection lost",
                true,
            ))
        } else {
            Ok(7)
        }
    })
    .await;
    assert_eq!(result.expect("second attempt"), 7);
    let attempts = AtomicU64::new(0);
    let result: Result<(), StorageError> = retry_listing_once(|| async {
        attempts.fetch_add(1, Ordering::SeqCst);
        Err(listing_limit_exceeded("limit".to_string()))
    })
    .await;
    assert!(result.is_err());
    assert_eq!(attempts.load(Ordering::SeqCst), 1);
}

fn keys(range: std::ops::Range<usize>) -> Vec<String> {
    range.map(|index| format!("k{index:06}")).collect()
}

async fn listing_page(
    source: &impl ListingSource,
    prefix: &str,
    continuation: Option<&str>,
    limit: usize,
    max_entries: usize,
) -> Result<BlobListPage, StorageError> {
    let position = continuation
        .map(ListingContinuation::parse)
        .transpose()?
        .unwrap_or_default();
    let pages = position.next_page()?;
    let keys = walk_listing_page(
        source,
        "root",
        prefix,
        &position.after,
        limit,
        limits(8, max_entries, Duration::from_secs(30)),
    )
    .await?;
    finish_listing_page(&position, pages, keys, limit, max_entries)
}

#[tokio::test]
async fn paging_resumes_with_a_fresh_walker_and_skips_covered_subtrees() {
    fn entries(path: &str) -> Vec<(String, bool)> {
        match path {
            "root" => vec![("b", true), ("a", true), ("a-b", false), ("b.c", false)],
            "root/a" => vec![("2", false), ("1", false)],
            "root/b" => vec![("2", false), ("1", false)],
            _ => panic!("unexpected path {path}"),
        }
        .into_iter()
        .map(|(name, dir)| (name.to_string(), dir))
        .collect()
    }

    let limits = limits(8, 100, Duration::from_secs(1));
    let first = FakeListing::new(entries);
    let keys = walk_listing_page(&first, "root", "", "", 3, limits)
        .await
        .unwrap();
    let page = finish_listing_page(&ListingContinuation::default(), 1, keys, 3, 100).unwrap();
    assert_eq!(page.keys, ["a-b", "a/1", "a/2"]);
    assert_eq!(first.paths_listed(), ["root", "root/a"]);

    // Remove the cursor key and insert names on both sides of it.
    let changed_entries = |path: &str| match path {
        "root" => vec![
            ("b".into(), true),
            ("a".into(), true),
            ("b-a".into(), false),
        ],
        "root/a" => vec![("0".into(), false), ("1".into(), false)],
        "root/b" => vec![("2".into(), false)],
        _ => panic!("unexpected path {path}"),
    };
    let resumed = FakeListing::new(changed_entries);
    let token = ListingContinuation::parse(&page.next_continuation.unwrap()).unwrap();
    // An ancestor containing the cursor is read again, but once the cursor
    // moves past a subtree subsequent pages need not open that subtree.
    let keys = walk_listing_page(&resumed, "root", "", &token.after, 1, limits)
        .await
        .unwrap();
    let page = finish_listing_page(&token, 2, keys, 1, 100).unwrap();
    assert_eq!(page.keys, ["b-a"]);

    let resumed = FakeListing::new(changed_entries);
    let token = ListingContinuation::parse(&page.next_continuation.unwrap()).unwrap();
    let keys = walk_listing_page(&resumed, "root", "", &token.after, 10, limits)
        .await
        .unwrap();
    assert_eq!(keys, ["b/2"]);
    assert_eq!(resumed.paths_listed(), ["root", "root/b"]);
}

fn flat_listing(range: std::ops::Range<usize>) -> impl ListingSource {
    FakeListing::new(move |_| {
        keys(range.clone())
            .into_iter()
            .map(|key| (key, false))
            .collect()
    })
}

#[tokio::test]
async fn paged_listing_returns_every_key_once() {
    let all = keys(0..10);
    let mut collected = Vec::new();
    let mut continuation = None;
    loop {
        let page = listing_page(&flat_listing(0..10), "", continuation.as_deref(), 3, 100)
            .await
            .expect("page");
        collected.extend(page.keys);
        continuation = page.next_continuation;
        if continuation.is_none() {
            break;
        }
    }
    assert_eq!(collected, all);
    let prefixed = listing_page(&FakeListing::new(prefix_tree), "b", None, 10, 100)
        .await
        .expect("prefix");
    assert_eq!(prefixed.keys, ["b/five.bin"]);
    assert!(
        listing_page(&flat_listing(0..10), "", Some("k000003"), 3, 100)
            .await
            .is_err()
    );
}

#[tokio::test]
async fn paged_listing_ends_when_names_keep_appearing() {
    // Every walk returns more names than a page after the token, as a
    // server adding names between pages would.
    let mut continuation: Option<String> = None;
    let mut walks = 0_usize;
    let error = loop {
        walks += 1;
        assert!(walks <= 100, "the paged listing never ended");
        let start = walks * 1_000;
        match listing_page(
            &flat_listing(start..start + 1_001),
            "",
            continuation.as_deref(),
            1_000,
            20_000,
        )
        .await
        {
            Ok(page) => continuation = page.next_continuation,
            Err(error) => break error,
        }
        assert!(continuation.is_some());
    };
    assert_partial_listing_refused(&error, "paged listing returned more than 20000 keys");
    assert_eq!(walks, 21);

    // A small page limit is bounded by the page cap.
    let mut continuation: Option<String> = None;
    let mut walks = 0_u64;
    let error = loop {
        walks += 1;
        match listing_page(
            &flat_listing(0..1_025),
            "",
            continuation.as_deref(),
            1,
            1_000_000,
        )
        .await
        {
            Ok(page) => continuation = page.next_continuation,
            Err(error) => break error,
        }
    };
    assert_partial_listing_refused(&error, "exceeded 1024 pages");
    assert_eq!(walks, MAX_LISTING_PAGES + 1);
}

#[tokio::test]
async fn paged_listing_total_is_bounded_by_the_entry_limit() {
    let mut continuation: Option<String> = None;
    for start in [0, 10] {
        let page = listing_page(
            &flat_listing(start..start + 11),
            "",
            continuation.as_deref(),
            10,
            25,
        )
        .await
        .expect("page within the total entry limit");
        continuation = page.next_continuation;
    }
    let error = listing_page(&flat_listing(20..31), "", continuation.as_deref(), 10, 25)
        .await
        .expect_err("third page exceeds the total entry limit");
    assert_partial_listing_refused(&error, "returned more than 25 keys");
}

#[test]
fn an_exhausted_or_foreign_token_is_refused_without_listing() {
    // `list_blobs_page` checks this before it lists the tree.
    let last = ListingContinuation {
        pages: MAX_LISTING_PAGES,
        returned: 1,
        after: "k".to_string(),
    };
    let error = ListingContinuation::parse(&last.encode())
        .and_then(|position| position.next_page())
        .expect_err("the chain is exhausted");
    assert_partial_listing_refused(&error, "exceeded 1024 pages");
    assert!(matches!(
        ListingContinuation::parse("plain-key"),
        Err(StorageError::PreconditionFailed { .. })
    ));
}

#[test]
fn continuation_tokens_round_trip_keys_with_separators() {
    let position = ListingContinuation {
        pages: 3,
        returned: 42,
        after: "a:b/c".to_string(),
    };
    assert_eq!(
        ListingContinuation::parse(&position.encode()).unwrap(),
        position
    );
    assert!(ListingContinuation::parse("a:b/c").is_err());
    assert!(ListingContinuation::parse("smb1:x:1:a").is_err());
}

#[tokio::test]
async fn listing_within_limits_returns_every_file() {
    let source = FakeListing::new(|path| match path {
        "" => vec![("a".to_string(), true), ("top.bin".to_string(), false)],
        "a" => vec![("b".to_string(), true), ("one.bin".to_string(), false)],
        "a/b" => vec![("two.bin".to_string(), false)],
        other => panic!("unexpected directory {other}"),
    });
    // Exactly at the limits: depth 2 and 5 entries.
    let mut files = bounded_listing(
        &source,
        String::new(),
        limits(2, 5, Duration::from_secs(30)),
    )
    .await
    .expect("listing within limits");
    files.sort();
    assert_eq!(files, ["a/b/two.bin", "a/one.bin", "top.bin"]);
}

/// A tree with siblings that share and do not share a prefix.
fn prefix_tree(path: &str) -> Vec<(String, bool)> {
    let entries: &[(&str, bool)] = match path {
        "root" => &[("a", true), ("ab", true), ("b", true), ("a.bin", false)],
        "root/a" => &[("x", true), ("y", true), ("one.bin", false)],
        "root/a/x" => &[("two.bin", false)],
        "root/a/y" => &[("three.bin", false)],
        "root/ab" => &[("four.bin", false)],
        "root/b" => &[("five.bin", false)],
        other => panic!("unexpected directory {other}"),
    };
    entries
        .iter()
        .map(|(name, directory)| ((*name).to_string(), *directory))
        .collect()
}

#[tokio::test]
async fn a_prefixed_listing_enters_only_directories_that_can_hold_the_prefix() {
    let limits = limits(8, 64, Duration::from_secs(30));
    for (prefix, directories, keys) in [
        (
            "a/x",
            &["root", "root/a", "root/a/x"][..],
            &["a/x/two.bin"][..],
        ),
        (
            "a/",
            &["root", "root/a", "root/a/x", "root/a/y"][..],
            &["a/one.bin", "a/x/two.bin", "a/y/three.bin"][..],
        ),
        (
            "a",
            &["root", "root/a", "root/a/x", "root/a/y", "root/ab"][..],
            &[
                "a.bin",
                "a/one.bin",
                "a/x/two.bin",
                "a/y/three.bin",
                "ab/four.bin",
            ][..],
        ),
        ("c", &["root"][..], &[][..]),
        (
            "",
            &[
                "root", "root/a", "root/a/x", "root/a/y", "root/ab", "root/b",
            ][..],
            &[
                "a.bin",
                "a/one.bin",
                "a/x/two.bin",
                "a/y/three.bin",
                "ab/four.bin",
                "b/five.bin",
            ][..],
        ),
    ] {
        let source = FakeListing::new(prefix_tree);
        let mut files = within_listing_deadline(
            limits.timeout,
            walk_listing(&source, "root".to_string(), prefix, limits),
        )
        .await
        .expect("prefixed listing");
        files.sort();
        assert_eq!(files, keys, "keys for prefix {prefix:?}");
        assert_eq!(
            source.paths_listed(),
            directories,
            "directories listed for prefix {prefix:?}"
        );
    }
}

#[test]
fn unsigned_sessions_are_refused_by_configuration() {
    // The client signs every authenticated session; unsigned is not an option.
    let mut config = config();
    config.require_signing = false;
    let error = config
        .validate()
        .expect_err("require_signing = false must be refused");
    assert!(!error.is_retryable());
    assert!(error.to_string().contains("signing"), "{error}");
}

#[tokio::test]
async fn probe_read_is_bounded_whatever_size_the_server_declares() {
    let pulled = Arc::new(AtomicU64::new(0));
    let counter = Arc::clone(&pulled);
    // An endless body that claims to be as large as possible.
    let body = stream::repeat_with(move || {
        counter.fetch_add(1, Ordering::SeqCst);
        Ok(Bytes::from_static(&[0x5a; 10]))
    });
    let stream = StorageByteStream::with_size_hint(Box::pin(body), u64::MAX);
    let error = collect_bounded(stream, 16)
        .await
        .expect_err("a body larger than the probe must be rejected");
    assert!(matches!(
        error,
        StorageError::RemoteProvider {
            kind: StorageProviderErrorKind::Protocol,
            retryable: false,
            ..
        }
    ));
    assert_eq!(pulled.load(Ordering::SeqCst), 2);

    let exact = StorageByteStream::with_size_hint(
        Box::pin(stream::iter([
            Ok(Bytes::from_static(&[1; 10])),
            Ok(Bytes::from_static(&[2; 6])),
        ])),
        u64::MAX,
    );
    assert_eq!(collect_bounded(exact, 16).await.expect("exact").len(), 16);
}

#[test]
fn server_guid_conversion_round_trips_in_standard_form() {
    let uuid = Uuid::parse_str("00112233-4455-6677-8899-aabbccddeeff").unwrap();
    let guid = guid_from_uuid(uuid);
    // The wire form stores the first three fields little-endian.
    assert_eq!(
        <[u8; 16]>::from(guid),
        [
            0x33, 0x22, 0x11, 0x00, 0x55, 0x44, 0x77, 0x66, 0x88, 0x99, 0xaa, 0xbb, 0xcc, 0xdd,
            0xee, 0xff
        ]
    );
    assert_eq!(uuid_from_guid(guid), uuid);
}

#[test]
fn client_configuration_pins_the_server_and_disables_dfs_and_notifications() {
    let guid = Uuid::parse_str("00112233-4455-6677-8899-aabbccddeeff").unwrap();
    let client = client_config(&config(), Some(guid));
    assert!(!client.dfs, "DFS referrals must not redirect the client");
    assert!(client.connection.disable_notifications);
    assert!(!client.connection.allow_unsigned_guest_access);
    assert!(client.connection.smb2_only_negotiate);
    assert_eq!(
        client.connection.expected_server_guid,
        Some(guid_from_uuid(guid))
    );
    assert_eq!(
        client_config(&config(), None)
            .connection
            .expected_server_guid,
        None
    );
}

#[test]
fn changed_server_identity_is_a_non_retryable_security_failure() {
    let error = map_smb_error("connect", smb::Error::ServerGuidMismatch);
    assert!(!error.is_retryable());
    assert_eq!(
        provider_error_kind(&error),
        Some(StorageProviderErrorKind::SecurityNegotiation)
    );
}

#[test]
fn a_failed_transport_is_reported_as_a_lost_connection() {
    // The worker closes a connection whose transport failed; later requests
    // fail with ConnectionStopped and trigger a bounded reconnect.
    let error = map_smb_error("read", smb::Error::ConnectionStopped);
    assert!(error.is_retryable());
    assert_eq!(
        provider_error_kind(&error),
        Some(StorageProviderErrorKind::ConnectionLost)
    );
}

#[test]
fn configuration_rejects_paths_and_unsafe_prefixes() {
    for server in [r"\\server\share", "smb://server/share", "/mnt/share"] {
        let mut config = config();
        config.server = server.to_string();
        assert!(config.validate().is_err(), "accepted {server}");
    }
    for prefix in [
        "backups/../escape",
        ".graphql-orm-storage",
        ".Graphql-Orm-Storage/backups",
    ] {
        let mut config = config();
        config.root_prefix = Some(prefix.to_string());
        assert!(config.validate().is_err(), "accepted {prefix}");
    }
}

#[test]
fn debug_never_exposes_password() {
    let rendered = format!("{:?}", config());
    assert!(rendered.contains("[REDACTED]"));
    assert!(!rendered.contains("correct horse battery staple"));
}

#[test]
fn root_prefix_mapping_is_provider_relative() {
    assert_eq!(
        map_key(Some("repositories/nightly"), "objects/data").expect("map"),
        "repositories/nightly/objects/data"
    );
    assert_eq!(map_key(None, "objects/data").expect("map"), "objects/data");
}

/// A key of exactly `bytes` bytes made of valid components.
fn key_of(bytes: usize) -> String {
    let mut key = String::new();
    let mut remaining = bytes;
    loop {
        let mut take = remaining.min(MAX_NAME_UTF16_UNITS);
        // Leave room for at least "/k" after a separator.
        if remaining - take == 1 {
            take -= 1;
        }
        key.push_str(&"k".repeat(take));
        remaining -= take;
        if remaining == 0 {
            break;
        }
        key.push('/');
        remaining -= 1;
    }
    assert_eq!(key.len(), bytes);
    key
}

#[test]
fn keys_longer_than_a_listable_key_are_never_written() {
    let longest = key_of(MAX_KEY_BYTES);
    assert!(check_key(&longest).is_ok());
    assert!(map_key(Some("root"), &longest).is_ok());
    let longer = key_of(MAX_KEY_BYTES + 1);
    assert!(matches!(
        check_key(&longer),
        Err(StorageError::InvalidStorageKey { .. })
    ));
    assert!(map_key(Some("root"), &longer).is_err());
}

#[test]
fn put_accepts_every_key_put_if_not_exists_accepts() {
    // put_blob derives a longer temporary key from the caller's key; a key
    // at the limit must still be accepted, and an error names the caller's
    // key, never the temporary one.
    for bytes in [MAX_KEY_BYTES - 48, MAX_KEY_BYTES - 1, MAX_KEY_BYTES] {
        let key = key_of(bytes);
        let temp = temp_key(&key).expect("put_blob accepts the key");
        assert!(is_temp_key(&temp));
        assert!(temp.len() <= MAX_KEY_BYTES + TEMP_KEY_EXTRA_BYTES);
        map_key(Some("root"), &temp).expect("the temporary key maps");
        check_key(&key).expect("put_blob_if_not_exists accepts the key");
    }
    let too_long = key_of(MAX_KEY_BYTES + 1);
    match temp_key(&too_long) {
        Err(StorageError::InvalidStorageKey { key }) => assert_eq!(key, too_long),
        other => panic!("unexpected result: {other:?}"),
    }
    // A one-byte name produces the longest temporary key.
    let mut short_name = key_of(MAX_KEY_BYTES - 2);
    short_name.push_str("/k");
    let temp = temp_key(&short_name).expect("temporary key");
    assert!(temp.len() <= MAX_KEY_BYTES + TEMP_KEY_EXTRA_BYTES);
    map_key(None, &temp).expect("the longest temporary key maps");
}

#[test]
fn every_valid_component_fits_its_temporary_name() {
    let name = "n".repeat(MAX_NAME_UTF16_UNITS);
    let temp = temp_key(&format!("dir/{name}")).expect("a 255-unit name is accepted");
    let temp_name = temp.rsplit('/').next().unwrap();
    assert!(temp_name.encode_utf16().count() <= MAX_NAME_UTF16_UNITS);
    // A component longer than the server allows is refused up front.
    let too_long = "\u{1F600}".repeat(128);
    assert!(matches!(
        temp_key(&format!("dir/{too_long}")),
        Err(StorageError::InvalidStorageKey { .. })
    ));
    assert!(check_key(&format!("{too_long}/x")).is_err());
}

#[test]
fn interrupted_uploads_at_the_key_limit_do_not_fail_a_listing() {
    let key = key_of(MAX_KEY_BYTES);
    let temp = temp_key(&key).expect("temporary key");
    assert!(temp.len() <= key_byte_limit(&temp));
    assert_eq!(key_byte_limit(&key), MAX_KEY_BYTES);
}

#[test]
fn temporary_names_are_filtered_strictly() {
    let temp = temp_key("nested/blob.bin").expect("safe temp key");
    assert!(is_temp_key(&temp));
    // Temporary files left by earlier versions remain recognised.
    assert!(is_temp_key(&format!(
        "nested/.blob.bin.{}{TEMP_SUFFIX}",
        Uuid::new_v4()
    )));
    assert!(!is_temp_key("nested/report.uploading"));
    assert!(!is_temp_key("nested/blob.not-a-uuid.uploading"));
}

#[test]
fn caller_keys_resembling_temporary_names_are_not_temporary() {
    let uuid = Uuid::new_v4();
    // Without the leading dot, a name is never one this backend wrote.
    for key in [
        format!("report.{uuid}.uploading"),
        format!("nested/report.{uuid}.uploading"),
        format!("nested/{uuid}.uploading"),
        format!("nested/.{}.uploading", uuid.simple()),
        format!(
            "nested/.{}.uploading",
            uuid.hyphenated().to_string().to_uppercase()
        ),
        format!("nested/..{uuid}.uploading"),
        format!("nested/.{uuid}.uploading.bin"),
        format!(".{uuid}.uploading/blob"),
        "nested/.uploading".to_string(),
        "nested/QUARTERLY.UPLOADING".to_string(),
    ] {
        assert!(!is_temp_key(&key), "{key} is a caller's key");
        check_key(&key).unwrap_or_else(|error| panic!("{key} is writable: {error}"));
    }
    // Exactly the generated forms are temporary, and a caller cannot
    // write a key with one.
    for key in [
        format!(".{uuid}.uploading"),
        format!("nested/.{uuid}.uploading"),
        format!("nested/.report.{uuid}.uploading"),
    ] {
        assert!(is_temp_key(&key), "{key} is temporary");
        assert!(matches!(
            check_key(&key),
            Err(StorageError::InvalidStorageKey { .. })
        ));
    }
}

#[test]
fn retry_classification_is_bounded_to_transient_errors() {
    let timeout = remote_error(StorageProviderErrorKind::Timeout, "read", "timed out", true);
    let denied = remote_error(
        StorageProviderErrorKind::PermissionDenied,
        "read",
        "denied",
        false,
    );
    assert!(timeout.is_retryable());
    assert!(!denied.is_retryable());
}

#[test]
fn write_limit_respects_negotiation_cap_and_credit_alignment() {
    assert_eq!(
        write_request_payload_limit(8 * 1024 * 1024).expect("large negotiated limit"),
        CONSERVATIVE_WRITE_REQUEST_CAP
    );
    assert_eq!(
        write_request_payload_limit(100_000).expect("unaligned negotiated limit"),
        SMB2_CREDIT_UNIT
    );
    assert_eq!(
        write_request_payload_limit(4_096).expect("small negotiated limit"),
        4_096
    );
    assert!(write_request_payload_limit(0).is_err());
}

#[test]
fn link_information_never_replaces_and_names_the_key() {
    use binrw::BinWrite;

    let info = link_information("root\\dir\\key.bin").expect("link information");
    let mut written = std::io::Cursor::new(Vec::new());
    info.write_le(&mut written).expect("encode");
    let name: Vec<u8> = "root\\dir\\key.bin"
        .encode_utf16()
        .flat_map(u16::to_le_bytes)
        .collect();
    let mut expected = vec![0_u8; 16];
    expected.extend_from_slice(&u32::try_from(name.len()).unwrap().to_le_bytes());
    expected.extend_from_slice(&name);
    // ReplaceIfExists is FALSE and RootDirectory is zero.
    assert_eq!(written.into_inner(), expected);
}

#[test]
fn only_a_verified_refusal_shows_that_no_link_was_made() {
    assert!(matches!(
        classify_link_error(smb::Error::UnexpectedMessageStatus(
            Status::ObjectNameCollision as u32
        )),
        LinkFailure::Refused(error) if is_collision(&error)
    ));
    assert!(matches!(
        classify_link_error(smb::Error::UnexpectedMessageStatus(
            Status::AccessDenied as u32
        )),
        LinkFailure::Refused(_)
    ));
    // A transient status, a lost connection or an unverifiable response
    // leaves the outcome unknown.
    assert!(matches!(
        classify_link_error(smb::Error::UnexpectedMessageStatus(
            Status::IoTimeout as u32
        )),
        LinkFailure::Unknown(_)
    ));
    assert!(matches!(
        classify_link_error(smb::Error::ConnectionStopped),
        LinkFailure::Unknown(_)
    ));
    assert!(matches!(
        classify_link_error(smb::Error::SignatureVerificationFailed),
        LinkFailure::Unknown(_)
    ));
    // A refusal arrives in either status variant.
    assert!(matches!(
        classify_link_error(smb::Error::ReceivedErrorMessage(
            Status::ObjectNameCollision as u32,
            smb_msg::ErrorResponse { error_data: vec![] },
        )),
        LinkFailure::Refused(error) if is_collision(&error)
    ));
}

/// The client accepts an unsigned `STATUS_PENDING`, so it can be forged:
/// in either variant it proves nothing about the link.
fn pending_link_errors() -> [smb::Error; 2] {
    [
        smb::Error::UnexpectedMessageStatus(Status::Pending as u32),
        smb::Error::ReceivedErrorMessage(
            Status::Pending as u32,
            smb_msg::ErrorResponse { error_data: vec![] },
        ),
    ]
}

#[test]
fn an_unsigned_pending_status_is_an_unknown_link_outcome() {
    for error in pending_link_errors() {
        let variant = format!("{error:?}");
        assert!(
            matches!(classify_link_error(error), LinkFailure::Unknown(_)),
            "{variant}"
        );
    }
}

#[test]
fn a_pending_link_status_keeps_the_temp_file_and_fails_as_single_attempt() {
    for error in pending_link_errors() {
        let variant = format!("{error:?}");
        let decision = decide_publish(Ok((Err(classify_link_error(error)), Ok(()))));
        assert!(!decision.removes_temp(), "{variant}");
        let PublishDecision::Unknown(error) = decision else {
            panic!("{variant}: a pending status must leave the outcome unknown");
        };
        // put_blob_if_not_exists reports it as a single-attempt failure.
        let reported = StorageError::single_attempt(error);
        assert!(!reported.is_retryable(), "{variant}");
        assert!(
            matches!(reported, StorageError::SingleAttemptFailed { .. }),
            "{variant}"
        );
    }
}

#[test]
fn a_lost_publish_response_is_a_single_attempt_failure_that_keeps_the_temp_file() {
    let lost = || {
        remote_error(
            StorageProviderErrorKind::ConnectionLost,
            "link",
            "connection lost",
            true,
        )
    };
    let closed_ok = || Ok(());
    let close_failed = || {
        Err(remote_error(
            StorageProviderErrorKind::Timeout,
            "close",
            "operation timed out",
            true,
        ))
    };
    let collision = || {
        remote_error(
            StorageProviderErrorKind::ConditionalCreateConflict,
            "link",
            "object name collision",
            false,
        )
    };

    // A lost or timed-out link response: unknown, and the temporary file
    // is not touched, whatever the close reports.
    for closed in [closed_ok(), close_failed()] {
        let decision = decide_publish(Ok((Err(LinkFailure::Unknown(lost())), closed)));
        assert!(!decision.removes_temp());
        assert!(matches!(decision, PublishDecision::Unknown(_)));
    }
    // put_blob_if_not_exists reports that as non-retryable.
    let reported = StorageError::single_attempt(lost());
    assert!(!reported.is_retryable());
    assert!(matches!(reported, StorageError::SingleAttemptFailed { .. }));

    // A link the server made stays made when its close fails.
    for closed in [closed_ok(), close_failed()] {
        let decision = decide_publish(Ok((Ok(()), closed)));
        assert!(matches!(decision, PublishDecision::Created));
        assert!(decision.removes_temp());
    }
    // So does a refusal because the key exists.
    for closed in [closed_ok(), close_failed()] {
        let decision = decide_publish(Ok((Err(LinkFailure::Refused(collision())), closed)));
        assert!(matches!(decision, PublishDecision::Taken));
        assert!(decision.removes_temp());
    }
    // Any other refusal, or a temporary file that did not open, published
    // nothing.
    let denied = remote_error(
        StorageProviderErrorKind::PermissionDenied,
        "link",
        "access denied",
        false,
    );
    let decision = decide_publish(Ok((Err(LinkFailure::Refused(denied)), closed_ok())));
    assert!(matches!(decision, PublishDecision::Failed(_)));
    assert!(decision.removes_temp());
    let decision = decide_publish(Err(lost()));
    assert!(matches!(decision, PublishDecision::Failed(ref error) if error.is_retryable()));
    assert!(decision.removes_temp());
}

#[test]
fn temporary_files_are_created_so_a_replayed_create_opens_them() {
    assert_eq!(
        temp_create_args().disposition,
        smb::CreateDisposition::OverwriteIf
    );
}

#[tokio::test]
async fn oversized_single_chunk_is_split_and_verified_exactly() {
    const LENGTH: usize = 12 * 1024 * 1024 + 137;
    let input = Bytes::from(
        (0..LENGTH)
            .map(|index| u8::try_from(index % 251).expect("bounded byte"))
            .collect::<Vec<_>>(),
    );
    let expected_hash = format!("{:x}", Sha256::digest(&input));
    let writer = RecordingWriter::default();

    let outcome = write_test_stream(
        &writer,
        StorageByteStream::from_bytes(input.clone()),
        CONSERVATIVE_WRITE_REQUEST_CAP,
    )
    .await
    .expect("oversized stream");

    assert_eq!(outcome.size_bytes, u64::try_from(LENGTH).expect("length"));
    assert_eq!(outcome.sha256_hex, expected_hash);
    assert_eq!(&*writer.bytes.lock().expect("bytes lock"), input.as_ref());
    assert!(
        writer
            .request_lengths
            .lock()
            .expect("request lengths")
            .iter()
            .all(|length| *length <= CONSERVATIVE_WRITE_REQUEST_CAP)
    );
}

#[tokio::test]
async fn multiple_chunks_and_small_negotiated_limit_preserve_output() {
    let chunks = vec![
        Ok(Bytes::from_static(b"abcde")),
        Ok(Bytes::from_static(b"fghijklmnop")),
        Ok(Bytes::new()),
        Ok(Bytes::from_static(b"qrstuvwxyz")),
    ];
    let expected = b"abcdefghijklmnopqrstuvwxyz";
    let writer = RecordingWriter::default();

    let outcome = write_test_stream(
        &writer,
        StorageByteStream::new(Box::pin(stream::iter(chunks))),
        7,
    )
    .await
    .expect("multi-chunk stream");

    assert_eq!(outcome.size_bytes, 26);
    assert_eq!(
        outcome.sha256_hex,
        format!("{:x}", Sha256::digest(expected))
    );
    assert_eq!(&*writer.bytes.lock().expect("bytes lock"), expected);
    assert!(
        writer
            .request_lengths
            .lock()
            .expect("request lengths")
            .iter()
            .all(|length| *length <= 7)
    );
}

#[tokio::test]
async fn partial_writes_advance_offsets_without_losing_bytes() {
    let input = Bytes::from_static(b"partial write response");
    for pipeline_depth in [1, write::WRITE_PIPELINE_DEPTH] {
        let writer = RecordingWriter {
            partial_limit: Some(3),
            ..RecordingWriter::default()
        };
        let cancelled_in_flight = AtomicBool::new(false);
        let outcome = write_stream_to_writer(
            &writer,
            StorageByteStream::from_bytes(input.clone()),
            8,
            pipeline_depth,
            &SmbDiagnosticCounters::default(),
            None,
            &cancelled_in_flight,
        )
        .await
        .expect("partial writes");
        assert!(!cancelled_in_flight.load(Ordering::Acquire));

        assert_eq!(outcome.size_bytes, input.len() as u64);
        assert_eq!(outcome.sha256_hex, format!("{:x}", Sha256::digest(&input)));
        assert_eq!(&*writer.bytes.lock().expect("bytes lock"), input.as_ref());
        let offsets = writer.offsets.lock().expect("offset lock");
        let request_lengths = writer.request_lengths.lock().expect("request lengths");
        let mut ranges: Vec<(u64, u64)> = offsets
            .iter()
            .zip(request_lengths.iter())
            .map(|(&offset, &length)| (offset, offset + length.min(3) as u64))
            .collect();
        ranges.sort_unstable();
        let mut next_offset = 0;
        for (start, end) in ranges {
            assert_eq!(
                start, next_offset,
                "ranges must be contiguous without gaps or overlap"
            );
            next_offset = end;
        }
        assert_eq!(next_offset, outcome.size_bytes);
    }
}

#[tokio::test]
async fn zero_byte_response_fails_but_empty_stream_succeeds() {
    let zero_writer = RecordingWriter {
        zero_on_request: Some(0),
        ..RecordingWriter::default()
    };
    let error = write_test_stream(
        &zero_writer,
        StorageByteStream::from_bytes(Bytes::from_static(b"data")),
        4,
    )
    .await
    .expect_err("zero response must fail");
    assert_eq!(
        provider_error_kind(&error),
        Some(StorageProviderErrorKind::Protocol)
    );

    let empty_writer = RecordingWriter::default();
    let empty = write_test_stream(
        &empty_writer,
        StorageByteStream::from_bytes(Bytes::new()),
        4,
    )
    .await
    .expect("empty stream");
    assert_eq!(empty.size_bytes, 0);
    assert_eq!(empty.sha256_hex, format!("{:x}", Sha256::digest([])));
    assert_eq!(empty_writer.requests.load(Ordering::Relaxed), 0);
}

#[tokio::test(flavor = "multi_thread")]
async fn same_parent_creation_is_coalesced_for_supported_concurrency() {
    for concurrency in [1_usize, 2, 4, 8] {
        let cache = Arc::new(DirectoryCache::new(32, concurrency));
        let remote_creates = Arc::new(AtomicU64::new(0));
        let mut tasks = Vec::with_capacity(concurrency);
        for _ in 0..concurrency {
            let cache = Arc::clone(&cache);
            let remote_creates = Arc::clone(&remote_creates);
            tasks.push(tokio::spawn(async move {
                simulate_cached_directory(&cache, "objects/ab", &remote_creates).await;
            }));
        }
        for task in tasks {
            task.await.expect("directory task");
        }
        assert_eq!(
            remote_creates.load(Ordering::Relaxed),
            1,
            "concurrency {concurrency}"
        );
    }
}

#[tokio::test]
async fn reconnect_invalidation_rechecks_cached_directories() {
    let cache = DirectoryCache::new(4, 1);
    let remote_creates = AtomicU64::new(0);
    simulate_cached_directory(&cache, "objects/ab", &remote_creates).await;
    simulate_cached_directory(&cache, "objects/ab", &remote_creates).await;
    assert_eq!(remote_creates.load(Ordering::Relaxed), 1);

    cache.clear().await;
    simulate_cached_directory(&cache, "objects/ab", &remote_creates).await;
    assert_eq!(remote_creates.load(Ordering::Relaxed), 2);
}

#[tokio::test]
async fn shared_parent_is_not_reopened_per_object() {
    let cache = DirectoryCache::new(8, 1);
    let remote_creates = AtomicU64::new(0);
    for _ in 0..43_000 {
        simulate_cached_directory(&cache, "objects/ab", &remote_creates).await;
    }
    assert_eq!(remote_creates.load(Ordering::Relaxed), 1);
    assert_eq!(cache.len().await, 1);
}
#[tokio::test]
async fn single_attempt_delete_never_reopens_after_ambiguous_disposition() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    let opens = AtomicUsize::new(0);
    let replacement_alive = std::sync::atomic::AtomicBool::new(false);
    let result = remove_file_without_replay(
        async {
            opens.fetch_add(1, Ordering::SeqCst);
            Ok(())
        },
        |()| async {
            // Disposition deleted the old object and another writer acquired.
            replacement_alive.store(true, Ordering::SeqCst);
            Err(remote_error(
                StorageProviderErrorKind::Timeout,
                "close",
                "response lost after disposition",
                true,
            ))
        },
    )
    .await;
    let error = result.expect_err("ambiguous failure");
    assert!(!error.is_retryable());
    let StorageError::SingleAttemptFailed { source } = error else {
        panic!("original failure must be preserved as a source");
    };
    assert!(source.is_retryable());
    assert_eq!(opens.load(Ordering::SeqCst), 1);
    assert!(replacement_alive.load(Ordering::SeqCst));
}
#[test]
fn a_negotiated_dialect_below_the_minimum_fails_the_connection() {
    for (minimum, negotiated) in [
        (SmbDialect::Smb3_1_1, SmbDialect::Smb3_0_2),
        (SmbDialect::Smb3_1_1, SmbDialect::Smb3_0),
        (SmbDialect::Smb3_0, SmbDialect::Smb2_1),
    ] {
        let error =
            check_negotiated_dialect(minimum, negotiated).expect_err("a dialect below the minimum");
        assert!(!error.is_retryable());
        assert_eq!(
            provider_error_kind(&error),
            Some(StorageProviderErrorKind::SecurityNegotiation)
        );
    }
    for (minimum, negotiated) in [
        (SmbDialect::Smb3_1_1, SmbDialect::Smb3_1_1),
        (SmbDialect::Smb3_0, SmbDialect::Smb3_0_2),
        (SmbDialect::Smb3_0, SmbDialect::Smb3_1_1),
    ] {
        assert!(check_negotiated_dialect(minimum, negotiated).is_ok());
    }
    // The vendored client refuses such a server too.
    let error = map_smb_error(
        "connect",
        smb::Error::NegotiationError("Server selected an unsupported dialect.".into()),
    );
    assert!(!error.is_retryable());
    assert_eq!(
        provider_error_kind(&error),
        Some(StorageProviderErrorKind::SecurityNegotiation)
    );
}

#[test]
fn a_pending_delete_reads_as_not_found_when_opening_an_existing_key() {
    for error in [
        smb::Error::UnexpectedMessageStatus(STATUS_DELETE_PENDING),
        smb::Error::ReceivedErrorMessage(
            STATUS_DELETE_PENDING,
            smb_msg::ErrorResponse { error_data: vec![] },
        ),
    ] {
        let error = map_smb_error("open", error);
        assert!(is_not_found(&error), "{error:?}");
        assert!(!error.is_retryable());
    }
    // Creating a key whose previous file is still being deleted is not
    // reported as a missing path.
    let error = map_smb_error(
        "create",
        smb::Error::UnexpectedMessageStatus(STATUS_DELETE_PENDING),
    );
    assert!(!is_not_found(&error));
    assert!(!is_collision(&error));
}

#[test]
fn listed_names_must_be_valid_utf16() {
    let name = |units: &[u16]| units.iter().copied().collect::<SizedWideString>();
    assert_eq!(
        decode_listed_name(name(&"caf\u{e9}.bin".encode_utf16().collect::<Vec<_>>())),
        Some("caf\u{e9}.bin".to_string())
    );
    // Unpaired surrogates would otherwise both decode to U+FFFD.
    assert_eq!(decode_listed_name(name(&[0x61, 0xd800])), None);
    assert_eq!(decode_listed_name(name(&[0x61, 0xdc00])), None);
}

#[tokio::test]
async fn listing_skips_names_that_are_not_valid_keys() {
    let source = FakeListing::new(|path| match path {
        "" => vec![
            (".graphql-orm-storage".to_string(), true),
            (".GRAPHQL-ORM-STORAGE.".to_string(), false),
            ("a".to_string(), true),
            ("top.bin".to_string(), false),
        ],
        "a" => vec![
            (".graphql-orm-storage".to_string(), true),
            ("back\\slash".to_string(), false),
            ("one.bin".to_string(), false),
        ],
        "a/.graphql-orm-storage" => vec![("nested.bin".to_string(), false)],
        other => panic!("unexpected directory {other}"),
    });
    let mut files = bounded_listing(
        &source,
        String::new(),
        limits(8, 100, Duration::from_secs(30)),
    )
    .await
    .expect("listing");
    files.sort();
    assert_eq!(
        files,
        ["a/.graphql-orm-storage/nested.bin", "a/one.bin", "top.bin"]
    );
}

#[test]
fn colons_are_refused_in_keys_prefixes_and_the_root_prefix() {
    // Windows servers, and Samba with `streams_xattr`, treat `:` as an
    // alternate data stream separator, so `a:b` would open stream `b` of
    // the file `a`.
    for name in [
        "a:b",
        "dir/x::$DATA",
        "x:",
        ".graphql-orm-storage::$INDEX_ALLOCATION",
    ] {
        assert!(check_key(name).is_err(), "key {name}");
        assert!(map_key(None, name).is_err(), "mapped key {name}");
        assert!(check_listing_prefix(name).is_err(), "prefix {name}");
        let mut config = config();
        config.root_prefix = Some(name.to_string());
        assert!(config.validate().is_err(), "root prefix {name}");
    }
    assert!(check_listing_prefix("").is_ok());
    assert!(check_listing_prefix("dir/").is_ok());
    assert!(check_key("dir/2026-11-12T10-00-00Z.json").is_ok());
}

/// The sweep selects only exact temporary names whose last-write time is
/// old enough by the server's clock; a caller's key ending in
/// `.uploading`, a fresh or future temporary file and one without a time
/// are kept (#593).
#[test]
fn stale_temp_selection_keeps_every_other_name() {
    let server_now = SystemTime::UNIX_EPOCH + Duration::from_secs(2_000_000_000);
    let day = Duration::from_secs(24 * 60 * 60);
    let uuid = |n: u128| Uuid::from_u128(n).hyphenated().to_string();
    let file = |key: String, last_write: Option<SystemTime>| ListedFile {
        key,
        last_write,
        size: 7,
    };
    let aged = |age: Duration| Some(server_now - age);
    let files = vec![
        file(format!("a/.{}.uploading", uuid(1)), aged(2 * day)),
        file(format!(".{}.uploading", uuid(2)), aged(day)),
        file(format!("a/.blob.bin.{}.uploading", uuid(3)), aged(3 * day)),
        // Too recent, no time, or after the server's current time.
        file(
            format!("a/.{}.uploading", uuid(4)),
            aged(Duration::from_secs(60)),
        ),
        file(format!("a/.{}.uploading", uuid(5)), None),
        file(format!("a/.{}.uploading", uuid(6)), Some(server_now + day)),
        // Callers' keys, however old.
        file("a/report.uploading".to_string(), aged(9 * day)),
        file(format!("a/x.{}.uploading", uuid(7)), aged(9 * day)),
        file(
            format!("a/.{}.uploading", uuid(0xabcd).to_uppercase()),
            aged(9 * day),
        ),
        file("a/kept.bin".to_string(), aged(9 * day)),
    ];
    let keys: Vec<String> = stale_temp_files(files.clone(), server_now, day)
        .into_iter()
        .map(|file| file.key)
        .collect();
    assert_eq!(
        keys,
        [
            format!(".{}.uploading", uuid(2)),
            format!("a/.{}.uploading", uuid(1)),
            format!("a/.blob.bin.{}.uploading", uuid(3)),
        ]
    );
    // A client clock that runs ahead cannot make a fresh file stale: only
    // the server's time is compared.
    assert!(
        stale_temp_files(files, server_now - 2 * day, day)
            .iter()
            .all(|file| file.key != format!("a/.{}.uploading", uuid(4)))
    );
}

/// Immediately before removal, the validated handle must still show the
/// plain file, size and last-write time enumeration saw (#593).
#[test]
fn a_candidate_that_changed_after_enumeration_is_kept() {
    let written = SystemTime::UNIX_EPOCH + Duration::from_secs(1_600_000_000);
    let file = ListedFile {
        key: format!("a/.{}.uploading", Uuid::new_v4()),
        last_write: Some(written),
        size: 7,
    };
    let facts = |reparse_point, directory, size, last_write| HandleFacts {
        reparse_point,
        directory,
        size,
        last_write,
    };
    assert_eq!(
        stale_handle_decision(&file, &facts(false, false, 7, Some(written))),
        StaleRemoval::Removed
    );
    for (changed, expected) in [
        (
            facts(true, false, 7, Some(written)),
            StaleRemoval::ReparsePoint,
        ),
        (facts(false, true, 7, Some(written)), StaleRemoval::Changed),
        (facts(false, false, 8, Some(written)), StaleRemoval::Changed),
        (
            facts(false, false, 7, Some(written + Duration::from_secs(1))),
            StaleRemoval::Changed,
        ),
        (facts(false, false, 7, None), StaleRemoval::Changed),
    ] {
        assert_eq!(
            stale_handle_decision(&file, &changed),
            expected,
            "{changed:?}"
        );
    }
}

/// Every directory the sweep holds, ancestors included, must be a plain
/// directory: a junction, symbolic link or other reparse point is never
/// held or entered (#593).
#[test]
fn only_plain_directories_are_held_as_ancestors() {
    assert!(holdable_directory(true, false));
    assert!(!holdable_directory(true, true), "a junction");
    assert!(!holdable_directory(false, true), "a file symbolic link");
    assert!(!holdable_directory(false, false), "a file");
}

/// Accepts one connection on a loopback listener, from a task spawned on
/// a sweep session runtime started by a caller runtime that is then
/// dropped. Returns the session runtime and the accepted socket.
fn session_runtime_holding_a_socket() -> (SessionRuntime, std::net::TcpStream) {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind");
    let address = listener.local_addr().expect("address");
    let caller = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("caller runtime");
    let session = caller.block_on(async {
        let session = SessionRuntime::start().await.expect("start");
        // As the vendored worker's tasks do, this task owns the socket.
        session.handle.spawn(async move {
            let stream = tokio::net::TcpStream::connect(address)
                .await
                .expect("connect");
            std::future::pending::<()>().await;
            drop(stream);
        });
        session
    });
    let (accepted, _) = listener.accept().expect("accept");
    accepted
        .set_read_timeout(Some(Duration::from_secs(10)))
        .expect("read timeout");
    // The caller's runtime is gone before the session stops.
    drop(caller);
    (session, accepted)
}

fn assert_closed(mut accepted: std::net::TcpStream) {
    use std::io::Read;
    let mut byte = [0_u8; 1];
    assert_eq!(
        accepted
            .read(&mut byte)
            .expect("the peer closed, not timed out"),
        0
    );
}

/// Dropping a sweep session closes its socket on the session's own
/// thread, with no caller runtime at all, so a sweep dropped while its
/// caller's runtime makes no progress still releases its handles (#593).
#[test]
fn dropping_a_session_runtime_closes_its_socket_without_a_caller_runtime() {
    let (session, accepted) = session_runtime_holding_a_socket();
    drop(session);
    assert_closed(accepted);
}

/// The test-only sever hook and `stop` stop the same runtime, and a
/// later wait reports it stopped.
#[test]
fn stopping_a_session_runtime_closes_its_socket_and_reports_it() {
    let (mut session, accepted) = session_runtime_holding_a_socket();
    session.stop();
    assert_closed(accepted);
    let waiter = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("waiter runtime");
    assert!(waiter.block_on(session.stop_and_wait(Duration::from_secs(10))));
    assert!(
        !waiter.block_on(session.stop_and_wait(Duration::from_secs(1))),
        "a second wait has nothing to wait for"
    );
}

/// A failed sweep keeps what it did: the error carries the report, its
/// message counts removals and cleanup failures without naming keys,
/// and converting it keeps only the storage error.
#[test]
fn a_failed_sweep_keeps_its_report() {
    let failure = SmbTempSweepError {
        error: listing_limit_exceeded("listing reached its entry limit".to_string()),
        report: SmbTempSweepReport {
            removed: 2,
            cleanup_failures: 3,
            ..SmbTempSweepReport::default()
        },
    };
    assert!(!failure.is_retryable());
    let message = failure.to_string();
    assert!(
        message.contains("after removing 2 files, with 3 cleanup failures"),
        "{message}"
    );
    assert!(std::error::Error::source(&failure).is_some());
    let storage: StorageError = failure.into();
    assert!(!storage.is_retryable());

    let tally = SweepTally::default();
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("runtime");
    runtime.block_on(async {
        // A confirmed close is not counted, a failed one is, and so is
        // one cancelled while awaited, as when the deadline expires.
        assert!(
            tally
                .confirm_close("a", async { Ok::<(), StorageError>(()) })
                .await
                .is_ok()
        );
        assert!(
            tally
                .confirm_close("b", async { Err::<(), StorageError>(probe_mismatch()) })
                .await
                .is_err()
        );
        let stalled = tokio::time::timeout(
            Duration::from_millis(10),
            tally.confirm_close("c", std::future::pending::<Result<(), StorageError>>()),
        )
        .await;
        assert!(stalled.is_err(), "the close was cancelled");
    });
    tally.reparse_points.fetch_add(1, Ordering::Relaxed);
    let mut report = SmbTempSweepReport {
        cleanup_failures: 1,
        ..SmbTempSweepReport::default()
    };
    tally.add_to(&mut report);
    assert_eq!(
        report.cleanup_failures, 3,
        "one earlier, one failed, one cancelled"
    );
    assert_eq!(report.skipped_reparse_points, 1);
}

#[test]
fn file_times_convert_from_the_1601_epoch() {
    assert_eq!(file_time(Duration::ZERO), None);
    assert_eq!(file_time(Duration::from_secs(1)), None, "before 1970");
    assert_eq!(
        file_time(FILETIME_UNIX_OFFSET + Duration::from_secs(5)),
        Some(SystemTime::UNIX_EPOCH + Duration::from_secs(5))
    );
}

/// `portable_keys` is opt-in and governs new writes only: it never makes
/// a configuration that addresses existing objects invalid (#482).
#[test]
fn portable_keys_are_opt_in_and_keep_existing_repositories_valid() {
    let mut config = config();
    assert!(!config.portable_keys, "off by default");
    config.root_prefix = Some("backups/CON".to_string());
    config.portable_keys = true;
    config
        .validate()
        .expect("existing repositories stay addressable");
    assert!(format!("{config:?}").contains("portable_keys: true"));
}

#[tokio::test]
async fn listing_skips_names_with_a_stream_separator() {
    let source = FakeListing::new(|path| match path {
        "" => vec![
            ("a:b".to_string(), false),
            ("dir:x".to_string(), true),
            ("kept.bin".to_string(), false),
        ],
        other => panic!("unexpected directory {other}"),
    });
    let files = bounded_listing(
        &source,
        String::new(),
        limits(8, 100, Duration::from_secs(30)),
    )
    .await
    .expect("listing");
    assert_eq!(files, ["kept.bin"]);
}

#[test]
fn temp_create_args_opens_reparse_point_and_refuses_directories() {
    let args = temp_create_args();
    assert!(
        args.options.open_reparse_point(),
        "temporary file creation must set FILE_OPEN_REPARSE_POINT"
    );
    assert!(
        args.options.non_directory_file(),
        "temporary file creation must set FILE_NON_DIRECTORY_FILE"
    );
}

#[test]
fn normal_blob_open_and_directory_args_set_open_reparse_point() {
    let read_args = open_existing_file_args(FileAccessMask::new().with_delete(true));
    assert!(read_args.options.open_reparse_point());
    assert!(read_args.options.non_directory_file());
    assert!(read_args.desired_access.file_read_attributes());

    let dir_create = ensure_directory_create_args();
    assert!(dir_create.options.open_reparse_point());
    assert!(dir_create.options.directory_file());
    assert!(dir_create.desired_access.file_read_attributes());

    let list_open = list_directory_open_args();
    assert!(list_open.options.open_reparse_point());
    assert!(list_open.options.directory_file());
    assert!(list_open.desired_access.file_read_attributes());
}

#[test]
fn reparse_point_handles_and_listed_entries_are_refused_in_normal_mode() {
    assert!(reject_reparse_point("open", false).is_ok());
    let err = reject_reparse_point("open", true).expect_err("reparse point must be refused");
    assert!(!err.is_retryable());
    assert_eq!(
        provider_error_kind(&err),
        Some(StorageProviderErrorKind::Protocol)
    );

    assert!(!skip_reparse_listed_entry(false, None));
    assert!(
        skip_reparse_listed_entry(true, None),
        "normal listing must skip reparse points"
    );
    let tally = SweepTally::default();
    assert!(skip_reparse_listed_entry(true, Some(&tally)));
    assert_eq!(tally.reparse_points.load(Ordering::Relaxed), 1);
}

#[tokio::test]
async fn small_stream_frames_share_smb_write_requests() {
    const FRAME_SIZE: usize = 4096;
    const REQUEST_SIZE: usize = 1024 * 1024;
    let frame = Bytes::from(vec![42; FRAME_SIZE]);
    let frames = (0..257).map(|_| Ok(frame.clone()));
    let body = StorageByteStream::new(Box::pin(stream::iter(frames.collect::<Vec<_>>())));
    let writer = RecordingWriter::default();

    let outcome = write_test_stream(&writer, body, REQUEST_SIZE)
        .await
        .unwrap();

    assert_eq!(outcome.size_bytes, (REQUEST_SIZE + FRAME_SIZE) as u64);
    assert_eq!(
        *writer.request_lengths.lock().unwrap(),
        [REQUEST_SIZE, FRAME_SIZE]
    );
}

#[test]
fn reads_respect_the_negotiated_maximum_and_memory_cap() {
    assert_eq!(read_request_limit(65_536).unwrap(), 65_536);
    assert_eq!(read_request_limit(524_288).unwrap(), 524_288);
    assert_eq!(read_request_limit(u32::MAX).unwrap(), READ_REQUEST_CAP);
    assert!(read_request_limit(0).is_err());
}

#[tokio::test(start_paused = true)]
async fn pipelined_writes_bound_concurrency_and_preserve_out_of_order_bytes() {
    use std::sync::atomic::AtomicUsize;

    struct PipelinedWriter {
        in_flight: AtomicUsize,
        peak_in_flight: AtomicUsize,
        first_wave: tokio::sync::Barrier,
        bytes: std::sync::Mutex<Vec<u8>>,
        requests: AtomicUsize,
    }

    #[async_trait]
    impl SmbBlockWriter for PipelinedWriter {
        async fn write_block(&self, bytes: Arc<[u8]>, offset: u64) -> Result<usize, StorageError> {
            let current = self.in_flight.fetch_add(1, Ordering::SeqCst) + 1;
            self.peak_in_flight.fetch_max(current, Ordering::SeqCst);
            let index = self.requests.fetch_add(1, Ordering::SeqCst);
            if index < write::WRITE_PIPELINE_DEPTH {
                // Force all 4 slots of the first wave to be in flight together.
                self.first_wave.wait().await;
            }
            // Complete earlier offsets slightly later to exercise out-of-order responses.
            let delay_ms = u64::try_from(
                (write::WRITE_PIPELINE_DEPTH - (index % write::WRITE_PIPELINE_DEPTH)) * 2,
            )
            .unwrap_or(1);
            tokio::time::sleep(Duration::from_millis(delay_ms)).await;
            let start = usize::try_from(offset).expect("offset fits usize");
            let end = start + bytes.len();
            let mut data = self.bytes.lock().expect("bytes lock");
            if data.len() < end {
                data.resize(end, 0);
            }
            data[start..end].copy_from_slice(&bytes);
            self.in_flight.fetch_sub(1, Ordering::SeqCst);
            Ok(bytes.len())
        }
    }

    const BLOCK: usize = 16 * 1024;
    const BLOCKS: usize = 10;
    let input: Vec<u8> = (0..(BLOCK * BLOCKS))
        .map(|i| u8::try_from((i * 13 + 7) % 251).expect("byte"))
        .collect();
    let expected_hash = format!("{:x}", Sha256::digest(&input));
    let writer = PipelinedWriter {
        in_flight: AtomicUsize::new(0),
        peak_in_flight: AtomicUsize::new(0),
        first_wave: tokio::sync::Barrier::new(write::WRITE_PIPELINE_DEPTH),
        bytes: std::sync::Mutex::new(Vec::new()),
        requests: AtomicUsize::new(0),
    };

    let cancelled_in_flight = AtomicBool::new(false);
    let outcome = tokio::time::timeout(
        Duration::from_secs(10),
        write_stream_to_writer(
            &writer,
            StorageByteStream::from_bytes(Bytes::from(input.clone())),
            BLOCK,
            write::WRITE_PIPELINE_DEPTH,
            &SmbDiagnosticCounters::default(),
            None,
            &cancelled_in_flight,
        ),
    )
    .await
    .expect("pipelined upload must saturate the barrier without stalling")
    .expect("pipelined upload");
    assert!(!cancelled_in_flight.load(Ordering::Acquire));

    assert_eq!(outcome.size_bytes, u64::try_from(input.len()).expect("len"));
    assert_eq!(outcome.sha256_hex, expected_hash);
    assert_eq!(&*writer.bytes.lock().expect("bytes lock"), &input);
    assert_eq!(
        writer.peak_in_flight.load(Ordering::SeqCst),
        write::WRITE_PIPELINE_DEPTH,
        "upload must saturate the bounded pipeline without exceeding it"
    );
    assert_eq!(writer.in_flight.load(Ordering::SeqCst), 0);
}

#[tokio::test(start_paused = true)]
async fn pipelined_writes_drain_on_non_retryable_and_stream_errors_only() {
    use std::sync::atomic::AtomicUsize;

    struct FailingWriter {
        retryable_failure: bool,
        hang_siblings: bool,
        started: AtomicUsize,
        settled: AtomicUsize,
        gate: tokio::sync::Barrier,
    }

    #[async_trait]
    impl SmbBlockWriter for FailingWriter {
        async fn write_block(&self, bytes: Arc<[u8]>, _offset: u64) -> Result<usize, StorageError> {
            let index = self.started.fetch_add(1, Ordering::SeqCst);
            self.gate.wait().await;
            if index == 0 {
                self.settled.fetch_add(1, Ordering::SeqCst);
                return Err(remote_error(
                    if self.retryable_failure {
                        StorageProviderErrorKind::Timeout
                    } else {
                        StorageProviderErrorKind::Protocol
                    },
                    "write",
                    "injected write error",
                    self.retryable_failure,
                ));
            }
            if self.hang_siblings {
                std::future::pending::<()>().await;
            }
            tokio::time::sleep(Duration::from_millis(15)).await;
            self.settled.fetch_add(1, Ordering::SeqCst);
            Ok(bytes.len())
        }
    }

    // Non-retryable error: all in-flight writes must settle before returning
    // so credits return cleanly to the shared SMB connection.
    let non_retryable = FailingWriter {
        retryable_failure: false,
        hang_siblings: false,
        started: AtomicUsize::new(0),
        settled: AtomicUsize::new(0),
        gate: tokio::sync::Barrier::new(write::WRITE_PIPELINE_DEPTH),
    };
    let payload = Bytes::from(vec![9_u8; 4 * 1024 * write::WRITE_PIPELINE_DEPTH]);
    let cancelled_in_flight = AtomicBool::new(false);
    let failure = tokio::time::timeout(
        Duration::from_secs(10),
        write_stream_to_writer(
            &non_retryable,
            StorageByteStream::from_bytes(payload.clone()),
            4 * 1024,
            write::WRITE_PIPELINE_DEPTH,
            &SmbDiagnosticCounters::default(),
            None,
            &cancelled_in_flight,
        ),
    )
    .await
    .expect("non-retryable failure must not stall at barrier")
    .expect_err("non-retryable failure");
    assert!(!failure.error.is_retryable());
    assert!(
        !failure.recover_connection,
        "cleanly drained non-retryable failure should not reconnect"
    );
    assert_eq!(
        non_retryable.settled.load(Ordering::SeqCst),
        write::WRITE_PIPELINE_DEPTH,
        "remaining in-flight writes must drain on non-retryable errors"
    );

    // Retryable error: returns promptly without waiting on stuck siblings.
    let retryable = FailingWriter {
        retryable_failure: true,
        hang_siblings: true,
        started: AtomicUsize::new(0),
        settled: AtomicUsize::new(0),
        gate: tokio::sync::Barrier::new(write::WRITE_PIPELINE_DEPTH),
    };
    let cancelled_in_flight = AtomicBool::new(false);
    let failure = tokio::time::timeout(
        Duration::from_secs(10),
        write_stream_to_writer(
            &retryable,
            StorageByteStream::from_bytes(payload),
            4 * 1024,
            write::WRITE_PIPELINE_DEPTH,
            &SmbDiagnosticCounters::default(),
            None,
            &cancelled_in_flight,
        ),
    )
    .await
    .expect("retryable failure must not hang waiting on stuck siblings")
    .expect_err("retryable failure");
    assert!(failure.error.is_retryable());
    assert!(failure.recover_connection);

    // Source stream error: in-flight writes must drain cleanly before returning.
    struct SlowOkWriter {
        settled: AtomicUsize,
    }
    #[async_trait]
    impl SmbBlockWriter for SlowOkWriter {
        async fn write_block(&self, bytes: Arc<[u8]>, _offset: u64) -> Result<usize, StorageError> {
            tokio::time::sleep(Duration::from_millis(20)).await;
            self.settled.fetch_add(1, Ordering::SeqCst);
            Ok(bytes.len())
        }
    }
    let slow_ok = SlowOkWriter {
        settled: AtomicUsize::new(0),
    };
    let failing_stream = StorageByteStream::new(Box::pin(stream::iter(vec![
        Ok(Bytes::from(vec![1_u8; 4 * 1024])),
        Ok(Bytes::from(vec![2_u8; 4 * 1024])),
        Err(StorageError::Provider {
            backend: "test-source".to_string(),
            message: "stream error".to_string(),
            retryable: true,
        }),
    ])));
    let cancelled_in_flight = AtomicBool::new(false);
    let failure = write_stream_to_writer(
        &slow_ok,
        failing_stream,
        4 * 1024,
        write::WRITE_PIPELINE_DEPTH,
        &SmbDiagnosticCounters::default(),
        None,
        &cancelled_in_flight,
    )
    .await
    .expect_err("source stream failure");
    assert!(failure.error.to_string().contains("stream error"));
    assert!(
        !failure.recover_connection,
        "cleanly drained source stream error should not force SMB reconnect"
    );
    assert_eq!(
        slow_ok.settled.load(Ordering::SeqCst),
        2,
        "in-flight writes must drain before returning a source stream error"
    );
}

#[tokio::test(start_paused = true)]
async fn mixed_non_retryable_and_retryable_drain_signals_connection_recovery() {
    use std::sync::atomic::AtomicUsize;

    struct MixedDrainWriter {
        started: AtomicUsize,
        gate: tokio::sync::Barrier,
    }

    #[async_trait]
    impl SmbBlockWriter for MixedDrainWriter {
        async fn write_block(
            &self,
            _bytes: Arc<[u8]>,
            _offset: u64,
        ) -> Result<usize, StorageError> {
            let index = self.started.fetch_add(1, Ordering::SeqCst);
            self.gate.wait().await;
            match index {
                0 => Err(remote_error(
                    StorageProviderErrorKind::Capacity,
                    "write",
                    "disk full",
                    false,
                )),
                1 => {
                    // Fail retryably after write 0 so the non-retryable error
                    // triggers draining first, then the sibling hits a timeout.
                    tokio::time::sleep(Duration::from_millis(15)).await;
                    Err(remote_error(
                        StorageProviderErrorKind::Timeout,
                        "write",
                        "operation timed out",
                        true,
                    ))
                }
                _ => {
                    // Stuck siblings prove draining stops as soon as the
                    // retryable sibling error is observed.
                    std::future::pending::<()>().await;
                    unreachable!()
                }
            }
        }
    }

    // 1. Final drain path (exactly pipeline_depth blocks, EOF reached).
    let final_drain_writer = MixedDrainWriter {
        started: AtomicUsize::new(0),
        gate: tokio::sync::Barrier::new(write::WRITE_PIPELINE_DEPTH),
    };
    let final_payload = Bytes::from(vec![7_u8; 4 * 1024 * write::WRITE_PIPELINE_DEPTH]);
    let cancelled = AtomicBool::new(false);
    let failure = tokio::time::timeout(
        Duration::from_secs(10),
        write_stream_to_writer(
            &final_drain_writer,
            StorageByteStream::from_bytes(final_payload),
            4 * 1024,
            write::WRITE_PIPELINE_DEPTH,
            &SmbDiagnosticCounters::default(),
            None,
            &cancelled,
        ),
    )
    .await
    .expect("final drain must stop on retryable sibling")
    .expect_err("mixed final drain failure");
    assert_eq!(
        provider_error_kind(&failure.error),
        Some(StorageProviderErrorKind::Capacity),
        "root non-retryable error must be preserved"
    );
    assert!(
        failure.recover_connection,
        "retryable sibling seen during final drain must request connection recovery"
    );

    // 2. Mid-stream drain_pending_writes path (more blocks than pipeline_depth).
    let mid_stream_writer = MixedDrainWriter {
        started: AtomicUsize::new(0),
        gate: tokio::sync::Barrier::new(write::WRITE_PIPELINE_DEPTH),
    };
    let mid_payload = Bytes::from(vec![8_u8; 4 * 1024 * (write::WRITE_PIPELINE_DEPTH + 2)]);
    let cancelled = AtomicBool::new(false);
    let failure = tokio::time::timeout(
        Duration::from_secs(10),
        write_stream_to_writer(
            &mid_stream_writer,
            StorageByteStream::from_bytes(mid_payload),
            4 * 1024,
            write::WRITE_PIPELINE_DEPTH,
            &SmbDiagnosticCounters::default(),
            None,
            &cancelled,
        ),
    )
    .await
    .expect("mid-stream drain must stop on retryable sibling")
    .expect_err("mixed mid-stream drain failure");
    assert_eq!(
        provider_error_kind(&failure.error),
        Some(StorageProviderErrorKind::Capacity),
        "root non-retryable error must be preserved"
    );
    assert!(
        failure.recover_connection,
        "retryable sibling seen during mid-stream drain must request connection recovery"
    );

    // 3. Non-retryable source stream error while an in-flight write fails retryably.
    struct StreamDrainRetryableWriter {
        started: AtomicUsize,
    }
    #[async_trait]
    impl SmbBlockWriter for StreamDrainRetryableWriter {
        async fn write_block(
            &self,
            _bytes: Arc<[u8]>,
            _offset: u64,
        ) -> Result<usize, StorageError> {
            let index = self.started.fetch_add(1, Ordering::SeqCst);
            if index == 0 {
                tokio::time::sleep(Duration::from_millis(15)).await;
                Err(remote_error(
                    StorageProviderErrorKind::ConnectionLost,
                    "write",
                    "connection reset",
                    true,
                ))
            } else {
                std::future::pending::<()>().await;
                unreachable!()
            }
        }
    }
    let source_drain_writer = StreamDrainRetryableWriter {
        started: AtomicUsize::new(0),
    };
    let failing_stream = StorageByteStream::new(Box::pin(stream::iter(vec![
        Ok(Bytes::from(vec![1_u8; 4 * 1024])),
        Ok(Bytes::from(vec![2_u8; 4 * 1024])),
        Err(StorageError::Provider {
            backend: "test-source".to_string(),
            message: "non-retryable source error".to_string(),
            retryable: false,
        }),
    ])));
    let cancelled = AtomicBool::new(false);
    let failure = tokio::time::timeout(
        Duration::from_secs(10),
        write_stream_to_writer(
            &source_drain_writer,
            failing_stream,
            4 * 1024,
            write::WRITE_PIPELINE_DEPTH,
            &SmbDiagnosticCounters::default(),
            None,
            &cancelled,
        ),
    )
    .await
    .expect("source drain must stop on retryable write sibling")
    .expect_err("source stream failure");
    assert!(
        failure
            .error
            .to_string()
            .contains("non-retryable source error")
    );
    assert!(
        failure.recover_connection,
        "retryable write failure seen while draining after source error must request recovery"
    );
}

#[tokio::test]
async fn dropping_upload_mid_pipeline_marks_recovery_while_idle_drop_does_not() {
    use std::sync::atomic::AtomicUsize;

    struct HangingPipelineWriter {
        started: AtomicUsize,
        all_in_flight: tokio::sync::Notify,
    }

    #[async_trait]
    impl SmbBlockWriter for HangingPipelineWriter {
        async fn write_block(
            &self,
            _bytes: Arc<[u8]>,
            _offset: u64,
        ) -> Result<usize, StorageError> {
            let count = self.started.fetch_add(1, Ordering::SeqCst) + 1;
            if count == write::WRITE_PIPELINE_DEPTH {
                self.all_in_flight.notify_one();
            }
            std::future::pending::<()>().await;
            unreachable!()
        }
    }

    let writer = Arc::new(HangingPipelineWriter {
        started: AtomicUsize::new(0),
        all_in_flight: tokio::sync::Notify::new(),
    });
    let cancelled = Arc::new(AtomicBool::new(false));
    let payload = Bytes::from(vec![5_u8; 4 * 1024 * write::WRITE_PIPELINE_DEPTH]);
    let task_writer = Arc::clone(&writer);
    let task_cancelled = Arc::clone(&cancelled);
    let task = tokio::spawn(async move {
        let _ = write_stream_to_writer(
            task_writer.as_ref(),
            StorageByteStream::from_bytes(payload),
            4 * 1024,
            write::WRITE_PIPELINE_DEPTH,
            &SmbDiagnosticCounters::default(),
            None,
            task_cancelled.as_ref(),
        )
        .await;
    });
    tokio::time::timeout(Duration::from_secs(10), writer.all_in_flight.notified())
        .await
        .expect("all pipeline slots entered write_block");
    assert!(
        !cancelled.load(Ordering::Acquire),
        "flag stays false while writes are still running"
    );
    task.abort();
    let _ = task.await;
    assert!(
        cancelled.load(Ordering::Acquire),
        "dropping upload mid-pipeline must mark connection recovery needed"
    );

    // Dropping an upload while idle between writes (no in-flight WRITE) must
    // not force an unnecessary reconnect.
    let ok_writer = Arc::new(RecordingWriter::default());
    let idle_cancelled = Arc::new(AtomicBool::new(false));
    let idle_diagnostics = Arc::new(SmbDiagnosticCounters::default());
    let task_writer = Arc::clone(&ok_writer);
    let task_cancelled = Arc::clone(&idle_cancelled);
    let task_diagnostics = Arc::clone(&idle_diagnostics);
    let idle_stream = StorageByteStream::new(Box::pin(
        stream::once(async { Ok(Bytes::from(vec![3_u8; 4 * 1024])) }).chain(stream::pending()),
    ));
    let idle_task = tokio::spawn(async move {
        let _ = write_stream_to_writer(
            task_writer.as_ref(),
            idle_stream,
            4 * 1024,
            write::WRITE_PIPELINE_DEPTH,
            task_diagnostics.as_ref(),
            None,
            task_cancelled.as_ref(),
        )
        .await;
    });
    tokio::time::timeout(Duration::from_secs(10), async {
        while idle_diagnostics.bytes_uploaded.load(Ordering::Relaxed) == 0 {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("first batch completed");
    idle_task.abort();
    let _ = idle_task.await;
    assert!(
        !idle_cancelled.load(Ordering::Acquire),
        "dropping an idle upload with no writes in flight must not request recovery"
    );
}

#[tokio::test]
async fn dropped_mid_pipeline_cleanup_recovers_connection_without_waiting_for_stalled_close() {
    let recovered = Arc::new(AtomicBool::new(false));
    let removed = Arc::new(AtomicBool::new(false));
    let (close_tx, close_rx) = tokio::sync::oneshot::channel::<Result<(), StorageError>>();
    let (recovered_tx, recovered_rx) = tokio::sync::oneshot::channel::<()>();

    let recovered_flag = Arc::clone(&recovered);
    let removed_flag = Arc::clone(&removed);
    let recovered_tx = Arc::new(tokio::sync::Mutex::new(Some(recovered_tx)));
    let cleanup = tokio::spawn(async move {
        cleanup_dropped_write(
            "temp.uploading",
            true,
            async move { close_rx.await.expect("close signal") },
            || {
                let recovered_flag = Arc::clone(&recovered_flag);
                let recovered_tx = Arc::clone(&recovered_tx);
                async move {
                    recovered_flag.store(true, Ordering::SeqCst);
                    if let Some(tx) = recovered_tx.lock().await.take() {
                        let _ = tx.send(());
                    }
                }
            },
            |_key| {
                let removed_flag = Arc::clone(&removed_flag);
                async move {
                    removed_flag.store(true, Ordering::SeqCst);
                    Ok(())
                }
            },
        )
        .await;
    });

    // Connection recovery must complete immediately even while `close` is
    // stalled waiting for a credit on the exhausted connection.
    tokio::time::timeout(Duration::from_secs(10), recovered_rx)
        .await
        .expect("recovery must not wait behind a stalled close")
        .expect("recovery signal");
    assert!(recovered.load(Ordering::SeqCst));
    assert!(!removed.load(Ordering::SeqCst));

    close_tx
        .send(Err(remote_error(
            StorageProviderErrorKind::Timeout,
            "close",
            "operation timed out",
            true,
        )))
        .expect("unblock close");
    cleanup.await.expect("cleanup task");
    assert!(removed.load(Ordering::SeqCst));

    // When no writes were dropped in flight and close succeeds, no reconnect runs.
    let idle_recoveries = Arc::new(AtomicU64::new(0));
    let idle_recoveries_clone = Arc::clone(&idle_recoveries);
    cleanup_dropped_write(
        "temp.uploading",
        false,
        async { Ok(()) },
        || {
            let idle_recoveries = Arc::clone(&idle_recoveries_clone);
            async move {
                idle_recoveries.fetch_add(1, Ordering::SeqCst);
            }
        },
        |_key| async { Ok(()) },
    )
    .await;
    assert_eq!(idle_recoveries.load(Ordering::SeqCst), 0);

    // When no writes were dropped in flight but close fails retryably, reconnect runs.
    let close_fail_recoveries = Arc::new(AtomicU64::new(0));
    let close_fail_recoveries_clone = Arc::clone(&close_fail_recoveries);
    cleanup_dropped_write(
        "temp.uploading",
        false,
        async {
            Err(remote_error(
                StorageProviderErrorKind::Timeout,
                "close",
                "operation timed out",
                true,
            ))
        },
        || {
            let close_fail_recoveries = Arc::clone(&close_fail_recoveries_clone);
            async move {
                close_fail_recoveries.fetch_add(1, Ordering::SeqCst);
            }
        },
        |_key| async { Ok(()) },
    )
    .await;
    assert_eq!(close_fail_recoveries.load(Ordering::SeqCst), 1);
}

#[test]
fn smb_full_size_capacity_uses_caller_available_not_actual_available() {
    let info = smb::FileFsFullSizeInformation {
        total_allocation_units: 10_000,
        caller_available_allocation_units: 1_250,
        actual_available_allocation_units: 7_500,
        sectors_per_allocation_unit: 8,
        bytes_per_sector: 512,
    };

    let capacity = smb_full_size_to_capacity(&info).expect("valid FileFsFullSizeInformation");
    assert_eq!(capacity.caller_available_bytes, 1_250 * 4_096);
    assert_eq!(capacity.physical_free_bytes, 7_500 * 4_096);
    assert_eq!(capacity.total_bytes, 10_000 * 4_096);
    assert_ne!(
        capacity.caller_available_bytes,
        capacity.physical_free_bytes
    );
}

#[test]
fn smb_full_size_capacity_rejects_zero_unit_size_and_overflow() {
    let zero_sector = smb::FileFsFullSizeInformation {
        total_allocation_units: 100,
        caller_available_allocation_units: 50,
        actual_available_allocation_units: 50,
        sectors_per_allocation_unit: 8,
        bytes_per_sector: 0,
    };
    let err = smb_full_size_to_capacity(&zero_sector).expect_err("zero sector size rejected");
    assert_eq!(
        provider_error_kind(&err),
        Some(StorageProviderErrorKind::Protocol)
    );
    assert!(!err.is_retryable());

    let zero_sectors_per_unit = smb::FileFsFullSizeInformation {
        sectors_per_allocation_unit: 0,
        bytes_per_sector: 512,
        ..zero_sector
    };
    let err = smb_full_size_to_capacity(&zero_sectors_per_unit)
        .expect_err("zero sectors per allocation unit rejected");
    assert_eq!(
        provider_error_kind(&err),
        Some(StorageProviderErrorKind::Protocol)
    );

    let overflow = smb::FileFsFullSizeInformation {
        total_allocation_units: u64::MAX,
        caller_available_allocation_units: u64::MAX,
        actual_available_allocation_units: u64::MAX,
        sectors_per_allocation_unit: 8,
        bytes_per_sector: 512,
    };
    let err = smb_full_size_to_capacity(&overflow).expect_err("overflow rejected");
    assert_eq!(
        provider_error_kind(&err),
        Some(StorageProviderErrorKind::Protocol)
    );
    assert!(!err.is_retryable());
}

#[test]
fn smb_full_size_capacity_rejects_negative_signed_units_and_inconsistent_totals() {
    // MS-FSCC FileFsFullSizeInformation uses signed 64-bit LARGE_INTEGER fields.
    // Even with a 1-byte allocation unit, a negative signed value must fail closed.
    let negative_values = [(-1_i64) as u64, i64::MIN as u64];
    for negative in negative_values {
        let cases = [
            smb::FileFsFullSizeInformation {
                total_allocation_units: negative,
                caller_available_allocation_units: 10,
                actual_available_allocation_units: 10,
                sectors_per_allocation_unit: 1,
                bytes_per_sector: 1,
            },
            smb::FileFsFullSizeInformation {
                total_allocation_units: 1_000,
                caller_available_allocation_units: negative,
                actual_available_allocation_units: 10,
                sectors_per_allocation_unit: 1,
                bytes_per_sector: 1,
            },
            smb::FileFsFullSizeInformation {
                total_allocation_units: 1_000,
                caller_available_allocation_units: 10,
                actual_available_allocation_units: negative,
                sectors_per_allocation_unit: 1,
                bytes_per_sector: 1,
            },
        ];
        for info in cases {
            let err = smb_full_size_to_capacity(&info)
                .expect_err("negative LARGE_INTEGER allocation unit must fail closed");
            assert_eq!(
                provider_error_kind(&err),
                Some(StorageProviderErrorKind::Protocol)
            );
            assert!(!err.is_retryable());
        }
    }

    // available_bytes > total_bytes must fail closed.
    let available_gt_total = smb::FileFsFullSizeInformation {
        total_allocation_units: 100,
        caller_available_allocation_units: 101,
        actual_available_allocation_units: 50,
        sectors_per_allocation_unit: 8,
        bytes_per_sector: 512,
    };
    let err = smb_full_size_to_capacity(&available_gt_total)
        .expect_err("caller_available > total must fail closed");
    assert_eq!(
        provider_error_kind(&err),
        Some(StorageProviderErrorKind::Protocol)
    );
    assert!(!err.is_retryable());

    // physical_free_bytes > total_bytes must fail closed.
    let physical_gt_total = smb::FileFsFullSizeInformation {
        total_allocation_units: 100,
        caller_available_allocation_units: 50,
        actual_available_allocation_units: 101,
        sectors_per_allocation_unit: 8,
        bytes_per_sector: 512,
    };
    let err = smb_full_size_to_capacity(&physical_gt_total)
        .expect_err("actual_available > total must fail closed");
    assert_eq!(
        provider_error_kind(&err),
        Some(StorageProviderErrorKind::Protocol)
    );
    assert!(!err.is_retryable());
}

#[test]
fn smb_unsupported_fs_info_statuses_are_distinguished_from_failures() {
    for status in [
        Status::NotSupported as u32,
        Status::InvalidInfoClass as u32,
        Status::NotImplemented as u32,
        Status::DeviceFeatureNotSupported as u32,
    ] {
        assert!(is_unsupported_fs_info_error(
            &smb::Error::UnexpectedMessageStatus(status)
        ));
        assert!(is_unsupported_fs_info_error(
            &smb::Error::ReceivedErrorMessage(
                status,
                smb::ErrorResponse {
                    error_data: Vec::new(),
                }
            )
        ));
    }

    for status in [
        Status::AccessDenied as u32,
        Status::BadNetworkName as u32,
        Status::ObjectNameNotFound as u32,
        Status::LogonFailure as u32,
    ] {
        assert!(!is_unsupported_fs_info_error(
            &smb::Error::UnexpectedMessageStatus(status)
        ));
    }
}

#[test]
fn smb_capacity_binding_tracks_destination_account_guid_and_never_leaks_password() {
    let guid_a = Uuid::parse_str("11111111-1111-4111-8111-111111111111").expect("uuid");
    let guid_b = Uuid::parse_str("22222222-2222-4222-8222-222222222222").expect("uuid");
    let mut base = SmbStorageConfig::new(
        "Files.Example.Test",
        "backups",
        "svc-storage",
        SecretString::from("super-secret-smb-password-123"),
    );
    base.domain = Some("CORP".to_string());
    base.root_prefix = Some("repo/alpha".to_string());

    let binding = smb_capacity_binding(&base, guid_a, false);
    assert_eq!(binding.backend, StorageBackend::Smb);
    assert_eq!(
        binding.destination,
        "smb://files.example.test:445/backups/repo/alpha"
    );
    assert_eq!(binding.account_identity, r"smb:CORP\svc-storage");
    assert_eq!(
        binding.placement_identity.as_deref(),
        Some("smb-server-guid:11111111-1111-4111-8111-111111111111")
    );
    assert_eq!(binding.config_digest.len(), 64);

    let debug = format!("{binding:?}");
    let json = serde_json::to_string(&binding).expect("serialize smb binding");
    assert!(!debug.contains("super-secret-smb-password-123"));
    assert!(!json.contains("super-secret-smb-password-123"));

    // Rotating only the password does not change or leak into config_digest.
    let mut rotated = base.clone();
    rotated.password = SecretString::from("completely-different-password-456");
    assert_eq!(binding, smb_capacity_binding(&rotated, guid_a, false));

    // Changing destination, account, server GUID, or policy changes binding.
    let mut other_prefix = base.clone();
    other_prefix.root_prefix = Some("repo/beta".to_string());
    assert_ne!(binding, smb_capacity_binding(&other_prefix, guid_a, false));

    let mut other_user = base.clone();
    other_user.username = "svc-other".to_string();
    assert_ne!(binding, smb_capacity_binding(&other_user, guid_a, false));

    assert_ne!(binding, smb_capacity_binding(&base, guid_b, false));
    assert_ne!(binding, smb_capacity_binding(&base, guid_a, true));

    let mut encrypted = base.clone();
    encrypted.require_encryption = true;
    assert_ne!(binding, smb_capacity_binding(&encrypted, guid_a, false));
}
