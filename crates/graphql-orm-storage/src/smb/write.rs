use bytes::Buf;
use sha2::{Digest, Sha256};

use super::*;

// Give a slow producer a chance to fill the request, while still sending a
// partial batch when the producer stalls.
const WRITE_BATCH_DELAY: Duration = Duration::from_millis(5);

#[async_trait]
pub(super) trait SmbBlockWriter: Send + Sync {
    async fn write_block(&self, bytes: &[u8], offset: u64) -> Result<usize, StorageError>;
}

pub(super) struct TimedSmbBlockWriter<'a> {
    pub(super) file: &'a File,
    pub(super) timeout: Duration,
    pub(super) transfer_limit: &'a Semaphore,
}

#[async_trait]
impl SmbBlockWriter for TimedSmbBlockWriter<'_> {
    async fn write_block(&self, bytes: &[u8], offset: u64) -> Result<usize, StorageError> {
        // Held for this request only, never while the body is awaited.
        let _permit = self
            .transfer_limit
            .acquire()
            .await
            .map_err(|_| transfer_limiter_closed())?;
        tokio::time::timeout(self.timeout, self.file.write_block(bytes, offset, None))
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

pub(super) async fn write_stream_to_writer<W: SmbBlockWriter + ?Sized>(
    writer: &W,
    body: StorageByteStream,
    request_limit: usize,
    diagnostics: &SmbDiagnosticCounters,
    progress_key: Option<&str>,
) -> Result<BlobWriteOutcome, StorageError> {
    if request_limit == 0 {
        return Err(remote_error(
            StorageProviderErrorKind::Protocol,
            "write",
            "negotiated maximum write size is zero",
            false,
        ));
    }

    let started = Instant::now();
    let mut next_progress = WRITE_PROGRESS_INTERVAL;
    let mut source = body.into_inner();
    let mut offset = 0_u64;
    let mut hasher = Sha256::new();
    let mut chunk = Bytes::new();
    let mut batch = Vec::new();
    let mut eof = false;
    loop {
        if chunk.is_empty() {
            chunk = match source.next().await {
                Some(item) => item?,
                None => break,
            };
            if chunk.is_empty() {
                continue;
            }
        }

        let direct;
        let request = if chunk.len() >= request_limit {
            // Large source frames can supply a complete request without copying.
            direct = chunk.split_to(request_limit);
            direct.as_ref()
        } else {
            let deadline = tokio::time::Instant::now() + WRITE_BATCH_DELAY;
            while batch.len() < request_limit {
                let count = chunk.len().min(request_limit - batch.len());
                batch.extend_from_slice(&chunk[..count]);
                chunk.advance(count);
                if batch.len() == request_limit {
                    break;
                }
                match tokio::time::timeout_at(deadline, source.next()).await {
                    Ok(Some(item)) => chunk = item?,
                    Ok(None) => {
                        eof = true;
                        break;
                    }
                    Err(_) => break,
                }
            }
            batch.as_slice()
        };
        hasher.update(request);
        let mut written = 0_usize;
        while written < request.len() {
            let request = &request[written..];
            diagnostics.write_requests.fetch_add(1, Ordering::Relaxed);
            let count = writer.write_block(request, offset).await?;
            if count == 0 {
                return Err(remote_error(
                    StorageProviderErrorKind::Protocol,
                    "write",
                    "server accepted a zero-length write",
                    false,
                ));
            }
            if count > request.len() {
                return Err(remote_error(
                    StorageProviderErrorKind::Protocol,
                    "write",
                    "server acknowledged more bytes than requested",
                    false,
                ));
            }
            if count < request.len() {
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
            if offset >= next_progress {
                tracing::info!(
                    target: "graphql_orm_storage::smb",
                    event = "upload_progress",
                    key = progress_key.unwrap_or("[redacted]"),
                    size_bytes = offset,
                    elapsed_ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX),
                );
                next_progress = offset.saturating_add(WRITE_PROGRESS_INTERVAL);
            }
        }
        batch.clear();
        if eof {
            break;
        }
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
