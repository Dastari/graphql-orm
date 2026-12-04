//! Streaming JSON Lines + zstd payload encoding and decoding off async worker threads.

use std::{
    cell::Cell,
    io::{BufRead, BufReader, Cursor, Read, Write},
    sync::{Arc, Mutex, PoisonError, mpsc},
    task::{Poll, Waker},
};

use bytes::Bytes;
use serde::{Serialize, de::DeserializeOwned};

use crate::{
    BackupByteLimit, BackupCapacityLimitKind, BackupCapacityLimits, BackupCompression, BackupError,
    BackupRepository, BackupSnapshotManifest, TableBackupEntry, collect_backup_stream,
    manifest::{decode_window_log, sha256_hex},
};

/// zstd window log of the default compression level for large inputs.
const DEFAULT_ZSTD_WINDOW_LOG: u32 = 21;

/// Encoded database payload blob ready to store in the repository.
pub(crate) struct EncodedPayload {
    pub(crate) bytes: Bytes,
    pub(crate) sha256_hex: String,
    pub(crate) decoded_bytes: u64,
}

/// Runs a CPU-heavy blocking closure off Tokio async worker threads.
///
/// Inside a Tokio runtime this uses `Handle::spawn_blocking`. Outside a Tokio
/// runtime it falls back to a dedicated OS thread so callers on other async
/// executors still never block their polling thread.
pub(crate) async fn run_blocking<F, T>(f: F) -> Result<T, BackupError>
where
    F: FnOnce() -> Result<T, BackupError> + Send + 'static,
    T: Send + 'static,
{
    if let Ok(handle) = tokio::runtime::Handle::try_current() {
        handle
            .spawn_blocking(f)
            .await
            .map_err(|error| BackupError::Compression {
                source: std::io::Error::other(format!("blocking payload task failed: {error}")),
            })?
    } else {
        let (sender, receiver) = mpsc::sync_channel(1);
        let waker: Arc<Mutex<Option<Waker>>> = Arc::new(Mutex::new(None));
        let thread_waker = Arc::clone(&waker);
        std::thread::Builder::new()
            .name("graphql-orm-backup-codec".to_string())
            .spawn(move || {
                let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(f));
                let _ = sender.send(result);
                if let Some(waker) = thread_waker
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .take()
                {
                    waker.wake();
                }
            })
            .map_err(BackupError::compression)?;
        std::future::poll_fn(move |cx| {
            *waker.lock().unwrap_or_else(PoisonError::into_inner) = Some(cx.waker().clone());
            match receiver.try_recv() {
                Ok(Ok(result)) => Poll::Ready(result),
                Ok(Err(_panic)) => Poll::Ready(Err(BackupError::Compression {
                    source: std::io::Error::other("blocking payload thread panicked"),
                })),
                Err(mpsc::TryRecvError::Empty) => Poll::Pending,
                Err(mpsc::TryRecvError::Disconnected) => {
                    Poll::Ready(Err(BackupError::Compression {
                        source: std::io::Error::other("blocking payload thread exited"),
                    }))
                }
            }
        })
        .await
    }
}

pub(crate) fn check_backup_limit(
    limit: BackupByteLimit,
    observed_bytes: u64,
    payload: &str,
    kind: BackupCapacityLimitKind,
) -> Result<(), BackupError> {
    match limit {
        BackupByteLimit::Bytes(limit_bytes) if observed_bytes > limit_bytes => {
            Err(BackupError::BackupCapacityExceeded {
                payload: payload.to_string(),
                limit: kind,
                limit_bytes,
                observed_bytes,
            })
        }
        _ => Ok(()),
    }
}

/// Window log no larger than [`crate::decompress_payload_with_limit`] accepts
/// for `decode_limit`, or `None` to keep the level default.
fn compatible_window_log(decode_limit: BackupByteLimit) -> Option<u32> {
    match decode_limit {
        BackupByteLimit::Bytes(limit) => {
            let accepted = decode_window_log(limit);
            (accepted < DEFAULT_ZSTD_WINDOW_LOG).then_some(accepted)
        }
        BackupByteLimit::Unbounded => None,
    }
}

/// Compressed output that stops growing at the stored-payload limit.
struct LimitedBuffer<'a> {
    bytes: Vec<u8>,
    limit: BackupByteLimit,
    exceeded: &'a Cell<Option<u64>>,
}

