use super::*;

impl LocalStorageBackend {
    /// One listing page; see [`ListingWalk`].
    pub(super) async fn collect_blob_page(
        &self,
        prefix: &str,
        continuation: Option<String>,
        limit: usize,
    ) -> Result<BlobListPage, StorageError> {
        crate::blob::validate_blob_prefix(prefix)?;
        let prefix = prefix.to_string();
        let (page, work) = self
            .blocking(move |backend| {
                backend.check_root_name(&prefix)?;
                let start_key = listing_start_key(&prefix).to_string();
                let components: Vec<&str> = start_key
                    .split('/')
                    .filter(|name| !name.is_empty())
                    .collect();
                let Some(start) = backend.open_dir_blocking(&components, &prefix)? else {
                    return Ok((BlobListPage::default(), ListingWork::default()));
                };
                let internal = match backend.open_root()? {
                    Some(root) => match root
                        .info(INTERNAL_STORAGE_DIR)
                        .map_err(|source| StorageError::io(root.path(), source))?
                    {
                        Some(info) if info.kind == Kind::Dir => Some(info.identity),
                        _ => None,
                    },
                    None => None,
                };
                ListingWalk {
                    internal,
                    prefix: &prefix,
                    resume: Resume::parse(continuation.as_deref()),
                    limit,
                    work: ListingWork::default(),
                }
                .run(start, start_key.clone())
            })
            .await?;
        #[cfg(test)]
        listing_log::record(&self.root, work);
        #[cfg(not(test))]
        let _ = work;
        Ok(page)
    }
}

/// Directories a listing page may read beyond twice its page size before it
/// returns the keys it has, with a continuation.
const LISTING_SPARE_DIRECTORY_READS: usize = 64;
/// Fewest entries a listing keeps from one directory read.
const LISTING_MIN_BATCH: usize = 32;

/// The work one listing page did.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[cfg_attr(not(test), allow(dead_code))]
pub(crate) struct ListingWork {
    /// Directories read, counting each read of the same directory.
    pub(crate) directory_reads: usize,
    /// Directory entries read across those reads.
    pub(crate) entries_read: usize,
    /// Most entries the walk held at once.
    pub(crate) peak_retained: usize,
}

/// Where a listing continues: after the continuation token of the previous
/// page.
///
/// A token is either the last key a page returned, or, when a page stopped
/// at its work bound after finishing a directory, that directory's key
/// followed by `/`. No key ends in `/`, so the two never collide.
#[derive(Clone, Copy, Debug)]
pub(super) enum Resume<'a> {
    Start,
    /// Every key up to and including this one was listed.
    AfterKey(&'a str),
    /// Every key before this directory, `name/`, and every key below it was
    /// listed.
    AfterDirectory(&'a str),
}

impl<'a> Resume<'a> {
    pub(super) fn parse(token: Option<&'a str>) -> Self {
        match token {
            None => Self::Start,
            Some(token) if token.ends_with('/') => Self::AfterDirectory(token),
            Some(token) => Self::AfterKey(token),
        }
    }

    /// Whether an earlier page covered `key`.
    pub(super) fn passed_key(self, key: &str) -> bool {
        match self {
            Self::Start => false,
            Self::AfterKey(token) => key <= token,
            Self::AfterDirectory(token) => key < token || key.starts_with(token),
        }
    }

    /// Whether an earlier page covered every key below `directory`, a
    /// directory key followed by `/`. Every such key starts with it, so the
    /// subtree was covered when it sorts before the position and does not
    /// contain it, or is the finished directory or below it.
    pub(super) fn passed_directory(self, directory: &str) -> bool {
        let before = |token: &str| directory < token && !token.starts_with(directory);
        match self {
            Self::Start => false,
            Self::AfterKey(token) => before(token),
            Self::AfterDirectory(token) => before(token) || directory.starts_with(token),
        }
    }
}

/// A directory entry a listing may still visit.
struct ListedChild {
    /// The entry's name, followed by `/` for a directory: the order in which
    /// a walk visits siblings so that keys come out in byte order. Every key
    /// below a directory `name` starts with `name/`, so `a-b` (whose bytes
    /// sort below `/`) comes before the keys below `a`.
    order: Vec<u8>,
    name: String,
    key: String,
    is_dir: bool,
}

impl PartialEq for ListedChild {
    fn eq(&self, other: &Self) -> bool {
        self.order == other.order
    }
}

impl Eq for ListedChild {}

impl PartialOrd for ListedChild {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for ListedChild {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        self.order.cmp(&other.order)
    }
}

/// A directory on the listing's current path.
struct ListingFrame {
    dir: Dir,
    /// The directory's key; empty for the root.
    key: String,
    /// The smallest children not yet visited, largest first.
    batch: Vec<ListedChild>,
    /// Whether the directory was read at least once.
    scanned: bool,
    /// Whether `batch` holds every child left to visit.
    complete: bool,
    /// The order of the last child visited; a re-read keeps only later ones.
    floor: Option<Vec<u8>>,
}

impl ListingFrame {
    fn new(dir: Dir, key: String) -> Self {
        Self {
            dir,
            key,
            batch: Vec::new(),
            scanned: false,
            complete: false,
            floor: None,
        }
    }
}

/// One page of a local listing.
///
/// A depth-first walk from the prefix's directory that visits each
/// directory's children in key order, so keys come out in byte order. Every
/// directory is opened relative to its parent's held handle without
/// following links, and links are neither listed nor entered. It resumes at
/// the continuation without revisiting what earlier pages covered: a
/// subtree that sorts entirely before the position is skipped from its
/// parent's entry, without being read, and only the directories on the path
/// to the position are read again.
///
/// Memory is bounded by the page; work is bounded by the page and by the
/// size of the directories it reads:
///
/// - A directory read keeps only the smallest children still to visit, at
///   least the rest of the page plus one and at least [`LISTING_MIN_BATCH`],
///   and reads the directory again for later ones if the page needs them.
///   The walk holds at most that many entries per directory on its path,
///   however large a directory is.
/// - Each read still reads every entry of the directory, since the file
///   system returns entries in no particular order. A page's work therefore
///   grows with the size of the largest directory it reads: a directory with
///   `n` entries costs `n` entries per page that passes through it.
/// - Entry types come from the directory read; no entry is inspected
///   separately except on a file system that does not report types.
/// - After `2 * limit +` [`LISTING_SPARE_DIRECTORY_READS`] directory reads,
///   as when many directories hold no keys, the page ends with the keys it
///   found, possibly none, and a continuation. Every page makes progress.
pub(super) struct ListingWalk<'a> {
    /// The identity of the internal directory, which is never entered under
    /// any name.
    pub(super) internal: Option<(u64, u64)>,
    pub(super) prefix: &'a str,
    pub(super) resume: Resume<'a>,
    pub(super) limit: usize,
    pub(super) work: ListingWork,
}

