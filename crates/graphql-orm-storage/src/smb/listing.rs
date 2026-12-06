use super::*;

impl SmbStorageBackend {
    /// Lists every key once. One `listing_timeout` deadline covers both
    /// attempts and the reconnect between them.
    pub(super) async fn collect_keys(&self, prefix: &str) -> Result<Vec<String>, StorageError> {
        let mut keys: Vec<String> = self
            .collect_files(prefix)
            .await?
            .into_iter()
            .map(|file| file.key)
            .filter(|key| !is_temp_key(key))
            .collect();
        keys.sort();
        Ok(keys)
    }

    /// Lists every file once, temporary files included, within one
    /// `listing_timeout` deadline.
    pub(super) async fn collect_files(
        &self,
        prefix: &str,
    ) -> Result<Vec<ListedFile>, StorageError> {
        let limits = ListingLimits::from_config(&self.inner.config);
        within_listing_deadline(
            limits.timeout,
            retry_listing_once(|| self.collect_files_attempt(limits, prefix)),
        )
        .await
    }

    async fn collect_files_attempt(
        &self,
        limits: ListingLimits,
        prefix: &str,
    ) -> Result<Vec<ListedFile>, StorageError> {
        let snapshot = self.client_snapshot().await;
        match self
            .collect_files_once(&snapshot.client, limits, prefix)
            .await
        {
            Err(error) if error.is_retryable() => {
                self.reconnect_after(snapshot.generation).await?;
                Err(error)
            }
            other => other,
        }
    }

    pub(super) async fn collect_page(
        &self,
        prefix: &str,
        position: &ListingContinuation,
        limit: usize,
    ) -> Result<Vec<String>, StorageError> {
        let limits = ListingLimits::from_config(&self.inner.config);
        let base = self.share_path()?;
        let root = self.inner.config.root_prefix.as_deref().unwrap_or_default();
        within_listing_deadline(
            limits.timeout,
            retry_listing_once(|| async {
                let snapshot = self.client_snapshot().await;
                let source = SmbListingSource {
                    backend: self,
                    client: &snapshot.client,
                    base: base.clone(),
                    sweep: None,
                };
                let result =
                    walk_listing_page(&source, root, prefix, &position.after, limit, limits).await;
                if result.as_ref().is_err_and(StorageError::is_retryable) {
                    self.reconnect_after(snapshot.generation).await?;
                }
                result
            }),
        )
        .await
    }

    async fn collect_files_once(
        &self,
        client: &Client,
        limits: ListingLimits,
        prefix: &str,
    ) -> Result<Vec<ListedFile>, StorageError> {
        let source = SmbListingSource {
            backend: self,
            client,
            base: self.share_path()?,
            sweep: None,
        };
        let root = self.inner.config.root_prefix.clone().unwrap_or_default();
        walk_listing_files(&source, root, prefix, limits).await
    }
}

/// Resource bounds for one recursive listing. A listing that reaches a bound
/// fails; it never returns a partial result.
#[derive(Clone, Copy, Debug)]
pub(super) struct ListingLimits {
    pub(super) max_depth: usize,
    pub(super) max_entries: usize,
    pub(super) max_bytes: usize,
    pub(super) timeout: Duration,
}

impl ListingLimits {
    pub(super) fn from_config(config: &SmbStorageConfig) -> Self {
        Self {
            max_depth: config.max_listing_depth,
            max_entries: config.max_listing_entries,
            max_bytes: config.max_listing_bytes,
            timeout: config.listing_timeout,
        }
    }
}

/// Counts what one listing has enumerated and accumulated against its limits.
#[derive(Debug)]
pub(super) struct ListingBudget {
    max_entries: usize,
    entries: usize,
    max_bytes: usize,
    bytes: usize,
}

impl ListingBudget {
    pub(super) fn new(limits: ListingLimits) -> Self {
        Self {
            max_entries: limits.max_entries,
            entries: 0,
            max_bytes: limits.max_bytes,
            bytes: 0,
        }
    }