impl Write for LimitedBuffer<'_> {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        let next = u64::try_from(self.bytes.len().saturating_add(buf.len())).unwrap_or(u64::MAX);
        if let BackupByteLimit::Bytes(limit) = self.limit
            && next > limit
        {
            self.exceeded.set(Some(next));
            return Err(std::io::Error::other("stored payload limit exceeded"));
        }
        self.bytes.extend_from_slice(buf);
        Ok(buf.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

#[derive(Clone, Copy)]
enum DecodedLimitBreach {
    DecodedPayload {
        limit_bytes: u64,
        observed_bytes: u64,
    },
    Stage {
        limit_bytes: u64,
        observed_bytes: u64,
    },
}

/// Wraps a zstd encoder to count uncompressed JSONL bytes and enforce both the
/// per-payload decoded limit and the aggregate stage limit in a single pass.
struct DecodedLimitWriter<'a, W: Write> {
    inner: W,
    table_decoded: u64,
    stage_decoded: u64,
    decompressed_limit: BackupByteLimit,
    stage_limit: BackupByteLimit,
    breach: &'a Cell<Option<DecodedLimitBreach>>,
}

impl<W: Write> Write for DecodedLimitWriter<'_, W> {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        let len = u64::try_from(buf.len()).unwrap_or(u64::MAX);
        let next_table = self.table_decoded.saturating_add(len);
        if let BackupByteLimit::Bytes(limit_bytes) = self.decompressed_limit
            && next_table > limit_bytes
        {
            self.breach.set(Some(DecodedLimitBreach::DecodedPayload {
                limit_bytes,
                observed_bytes: next_table,
            }));
            return Err(std::io::Error::other("decoded payload limit exceeded"));
        }
        let next_stage = self.stage_decoded.saturating_add(len);
        if let BackupByteLimit::Bytes(limit_bytes) = self.stage_limit
            && next_stage > limit_bytes
        {
            self.breach.set(Some(DecodedLimitBreach::Stage {
                limit_bytes,
                observed_bytes: next_stage,
            }));
            return Err(std::io::Error::other("stage decoded limit exceeded"));
        }
        let written = self.inner.write(buf)?;
        let written_u64 = u64::try_from(written).unwrap_or(u64::MAX);
        self.table_decoded = self.table_decoded.saturating_add(written_u64);
        self.stage_decoded = self.stage_decoded.saturating_add(written_u64);
        Ok(written)
    }

    fn flush(&mut self) -> std::io::Result<()> {
        self.inner.flush()
    }
}

/// Serializes and zstd-compresses `entries` in a single pass off Tokio worker
/// threads, enforcing decoded payload, aggregate stage, and stored payload
/// limits while streaming through `zstd::stream::Encoder`.
pub(crate) async fn encode_jsonl_entries<T>(
    entries: Vec<T>,
    content_key: String,
    stage_name: String,
    limits: BackupCapacityLimits,
    stage_decoded_so_far: u64,
) -> Result<EncodedPayload, BackupError>
where
    T: Serialize + Send + 'static,
{
    run_blocking(move || {
        encode_jsonl_entries_sync(
            &entries,
            &content_key,
            &stage_name,
            limits,
            stage_decoded_so_far,
        )
    })
    .await
}

