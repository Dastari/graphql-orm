use std::sync::Arc;

use bytes::Buf;
use futures_util::{
    future::{Either, select},
    stream::{FuturesUnordered, StreamExt},
};
use sha2::{Digest, Sha256};

use super::*;

// Give a slow producer a chance to fill the request, while still sending a
// partial batch when the producer stalls.
const WRITE_BATCH_DELAY: Duration = Duration::from_millis(5);
// Bound per-upload concurrent SMB2 WRITE requests so a single stream can hide
// network RTTs without exhausting the shared transfer limiter or memory budget
// (at most 4 * 1 MiB = 4 MiB of WRITE payloads in flight per upload, plus the
// active coalescing batch, current source frame, and any partial-write
// remainder).
pub(super) const WRITE_PIPELINE_DEPTH: usize = 4;

/// Failure returned by [`write_stream_to_writer`].
#[derive(Debug)]
pub(super) struct WriteStreamError {
    pub(super) error: StorageError,
    /// True when the failed write or any drained sibling hit a retryable
    /// transport/timeout error so the caller must recover the SMB connection.
    pub(super) recover_connection: bool,
}

/// Marks `cancelled_in_flight` if a polled SMB2 WRITE request is dropped before
/// completing, signalling `WriteCleanupGuard::drop` to schedule connection
/// recovery so leaked SMB2 credits cannot starve the shared connection.
struct InFlightWriteGuard<'a> {
    cancelled_in_flight: &'a AtomicBool,
    finished: bool,
}

impl<'a> InFlightWriteGuard<'a> {
    fn new(cancelled_in_flight: &'a AtomicBool) -> Self {
        Self {
            cancelled_in_flight,
            finished: false,
        }
    }

    fn finish(&mut self) {
        self.finished = true;
    }
}

impl Drop for InFlightWriteGuard<'_> {
    fn drop(&mut self) {
        if !self.finished {
            self.cancelled_in_flight.store(true, Ordering::Release);
        }
    }
}

#[async_trait]
pub(super) trait SmbBlockWriter: Send + Sync {
    async fn write_block(&self, bytes: Arc<[u8]>, offset: u64) -> Result<usize, StorageError>;
}

pub(super) struct TimedSmbBlockWriter<'a> {
    pub(super) file: &'a File,
    pub(super) timeout: Duration,
    pub(super) transfer_limit: &'a Semaphore,
}

#[async_trait]
impl SmbBlockWriter for TimedSmbBlockWriter<'_> {
    async fn write_block(&self, bytes: Arc<[u8]>, offset: u64) -> Result<usize, StorageError> {
        // Held for this request only, never while the body is awaited.
        let _permit = self
            .transfer_limit
            .acquire()
            .await
            .map_err(|_| transfer_limiter_closed())?;
        tokio::time::timeout(self.timeout, self.file.write_block_zc(bytes, offset, None))
            .await
            .map_err(|_| {
                remote_error(
                    StorageProviderErrorKind::Timeout,
                    "write",
                    "operation timed out",
                    true,
                )
            })?
            .map_err(|error| map_io_error("write", error))
    }
}

async fn write_batch<W: SmbBlockWriter + ?Sized>(
    writer: &W,
    bytes: Arc<[u8]>,
    mut offset: u64,
    diagnostics: &SmbDiagnosticCounters,
    cancelled_in_flight: &AtomicBool,
) -> Result<u64, StorageError> {
    let total_len = bytes.len();
    let mut written = 0_usize;
    while written < total_len {
        let remaining = total_len - written;
        let payload = if written == 0 {
            Arc::clone(&bytes)
        } else {
            Arc::<[u8]>::from(&bytes[written..])
        };
        diagnostics.write_requests.fetch_add(1, Ordering::Relaxed);
        let mut in_flight = InFlightWriteGuard::new(cancelled_in_flight);
        let result = writer.write_block(payload, offset).await;
        in_flight.finish();
        let count = result?;
        if count == 0 {
            return Err(remote_error(
                StorageProviderErrorKind::Protocol,
                "write",
                "server accepted a zero-length write",
                false,
            ));
        }
        if count > remaining {
            return Err(remote_error(
                StorageProviderErrorKind::Protocol,
                "write",
                "server acknowledged more bytes than requested",
                false,
            ));
        }
        if count < remaining {
            diagnostics
                .partial_write_responses
                .fetch_add(1, Ordering::Relaxed);
        }
        diagnostics
            .bytes_uploaded
            .fetch_add(u64::try_from(count).unwrap_or(u64::MAX), Ordering::Relaxed);
        written = written.checked_add(count).ok_or_else(|| {
            remote_error(
                StorageProviderErrorKind::Protocol,
                "write",
                "write position overflowed",
                false,
            )
        })?;
        offset = offset
            .checked_add(u64::try_from(count).map_err(|_| {
                remote_error(
                    StorageProviderErrorKind::Protocol,
                    "write",
                    "write count exceeded the supported range",
                    false,
                )
            })?)
            .ok_or_else(|| {
                remote_error(
                    StorageProviderErrorKind::Protocol,
                    "write",
                    "remote file offset overflowed",
                    false,
                )
            })?;
    }
    u64::try_from(total_len).map_err(|_| {
        remote_error(
            StorageProviderErrorKind::Protocol,
            "write",
            "write count exceeded the supported range",
            false,
        )
    })
}