    /// Records one enumerated entry and the bytes of its name, failing once
    /// a limit is exceeded or the name is longer than a valid component.
    pub(super) fn record_entry(&mut self, name: &str) -> Result<(), StorageError> {
        self.entries += 1;
        if self.entries > self.max_entries {
            return Err(listing_limit_exceeded(format!(
                "listing enumerated more than {} entries",
                self.max_entries
            )));
        }
        if name.encode_utf16().count() > MAX_NAME_UTF16_UNITS {
            return Err(listing_limit_exceeded(format!(
                "listing returned a name longer than {MAX_NAME_UTF16_UNITS} UTF-16 code units"
            )));
        }
        self.charge(name.len().saturating_add(LISTED_PATH_OVERHEAD))
    }

    /// Charges bytes the listing holds, failing once the budget is exceeded.
    /// The charge is cumulative and never released, so it is conservative.
    pub(super) fn charge(&mut self, bytes: usize) -> Result<(), StorageError> {
        self.bytes = self.bytes.saturating_add(bytes);
        if self.bytes > self.max_bytes {
            return Err(listing_limit_exceeded(format!(
                "listing accumulated more than {} bytes of names",
                self.max_bytes
            )));
        }
        Ok(())
    }
}

/// One enumerated directory entry, excluding `.` and `..`.
#[derive(Debug)]
pub(super) struct ListedEntry {
    pub(super) name: String,
    pub(super) directory: bool,
    /// The server's last-write time, when it reported one.
    pub(super) last_write: Option<SystemTime>,
    /// The file's size as enumerated.
    pub(super) size: u64,
}

/// One file a listing walk returned, with its root-relative key.
#[derive(Clone, Debug)]
pub(super) struct ListedFile {
    pub(super) key: String,
    pub(super) last_write: Option<SystemTime>,
    pub(super) size: u64,
}

/// Enumerates single directories for [`walk_listing`].
#[async_trait]
pub(super) trait ListingSource: Sync {
    /// Lists the share-relative `path`, recording each entry in `budget` as
    /// it is enumerated. Returns `None` for a path the listing may skip (see
    /// [`listing_open_failure`]).
    async fn list_directory(
        &self,
        path: &str,
        discovered: bool,
        budget: &mut ListingBudget,
    ) -> Result<Option<Vec<ListedEntry>>, StorageError>;
}

/// Bounds a listing, including any retry, by one overall deadline. Running
/// out of time is not retryable: a listing that cannot finish in time would
/// not finish on a retry either.
pub(super) async fn within_listing_deadline<T>(
    timeout: Duration,
    listing: impl std::future::Future<Output = Result<T, StorageError>>,
) -> Result<T, StorageError> {
    tokio::time::timeout(timeout, listing).await.map_err(|_| {
        remote_error(
            StorageProviderErrorKind::Timeout,
            "list",
            format!(
                "listing did not complete within {timeout:?}; refusing to return a partial listing"
            ),
            false,
        )
    })?
}

/// Runs `attempt` again once if it fails with a retryable error.
pub(super) async fn retry_listing_once<T, F, Fut>(mut attempt: F) -> Result<T, StorageError>
where
    F: FnMut() -> Fut,
    Fut: std::future::Future<Output = Result<T, StorageError>>,
{
    match attempt().await {
        Err(error) if error.is_retryable() => attempt().await,
        other => other,
    }
}

/// Walks the tree under the share-relative `root` within `limits`, returning
/// file keys relative to `root`. Only directories that can hold a key
/// starting with `prefix` are entered, and only such files are returned.
#[cfg(test)]
pub(super) async fn walk_listing<S: ListingSource>(
    source: &S,
    root: String,
    prefix: &str,
    limits: ListingLimits,
) -> Result<Vec<String>, StorageError> {
    Ok(walk_listing_files(source, root, prefix, limits)
        .await?
        .into_iter()
        .map(|file| file.key)
        .collect())
}