fn encode_jsonl_entries_sync<T>(
    entries: &[T],
    content_key: &str,
    stage_name: &str,
    limits: BackupCapacityLimits,
    stage_decoded_so_far: u64,
) -> Result<EncodedPayload, BackupError>
where
    T: Serialize,
{
    let remaining_stage = match limits.stage_bytes {
        BackupByteLimit::Bytes(stage) => {
            BackupByteLimit::Bytes(stage.saturating_sub(stage_decoded_so_far))
        }
        BackupByteLimit::Unbounded => BackupByteLimit::Unbounded,
    };
    let decode_limit = limits.decompressed_bytes.min(remaining_stage);
    let stored_exceeded = Cell::new(None);
    let decoded_breach = Cell::new(None);
    let output = LimitedBuffer {
        bytes: Vec::new(),
        limit: limits.buffered_bytes,
        exceeded: &stored_exceeded,
    };

    let encoded = (|| -> Result<(Vec<u8>, u64), BackupError> {
        let mut encoder =
            zstd::stream::Encoder::new(output, 0).map_err(BackupError::compression)?;
        if let Some(window_log) = compatible_window_log(decode_limit) {
            encoder
                .window_log(window_log)
                .map_err(BackupError::compression)?;
        }
        let mut writer = DecodedLimitWriter {
            inner: encoder,
            table_decoded: 0,
            stage_decoded: stage_decoded_so_far,
            decompressed_limit: limits.decompressed_bytes,
            stage_limit: limits.stage_bytes,
            breach: &decoded_breach,
        };
        for entry in entries {
            serde_json::to_writer(&mut writer, entry)?;
            writer.write_all(b"\n").map_err(BackupError::compression)?;
        }
        let decoded_bytes = writer.table_decoded;
        let buffer = writer.inner.finish().map_err(BackupError::compression)?;
        Ok((buffer.bytes, decoded_bytes))
    })();

    if let Some(breach) = decoded_breach.get() {
        return match breach {
            DecodedLimitBreach::DecodedPayload {
                limit_bytes,
                observed_bytes,
            } => Err(BackupError::BackupCapacityExceeded {
                payload: content_key.to_string(),
                limit: BackupCapacityLimitKind::DecodedPayload,
                limit_bytes,
                observed_bytes,
            }),
            DecodedLimitBreach::Stage {
                limit_bytes,
                observed_bytes,
            } => Err(BackupError::BackupCapacityExceeded {
                payload: stage_name.to_string(),
                limit: BackupCapacityLimitKind::Stage,
                limit_bytes,
                observed_bytes,
            }),
        };
    }
    if let Some(observed) = stored_exceeded.get() {
        check_backup_limit(
            limits.buffered_bytes,
            observed,
            content_key,
            BackupCapacityLimitKind::StoredPayload,
        )?;
    }

    let (bytes, decoded_bytes) = encoded?;
    let sha256 = sha256_hex(&bytes);
    Ok(EncodedPayload {
        bytes: Bytes::from(bytes),
        sha256_hex: sha256,
        decoded_bytes,
    })
}

/// Reader wrapper that enforces a decoded byte ceiling before yielding bytes.
struct LimitedReader<R> {
    inner: R,
    read_bytes: u64,
    limit: BackupByteLimit,
    limit_exceeded: Option<u64>,
}

impl<R: Read> LimitedReader<R> {
    fn new(inner: R, limit: BackupByteLimit) -> Self {
        Self {
            inner,
            read_bytes: 0,
            limit,
            limit_exceeded: None,
        }
    }
}

impl<R: Read> Read for LimitedReader<R> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        if buf.is_empty() {
            return Ok(0);
        }
        let max_len = match self.limit {
            BackupByteLimit::Bytes(limit_bytes) => {
                let remaining = limit_bytes.saturating_sub(self.read_bytes);
                usize::try_from(remaining.saturating_add(1))
                    .unwrap_or(usize::MAX)
                    .min(buf.len())
            }
            BackupByteLimit::Unbounded => buf.len(),
        };
        let count = self.inner.read(&mut buf[..max_len])?;
        if count == 0 {
            return Ok(0);
        }
        let Some(next) = self.read_bytes.checked_add(count as u64) else {
            self.limit_exceeded = Some(u64::MAX);
            return Err(std::io::Error::other("decoded payload byte count overflow"));
        };
        if let BackupByteLimit::Bytes(limit_bytes) = self.limit
            && next > limit_bytes
        {
            self.limit_exceeded = Some(limit_bytes);
            return Err(std::io::Error::other("decoded payload limit exceeded"));
        }
        self.read_bytes = next;
        Ok(count)
    }
}

fn parse_jsonl_reader<T, R>(reader: R, limit: BackupByteLimit) -> Result<(Vec<T>, u64), BackupError>
where
    T: DeserializeOwned,
    R: Read,
{
    let mut buffered = BufReader::new(LimitedReader::new(reader, limit));
    let mut entries = Vec::new();
    let mut line = Vec::new();
    loop {
        line.clear();
        match buffered.read_until(b'\n', &mut line) {
            Ok(0) => break,
            Ok(_) => {
                if line.last() == Some(&b'\n') {
                    line.pop();
                }
                if line.is_empty() {
                    continue;
                }
                entries.push(serde_json::from_slice(&line)?);
            }
            Err(error) => {
                if let Some(limit_bytes) = buffered.get_ref().limit_exceeded {
                    return Err(BackupError::CapacityExceeded { limit_bytes });
                }
                return Err(BackupError::compression(error));
            }
        }
    }
    let decoded_bytes = buffered.get_ref().read_bytes;
    Ok((entries, decoded_bytes))
}