impl ListingWalk<'_> {
    pub(super) fn run(
        mut self,
        start: Dir,
        start_key: String,
    ) -> Result<(BlobListPage, ListingWork), StorageError> {
        let budget = self
            .limit
            .saturating_mul(2)
            .saturating_add(LISTING_SPARE_DIRECTORY_READS);
        let mut keys: Vec<String> = Vec::new();
        // How far this page got: the last key it listed, or a directory it
        // finished, followed by `/`.
        let mut reached: Option<String> = None;
        let mut next_continuation = None;
        let mut stack = vec![ListingFrame::new(start, start_key)];

        while let Some(frame) = stack.last_mut() {
            if let Some(child) = frame.batch.pop() {
                frame.floor = Some(child.order);
                if child.is_dir {
                    match frame.dir.child_dir(&child.name) {
                        Ok(Some(dir)) => stack.push(ListingFrame::new(dir, child.key)),
                        // Removed, or replaced by a link, since it was read.
                        Ok(None) => {}
                        Err(err) if local_fs::is_refusal(&err) => {}
                        Err(source) => {
                            return Err(StorageError::io(
                                frame.dir.child_path(&child.name),
                                source,
                            ));
                        }
                    }
                } else if keys.len() == self.limit {
                    // Another key exists after a full page.
                    next_continuation = keys.last().cloned();
                    break;
                } else {
                    reached = Some(child.key.clone());
                    keys.push(child.key);
                }
                continue;
            }
            if frame.scanned && frame.complete {
                let finished = stack.pop().expect("a frame");
                reached = Some(format!("{}/", finished.key));
                continue;
            }
            if self.work.directory_reads >= budget && reached.is_some() {
                next_continuation = reached;
                break;
            }
            let keep = (self.limit + 1)
                .saturating_sub(keys.len())
                .max(LISTING_MIN_BATCH);
            self.scan(frame, keep)?;
            let retained = stack.iter().map(|frame| frame.batch.len()).sum();
            self.work.peak_retained = self.work.peak_retained.max(retained);
        }

        Ok((
            BlobListPage {
                keys,
                next_continuation,
            },
            self.work,
        ))
    }

    /// Reads `frame`'s directory, keeping its `keep` smallest children still
    /// to visit.
    fn scan(&mut self, frame: &mut ListingFrame, keep: usize) -> Result<(), StorageError> {
        frame.scanned = true;
        frame.complete = true;
        self.work.directory_reads += 1;
        let mut smallest = std::collections::BinaryHeap::with_capacity(keep.saturating_add(1));
        let mut overflowed = false;
        let mut failure = None;
        let walk = &mut *self;
        let result = frame.dir.for_each_entry(|entry| {
            walk.work.entries_read += 1;
            match walk.child(frame, &entry) {
                Ok(Some(child)) => {
                    smallest.push(child);
                    if smallest.len() > keep {
                        smallest.pop();
                        overflowed = true;
                    }
                }
                Ok(None) => {}
                Err(error) => {
                    failure = Some(error);
                    return Err(std::io::Error::other("listing stopped"));
                }
            }
            Ok(())
        });
        if let Some(error) = failure {
            return Err(error);
        }
        match result {
            Ok(()) => {}
            // Removed since its parent was read: nothing below it is listed.
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
            Err(source) => return Err(StorageError::io(frame.dir.path(), source)),
        }
        frame.complete = !overflowed;
        let mut batch = smallest.into_sorted_vec();
        batch.reverse();
        frame.batch = batch;
        Ok(())
    }

    /// The child `entry` of `frame` when the listing may still visit it.
    ///
    /// Skips links, entries that are neither files nor directories, names
    /// that are not valid keys (with everything below them, since every key
    /// there would contain the same component), temporary upload files, the
    /// internal directory under any name, entries outside the prefix, and
    /// entries an earlier page or read covered.
    fn child(
        &self,
        frame: &ListingFrame,
        entry: &local_fs::Entry,
    ) -> Result<Option<ListedChild>, StorageError> {
        let Some(name) = entry.name.to_str() else {
            return Ok(None);
        };
        if cfg!(windows) && !crate::blob::is_portable_component(name) {
            return Ok(None);
        }
        let is_dir = match entry.kind {
            Kind::Dir => true,
            Kind::File => false,
            Kind::Link | Kind::Other => return Ok(None),
        };
        let mut order = name.as_bytes().to_vec();
        if is_dir {
            order.push(b'/');
        }
        if frame.floor.as_ref().is_some_and(|floor| order <= *floor) {
            return Ok(None);
        }
        let key = if frame.key.is_empty() {
            name.to_string()
        } else {
            format!("{}/{name}", frame.key)
        };
        if validate_blob_key(&key).is_err() {
            return Ok(None);
        }
        if is_dir {
            if !directory_may_match(&key, self.prefix)
                || self.resume.passed_directory(&format!("{key}/"))
            {
                return Ok(None);
            }
            // A root entry that resolves to the internal directory under
            // another name is never entered.
            if frame.key.is_empty()
                && let Some(internal) = self.internal
                && frame
                    .dir
                    .info(name)
                    .map_err(|source| StorageError::io(frame.dir.path(), source))?
                    .is_some_and(|info| info.identity == internal)
            {
                return Ok(None);
            }
        } else if is_temp_file_name(name)
            || !key.starts_with(self.prefix)
            || self.resume.passed_key(&key)
        {
            return Ok(None);
        }
        Ok(Some(ListedChild {
            order,
            name: name.to_string(),
            key,
            is_dir,
        }))
    }
}