/// Walks as [`walk_listing`] does, returning each file's last-write time too.
pub(super) async fn walk_listing_files<S: ListingSource>(
    source: &S,
    root: String,
    prefix: &str,
    limits: ListingLimits,
) -> Result<Vec<ListedFile>, StorageError> {
    let mut budget = ListingBudget::new(limits);
    let mut stack = vec![(String::new(), 0_usize)];
    let mut files = Vec::new();
    while let Some((directory, depth)) = stack.pop() {
        let children = listing_children(&mut budget, source, &root, &directory, prefix).await?;
        for (key, entry) in children {
            if entry.directory {
                check_listing_depth(limits, depth, &key)?;
                stack.push((key, depth + 1));
            } else {
                files.push(ListedFile {
                    key,
                    last_write: entry.last_write,
                    size: entry.size,
                });
            }
        }
    }
    Ok(files)
}

async fn listing_children(
    budget: &mut ListingBudget,
    source: &impl ListingSource,
    root: &str,
    directory: &str,
    prefix: &str,
) -> Result<Vec<(String, ListedEntry)>, StorageError> {
    let path = match (root.is_empty(), directory.is_empty()) {
        (true, _) => directory.to_string(),
        (false, true) => root.to_string(),
        (false, false) => format!("{root}/{directory}"),
    };
    let Some(entries) = source
        .list_directory(&path, !directory.is_empty(), budget)
        .await?
    else {
        return Ok(Vec::new());
    };
    let mut children = Vec::new();
    for mut entry in entries {
        let name = std::mem::take(&mut entry.name);
        let key = if directory.is_empty() {
            name
        } else {
            budget.charge(directory.len() + 1)?;
            format!("{directory}/{name}")
        };
        if !may_hold_prefix(&key, entry.directory, prefix) {
            continue;
        }
        // Unaddressable paths cannot contain an addressable key.
        if validate_blob_key(&key).is_err() || key.contains(':') {
            continue;
        }
        // Temporary upload paths may be longer than their target keys.
        if key.len() > key_byte_limit(&key) {
            return Err(listing_limit_exceeded(format!(
                "listing reached a path longer than {MAX_KEY_BYTES} bytes"
            )));
        }
        children.push((key, entry));
    }
    Ok(children)
}

fn check_listing_depth(
    limits: ListingLimits,
    depth: usize,
    child: &str,
) -> Result<(), StorageError> {
    if depth >= limits.max_depth {
        return Err(listing_limit_exceeded(format!(
            "listing exceeded the maximum directory depth of {} at {child:?}",
            limits.max_depth
        )));
    }
    Ok(())
}

/// Returns up to `limit + 1` keys, using the extra key to detect continuation.
/// Each directory's entries are unsorted on the wire, so read that directory
/// once and sort its children before descending. Order directories by their
/// key plus '/' so e.g. 'a-b' comes before every key below 'a/'.
pub(super) async fn walk_listing_page(
    source: &impl ListingSource,
    root: &str,
    prefix: &str,
    after: &str,
    limit: usize,
    limits: ListingLimits,
) -> Result<Vec<String>, StorageError> {
    let mut budget = ListingBudget::new(limits);
    let mut stack = vec![(String::new(), true, 0_usize)];
    let mut keys = Vec::new();
    while let Some((mut order, directory, depth)) = stack.pop() {
        if !directory {
            keys.push(order);
            if keys.len() > limit {
                break;
            }
            continue;
        }
        if !order.is_empty() {
            order.pop(); // Strip the ordering slash.
            check_listing_depth(limits, depth - 1, &order)?;
        }
        let mut children = listing_children(&mut budget, source, root, &order, prefix)
            .await?
            .into_iter()
            .filter_map(|(mut key, entry)| {
                if entry.directory {
                    key.push('/');
                    // Ancestors of the cursor may still contain later keys.
                    if key.as_str() < after && !after.starts_with(&key) {
                        return None;
                    }
                } else if key.as_str() <= after || is_temp_key(&key) {
                    return None;
                }
                Some((key, entry.directory, depth + 1))
            })
            .collect::<Vec<_>>();
        children.sort_unstable_by(|left, right| right.0.cmp(&left.0));
        stack.extend(children);
    }
    Ok(keys)
}