fn verify_and_decode_jsonl_sync<T>(
    stored: Bytes,
    content_key: &str,
    expected_sha256: &str,
    compression: &BackupCompression,
    decode_limit: BackupByteLimit,
) -> Result<(Vec<T>, u64), BackupError>
where
    T: DeserializeOwned,
{
    // Verify the exact bytes being decoded before invoking any decompressor or parser.
    let actual = sha256_hex(&stored);
    if actual != expected_sha256 {
        return Err(BackupError::ChecksumMismatch {
            key: content_key.to_string(),
            expected: expected_sha256.to_string(),
            actual,
        });
    }
    match compression {
        BackupCompression::None => {
            decode_limit.check(stored.len() as u64)?;
            parse_jsonl_reader(Cursor::new(stored.as_ref()), decode_limit)
        }
        BackupCompression::Zstd => {
            let mut decoder = zstd::stream::read::Decoder::with_buffer(stored.as_ref())
                .map_err(BackupError::compression)?;
            if let BackupByteLimit::Bytes(limit_bytes) = decode_limit {
                decoder
                    .window_log_max(decode_window_log(limit_bytes))
                    .map_err(BackupError::compression)?;
            }
            parse_jsonl_reader(decoder, decode_limit)
        }
    }
}

/// Downloads a database table or change payload, verifies its SHA-256 digest,
/// and streams decompression + line-by-line JSONL parsing off Tokio worker
/// threads without buffering the entire decompressed payload in memory.
pub(crate) async fn load_jsonl_entries<T>(
    repository: &dyn BackupRepository,
    manifest: &BackupSnapshotManifest,
    entry: &TableBackupEntry,
    stage_bytes: &mut u64,
) -> Result<Vec<T>, BackupError>
where
    T: DeserializeOwned + Send + 'static,
{
    if manifest.database.export_format != crate::DATABASE_EXPORT_FORMAT {
        return Err(BackupError::UnsupportedOperation {
            operation: format!("database export format {}", manifest.database.export_format),
        });
    }

    let limits = repository.capacity_limits();
    let stored = collect_backup_stream(
        repository.get_blob_stream(&entry.content_key).await?,
        limits.buffered_bytes,
    )
    .await?;
    let remaining_stage = limits.stage_bytes.remaining(*stage_bytes)?;
    let decode_limit = limits.decompressed_bytes.min(remaining_stage);
    let content_key = entry.content_key.clone();
    let expected_sha256 = entry.sha256_hex.clone();
    let compression = manifest.database.compression.clone();

    let (entries, decoded_bytes) = run_blocking(move || {
        verify_and_decode_jsonl_sync::<T>(
            stored,
            &content_key,
            &expected_sha256,
            &compression,
            decode_limit,
        )
    })
    .await?;

    *stage_bytes = stage_bytes
        .checked_add(decoded_bytes)
        .ok_or(BackupError::CapacityExceeded {
            limit_bytes: u64::MAX,
        })?;
    limits.stage_bytes.check(*stage_bytes)?;
    // The sealed manifest states how many rows or changes this payload
    // holds; a payload with another count is not the one it describes.
    if entries.len() as u64 != entry.row_count {
        return Err(BackupError::InvalidManifestEntry {
            snapshot_id: manifest.snapshot_id,
            reason: format!(
                "payload for table {} holds {} entries, not the {} its entry states",
                entry.table_name,
                entries.len(),
                entry.row_count
            ),
        });
    }
    Ok(entries)
}

#[cfg(test)]
mod tests {
    use std::thread::ThreadId;

    use serde::{Deserialize, Deserializer, Serializer};

    use super::*;

    struct ThreadRecordingRow {
        id: u32,
        threads: Arc<Mutex<Vec<ThreadId>>>,
    }