/// Waits for remaining in-flight writes on a healthy connection so SMB2
/// credits are returned cleanly and no write races with handle close.
/// Returns `true` when any drained write hit a retryable transport or timeout
/// error (stopping early so the caller can recover the connection).
async fn drain_pending_writes<Fut>(pending: &mut FuturesUnordered<Fut>) -> bool
where
    Fut: std::future::Future<Output = Result<u64, StorageError>>,
{
    while let Some(result) = pending.next().await {
        if let Err(error) = result
            && error.is_retryable()
        {
            return true;
        }
    }
    false
}

pub(super) async fn write_stream_to_writer<W: SmbBlockWriter + ?Sized>(
    writer: &W,
    body: StorageByteStream,
    request_limit: usize,
    pipeline_depth: usize,
    diagnostics: &SmbDiagnosticCounters,
    progress_key: Option<&str>,
    cancelled_in_flight: &AtomicBool,
) -> Result<BlobWriteOutcome, WriteStreamError> {
    if request_limit == 0 {
        return Err(WriteStreamError {
            error: remote_error(
                StorageProviderErrorKind::Protocol,
                "write",
                "negotiated maximum write size is zero",
                false,
            ),
            recover_connection: false,
        });
    }

    let max_in_flight = pipeline_depth.max(1);
    let started = Instant::now();
    let mut next_progress = WRITE_PROGRESS_INTERVAL;
    let mut uploaded_bytes = 0_u64;
    let mut source = body.into_inner().fuse();
    let mut offset = 0_u64;
    let mut hasher = Sha256::new();
    let mut chunk = Bytes::new();
    let mut batch = Vec::new();
    let mut eof = false;
    let mut pending = FuturesUnordered::new();

    let mut record_completed = |batch_len: u64| {
        uploaded_bytes = uploaded_bytes.saturating_add(batch_len);
        if uploaded_bytes >= next_progress {
            tracing::info!(
                target: "graphql_orm_storage::smb",
                event = "upload_progress",
                key = progress_key.unwrap_or("[redacted]"),
                size_bytes = uploaded_bytes,
                elapsed_ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX),
            );
            next_progress = uploaded_bytes.saturating_add(WRITE_PROGRESS_INTERVAL);
        }
    };

    loop {
        while pending.len() >= max_in_flight {
            let completed: Result<u64, StorageError> =
                pending.next().await.expect("non-empty pending writes");
            match completed {
                Ok(batch_len) => record_completed(batch_len),
                Err(error) => {
                    let recover_connection =
                        error.is_retryable() || drain_pending_writes(&mut pending).await;
                    return Err(WriteStreamError {
                        error,
                        recover_connection,
                    });
                }
            }
        }

        while chunk.is_empty() {
            let next_item = if pending.is_empty() {
                source.next().await
            } else {
                let mut reading = std::pin::pin!(source.next());
                loop {
                    if pending.is_empty() {
                        break reading.await;
                    }
                    match select(reading.as_mut(), pending.next()).await {
                        Either::Left((item, _)) => break item,
                        Either::Right((completed, _)) => {
                            match completed.expect("non-empty pending writes") {
                                Ok(batch_len) => record_completed(batch_len),
                                Err(error) => {
                                    let recover_connection = error.is_retryable()
                                        || drain_pending_writes(&mut pending).await;
                                    return Err(WriteStreamError {
                                        error,
                                        recover_connection,
                                    });
                                }
                            }
                        }
                    }
                }
            };
            match next_item {
                Some(Ok(bytes)) => chunk = bytes,
                Some(Err(error)) => {
                    let recover_connection = drain_pending_writes(&mut pending).await;
                    return Err(WriteStreamError {
                        error,
                        recover_connection,
                    });
                }
                None => {
                    eof = true;
                    break;
                }
            }
        }
        if eof {
            break;
        }

        let payload: Arc<[u8]> = if chunk.len() >= request_limit {
            let direct = chunk.split_to(request_limit);
            Arc::from(direct.as_ref())
        } else {
            let deadline = tokio::time::Instant::now() + WRITE_BATCH_DELAY;
            while batch.len() < request_limit {
                let count = chunk.len().min(request_limit - batch.len());
                batch.extend_from_slice(&chunk[..count]);
                chunk.advance(count);
                if batch.len() == request_limit {
                    break;
                }
                let next_item = if pending.is_empty() {
                    tokio::time::timeout_at(deadline, source.next()).await
                } else {
                    let mut waiting =
                        std::pin::pin!(tokio::time::timeout_at(deadline, source.next()));
                    loop {
                        if pending.is_empty() {
                            break waiting.await;
                        }
                        match select(waiting.as_mut(), pending.next()).await {
                            Either::Left((item, _)) => break item,
                            Either::Right((completed, _)) => {
                                match completed.expect("non-empty pending writes") {
                                    Ok(batch_len) => record_completed(batch_len),
                                    Err(error) => {
                                        let recover_connection = error.is_retryable()
                                            || drain_pending_writes(&mut pending).await;
                                        return Err(WriteStreamError {
                                            error,
                                            recover_connection,
                                        });
                                    }
                                }
                            }
                        }
                    }
                };
                match next_item {
                    Ok(Some(Ok(bytes))) => chunk = bytes,
                    Ok(Some(Err(error))) => {
                        let recover_connection = drain_pending_writes(&mut pending).await;
                        return Err(WriteStreamError {
                            error,
                            recover_connection,
                        });
                    }
                    Ok(None) => {
                        eof = true;
                        break;
                    }
                    Err(_) => break,
                }
            }
            let payload = Arc::<[u8]>::from(batch.as_slice());
            batch.clear();
            payload
        };

        let Ok(batch_len) = u64::try_from(payload.len()) else {
            let recover_connection = drain_pending_writes(&mut pending).await;
            return Err(WriteStreamError {
                error: remote_error(
                    StorageProviderErrorKind::Protocol,
                    "write",
                    "write count exceeded the supported range",
                    false,
                ),
                recover_connection,
            });
        };
        let batch_offset = offset;
        let Some(next_offset) = offset.checked_add(batch_len) else {
            let recover_connection = drain_pending_writes(&mut pending).await;
            return Err(WriteStreamError {
                error: remote_error(
                    StorageProviderErrorKind::Protocol,
                    "write",
                    "remote file offset overflowed",
                    false,
                ),
                recover_connection,
            });
        };
        offset = next_offset;
        // Hash in strict stream order before dispatching concurrently.
        hasher.update(&payload);
        pending.push(write_batch(
            writer,
            payload,
            batch_offset,
            diagnostics,
            cancelled_in_flight,
        ));
        if eof {
            break;
        }
    }

    let mut first_error: Option<StorageError> = None;
    let mut recover_connection = false;
    while let Some(result) = pending.next().await {
        match result {
            Ok(batch_len) => record_completed(batch_len),
            Err(error) => {
                let retryable = error.is_retryable();
                if first_error.is_none() {
                    first_error = Some(error);
                }
                if retryable {
                    recover_connection = true;
                    break;
                }
            }
        }
    }
    if let Some(error) = first_error {
        return Err(WriteStreamError {
            error,
            recover_connection,
        });
    }

    Ok(BlobWriteOutcome {
        size_bytes: offset,
        sha256_hex: format!("{:x}", hasher.finalize()),
    })
}

pub(super) fn write_request_payload_limit(max_write_size: u32) -> Result<usize, StorageError> {
    let negotiated = usize::try_from(max_write_size).map_err(|_| {
        remote_error(
            StorageProviderErrorKind::Protocol,
            "connect",
            "negotiated maximum write size is unsupported on this platform",
            false,
        )
    })?;
    if negotiated == 0 {
        return Err(remote_error(
            StorageProviderErrorKind::Protocol,
            "connect",
            "server negotiated a zero maximum write size",
            false,
        ));
    }
    let capped = negotiated.min(CONSERVATIVE_WRITE_REQUEST_CAP);
    Ok(if capped >= SMB2_CREDIT_UNIT {
        capped - (capped % SMB2_CREDIT_UNIT)
    } else {
        capped
    })
}