/// Whether the root-relative `path` can hold keys starting with `prefix`: a
/// file whose key starts with it, or a directory whose keys can. A directory
/// can when its path with a trailing `/` and the prefix agree up to the
/// shorter of the two.
fn may_hold_prefix(path: &str, directory: bool, prefix: &str) -> bool {
    if !directory {
        return path.starts_with(prefix);
    }
    let directory = format!("{path}/");
    directory.starts_with(prefix) || prefix.starts_with(&directory)
}

/// Validates a caller's key: a safe relative key no longer than
/// [`MAX_KEY_BYTES`], whose every component fits [`MAX_NAME_UTF16_UNITS`],
/// and whose name is not a temporary upload name. A key this backend could not
/// list back is never written.
pub(super) fn check_key(key: &str) -> Result<(), StorageError> {
    check_key_within(key, MAX_KEY_BYTES)?;
    if is_temp_key(key) {
        return Err(StorageError::InvalidStorageKey {
            key: key.to_string(),
        });
    }
    Ok(())
}

/// Also refuses `:` in any component: Windows servers, and Samba with
/// `streams_xattr`, treat it as an alternate data stream separator, so `a:b`
/// would open stream `b` of the file `a`.
fn check_key_within(key: &str, max_bytes: usize) -> Result<(), StorageError> {
    validate_blob_key(key)?;
    if key.contains(':')
        || key.len() > max_bytes
        || key
            .split('/')
            .any(|component| component.encode_utf16().count() > MAX_NAME_UTF16_UNITS)
    {
        return Err(StorageError::InvalidStorageKey {
            key: key.to_string(),
        });
    }
    Ok(())
}

/// The longest key a path may have: a temporary upload name may exceed
/// [`MAX_KEY_BYTES`] by its fixed name, for a target key at the limit.
pub(super) fn key_byte_limit(key: &str) -> usize {
    if is_temp_key(key) {
        MAX_KEY_BYTES + TEMP_KEY_EXTRA_BYTES
    } else {
        MAX_KEY_BYTES
    }
}

/// Maps a blob key below the root prefix, after the checks of [`check_key`].
pub(super) fn map_key(root_prefix: Option<&str>, key: &str) -> Result<String, StorageError> {
    check_key_within(key, key_byte_limit(key))?;
    Ok(match root_prefix {
        Some(prefix) => format!("{prefix}/{key}"),
        None => key.to_string(),
    })
}

pub(super) fn listing_limit_exceeded(reason: String) -> StorageError {
    remote_error(
        StorageProviderErrorKind::Protocol,
        "list",
        format!("{reason}; refusing to return a partial listing"),
        false,
    )
}

/// Position and counters in a chain of `list_blobs_page` calls.
#[derive(Debug, Default, PartialEq, Eq)]
pub(super) struct ListingContinuation {
    pub(super) pages: u64,
    pub(super) returned: u64,
    pub(super) after: String,
}