    impl Serialize for ThreadRecordingRow {
        fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
            self.threads
                .lock()
                .expect("threads")
                .push(std::thread::current().id());
            self.id.serialize(serializer)
        }
    }

    static RECORDED_DECODE_THREADS: Mutex<Vec<ThreadId>> = Mutex::new(Vec::new());

    struct ThreadRecordingDecoded(u32);

    impl<'de> Deserialize<'de> for ThreadRecordingDecoded {
        fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
            RECORDED_DECODE_THREADS
                .lock()
                .expect("decode threads")
                .push(std::thread::current().id());
            u32::deserialize(deserializer).map(Self)
        }
    }

    /// Proves both single-pass JSONL+zstd encoding and streaming zstd+JSONL
    /// decoding execute off the Tokio async worker thread.
    #[tokio::test(flavor = "current_thread")]
    async fn payload_encode_and_decode_run_off_tokio_worker_thread() {
        let worker_thread = std::thread::current().id();
        let encode_threads = Arc::new(Mutex::new(Vec::new()));
        let rows = (0..16_u32)
            .map(|id| ThreadRecordingRow {
                id,
                threads: Arc::clone(&encode_threads),
            })
            .collect::<Vec<_>>();

        let encoded = encode_jsonl_entries(
            rows,
            "snapshots/test/database/tables/items.jsonl.zst".to_string(),
            "snapshots/test/database".to_string(),
            BackupCapacityLimits::default(),
            0,
        )
        .await
        .expect("encode payload");

        let recorded_encode = encode_threads.lock().expect("encode threads").clone();
        assert_eq!(
            recorded_encode.len(),
            16,
            "single pass serializes each row once"
        );
        assert!(
            recorded_encode.iter().all(|id| *id != worker_thread),
            "encoding must run off the Tokio worker thread ({worker_thread:?}), saw {recorded_encode:?}"
        );

        RECORDED_DECODE_THREADS
            .lock()
            .expect("decode threads")
            .clear();
        let bytes = encoded.bytes.clone();
        let sha = encoded.sha256_hex.clone();
        let (decoded, decoded_len) = run_blocking(move || {
            verify_and_decode_jsonl_sync::<ThreadRecordingDecoded>(
                bytes,
                "snapshots/test/database/tables/items.jsonl.zst",
                &sha,
                &BackupCompression::Zstd,
                BackupCapacityLimits::default().decompressed_bytes,
            )
        })
        .await
        .expect("decode payload");
        assert_eq!(decoded_len, encoded.decoded_bytes);
        assert_eq!(
            decoded.into_iter().map(|row| row.0).collect::<Vec<_>>(),
            (0..16_u32).collect::<Vec<_>>()
        );
        let recorded_decode = RECORDED_DECODE_THREADS
            .lock()
            .expect("decode threads")
            .clone();
        assert_eq!(recorded_decode.len(), 16);
        assert!(
            recorded_decode.iter().all(|id| *id != worker_thread),
            "decoding must run off the Tokio worker thread ({worker_thread:?}), saw {recorded_decode:?}"
        );
    }

    #[test]
    fn limited_reader_stops_at_exact_decoded_boundary() {
        let jsonl = b"1\n2\n\n3";
        let mut encoder = zstd::stream::write::Encoder::new(Vec::new(), 0).expect("encoder");
        encoder.window_log(10).expect("1 KiB history window");
        encoder.write_all(jsonl).expect("compress");
        let compressed = encoder.finish().expect("finish");
        let sha = sha256_hex(&compressed);

        let (parsed, decoded) = verify_and_decode_jsonl_sync::<u32>(
            Bytes::from(compressed.clone()),
            "k",
            &sha,
            &BackupCompression::Zstd,
            BackupByteLimit::Bytes(jsonl.len() as u64),
        )
        .expect("exact boundary succeeds");
        assert_eq!(parsed, vec![1, 2, 3]);
        assert_eq!(decoded, jsonl.len() as u64);

        let err = verify_and_decode_jsonl_sync::<u32>(
            Bytes::from(compressed),
            "k",
            &sha,
            &BackupCompression::Zstd,
            BackupByteLimit::Bytes(jsonl.len() as u64 - 1),
        )
        .expect_err("one byte over fails");
        assert!(matches!(
            err,
            BackupError::CapacityExceeded { limit_bytes } if limit_bytes == jsonl.len() as u64 - 1
        ));
    }
}