/// The key of the directory a listing for `prefix` starts from: the prefix
/// up to its last `/`. Every key the prefix matches lies below it.
pub(super) fn listing_start_key(prefix: &str) -> &str {
    match prefix.rfind('/') {
        Some(index) => &prefix[..index],
        None => "",
    }
}

/// Whether keys below the directory `key` may start with `prefix`.
pub(super) fn directory_may_match(key: &str, prefix: &str) -> bool {
    if key.is_empty() {
        return true;
    }
    let directory = format!("{key}/");
    directory.starts_with(prefix) || prefix.starts_with(&directory)
}

#[cfg(all(test, unix))]
#[test]
fn listing_propagates_directory_identity_errors() {
    let root = tempfile::tempdir().expect("storage root");
    let dir = Dir::open_root(root.path())
        .expect("open root")
        .expect("root");
    let frame = ListingFrame::new(dir, String::new());
    let walk = ListingWalk {
        internal: Some((0, 0)),
        prefix: "",
        resume: Resume::parse(None),
        limit: 1,
        work: ListingWork::default(),
    };
    // Supply a synthetic entry whose name the filesystem cannot stat.
    let entry = local_fs::Entry {
        name: "x".repeat(4096).into(),
        kind: Kind::Dir,
    };
    assert!(matches!(
        walk.child(&frame, &entry),
        Err(StorageError::Io { .. })
    ));
}