impl ListingContinuation {
    pub(super) fn parse(token: &str) -> Result<Self, StorageError> {
        let invalid = || StorageError::PreconditionFailed {
            key: String::new(),
            condition: "continuation token was not issued by this SMB backend".to_string(),
        };
        let rest = token
            .strip_prefix(CONTINUATION_PREFIX)
            .ok_or_else(invalid)?;
        let mut parts = rest.splitn(3, ':');
        let pages = parts
            .next()
            // A malformed counter returns the invalid continuation error.
            .and_then(|v| v.parse().ok())
            .ok_or_else(invalid)?;
        let returned = parts
            .next()
            // A malformed counter returns the invalid continuation error.
            .and_then(|v| v.parse().ok())
            .ok_or_else(invalid)?;
        let after = parts.next().ok_or_else(invalid)?;
        if after.len() > MAX_KEY_BYTES {
            return Err(invalid());
        }
        let after = after.to_string();
        Ok(Self {
            pages,
            returned,
            after,
        })
    }

    /// The number of the page this position continues to, failing once the
    /// chain has used [`MAX_LISTING_PAGES`].
    pub(super) fn next_page(&self) -> Result<u64, StorageError> {
        let pages = self.pages.saturating_add(1);
        if pages > MAX_LISTING_PAGES {
            return Err(listing_limit_exceeded(format!(
                "paged listing exceeded {MAX_LISTING_PAGES} pages; use list_blobs to list once"
            )));
        }
        Ok(pages)
    }

    pub(super) fn encode(&self) -> String {
        format!(
            "{CONTINUATION_PREFIX}{}:{}:{}",
            self.pages, self.returned, self.after
        )
    }
}

/// A chain fails once it has returned more keys than one listing may
/// enumerate, even if the server adds names between pages.
pub(super) fn finish_listing_page(
    position: &ListingContinuation,
    pages: u64,
    mut keys: Vec<String>,
    limit: usize,
    max_entries: usize,
) -> Result<BlobListPage, StorageError> {
    let more = keys.len() > limit;
    keys.truncate(limit);
    let returned = position.returned.saturating_add(keys.len() as u64);
    if returned > max_entries as u64 {
        return Err(listing_limit_exceeded(format!(
            "paged listing returned more than {max_entries} keys"
        )));
    }
    let next_continuation = keys.last().filter(|_| more).map(|last| {
        ListingContinuation {
            pages,
            returned,
            after: last.clone(),
        }
        .encode()
    });
    Ok(BlobListPage {
        keys,
        next_continuation,
    })
}

pub(super) struct SmbListingSource<'a> {
    pub(super) backend: &'a SmbStorageBackend,
    pub(super) client: &'a Client,
    pub(super) base: UncPath,
    /// Set for a temporary-file sweep: enumeration skips and counts entries
    /// the server reports as reparse points.
    pub(super) sweep: Option<&'a SweepTally<'a>>,
}

#[async_trait]
impl ListingSource for SmbListingSource<'_> {
    async fn list_directory(
        &self,
        directory_path: &str,
        discovered: bool,
        budget: &mut ListingBudget,
    ) -> Result<Option<Vec<ListedEntry>>, StorageError> {
        let target = self.base.clone().with_path(directory_path);
        let resource = match self
            .backend
            .with_timeout(
                "list",
                self.client
                    .create_file(&target, &list_directory_open_args()),
            )
            .await
        {
            Ok(resource) => resource,
            Err(error) => {
                listing_open_failure(directory_path, discovered, error)?;
                return Ok(None);
            }
        };
        let directory = match resource {
            Resource::Directory(directory) => Arc::new(directory),
            other => {
                // Closing an unexpected resource is best-effort cleanup.
                let _ = close_resource(other).await;
                listing_not_directory(directory_path, discovered)?;
                return Ok(None);
            }
        };
        let basic: FileBasicInformation = match self
            .backend
            .with_timeout("list", directory.query_info())
            .await
        {
            Ok(basic) => basic,
            Err(error) => {
                let _ = self.backend.with_timeout("close", directory.close()).await;
                return Err(error);
            }
        };
        if let Err(error) = reject_reparse_point("list", basic.file_attributes.reparse_point()) {
            let _ = self.backend.with_timeout("close", directory.close()).await;
            return Err(error);
        }
        let listed = self.enumerate(&directory, budget).await;
        let closed = self.backend.with_timeout("close", directory.close()).await;
        // Close the handle whether or not enumeration reached a limit; the
        // enumeration error takes precedence over a close error.
        let listed = listed?;
        closed?;
        Ok(Some(listed))
    }
}

impl SmbListingSource<'_> {
    pub(super) async fn enumerate(
        &self,
        directory: &Arc<Directory>,
        budget: &mut ListingBudget,
    ) -> Result<Vec<ListedEntry>, StorageError> {
        let operation_timeout = self.backend.inner.config.operation_timeout;
        let mut entries = self
            .backend
            .with_timeout(
                "list",
                Directory::query::<FileFullDirectoryInformation>(directory, "*"),
            )
            .await?;
        let mut listed = Vec::new();
        loop {
            let entry = tokio::time::timeout(operation_timeout, entries.next())
                .await
                .map_err(|_| {
                    remote_error(
                        StorageProviderErrorKind::Timeout,
                        "list",
                        "operation timed out",
                        true,
                    )
                })?;
            let Some(entry) = entry else {
                break;
            };
            let entry = entry.map_err(|error| map_smb_error("list", error))?;
            let directory = entry.file_attributes.directory();
            let Some(name) = decode_listed_name(entry.file_name.clone()) else {
                // Counted against the limits, but never listed.
                budget.record_entry(&entry.file_name.to_string())?;
                continue;
            };
            if name == "." || name == ".." {
                continue;
            }
            budget.record_entry(&name)?;
            if skip_reparse_listed_entry(entry.file_attributes.reparse_point(), self.sweep) {
                // Never list, enter, or remove anything through a reparse point.
                continue;
            }
            listed.push(ListedEntry {
                name,
                directory,
                last_write: file_time(entry.last_write_time.since_epoch()),
                size: entry.end_of_file,
            });
        }
        Ok(listed)
    }
}

/// Decides whether a listing may skip a directory it could not open.
///
/// Only the configured root may be absent, which lists as empty. A directory
/// that an enumeration reported must open: skipping it would silently return a
/// truncated listing, which callers such as backup pruning would treat as
/// authoritative. This backend never removes directories.
pub(super) fn listing_open_failure(
    directory_path: &str,
    discovered: bool,
    error: StorageError,
) -> Result<(), StorageError> {
    if !discovered && is_not_found(&error) {
        return Ok(());
    }
    if discovered && is_not_found(&error) {
        return Err(incomplete_listing(
            directory_path,
            "was not found when opened",
        ));
    }
    Err(error)
}

/// A listed directory that opens as another resource type fails the listing.
pub(super) fn listing_not_directory(
    directory_path: &str,
    discovered: bool,
) -> Result<(), StorageError> {
    if discovered {
        return Err(incomplete_listing(
            directory_path,
            "did not open as a directory",
        ));
    }
    Ok(())
}

fn incomplete_listing(directory_path: &str, reason: &str) -> StorageError {
    remote_error(
        StorageProviderErrorKind::Protocol,
        "list",
        format!(
            "listing is incomplete: enumerated directory {directory_path:?} {reason}; \
             refusing to return a partial listing"
        ),
        false,
    )
}

/// Validates a listing prefix: the shared rules, and no `:` (see
/// [`check_key_within`]).
pub(super) fn check_listing_prefix(prefix: &str) -> Result<(), StorageError> {
    crate::blob::validate_blob_prefix(prefix)?;
    if prefix.contains(':') {
        return Err(StorageError::InvalidStorageKey {
            key: prefix.to_string(),
        });
    }
    Ok(())
}

/// A listed name, or `None` when it is not valid UTF-16. Such a name cannot
/// be a key, and decoding it lossily could merge distinct names into one key
/// that opens neither file.
pub(super) fn decode_listed_name(name: SizedWideString) -> Option<String> {
    String::try_from(name).ok()
}
