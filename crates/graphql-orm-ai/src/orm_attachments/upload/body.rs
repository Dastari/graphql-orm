use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use futures::StreamExt;
use graphql_orm_storage::{StorageByteStream, StorageError};

/// Counts upload bytes as storage pulls them and ends the body with an error,
/// instead of the chunk that would pass `limit`, so storage never receives
/// more than `limit` bytes. The returned flag records that the limit was hit,
/// whatever error or outcome the store then reports.
pub(super) fn bounded_upload_body(
    body: StorageByteStream,
    limit: u64,
    key: &str,
) -> (StorageByteStream, Arc<AtomicBool>) {
    let exceeded = Arc::new(AtomicBool::new(false));
    let flag = exceeded.clone();
    let key = key.to_owned();
    let size_hint = body.size_hint();
    let bounded = futures::stream::unfold(
        (body.into_inner(), 0_u64, false),
        move |(mut inner, seen, finished)| {
            let flag = flag.clone();
            let key = key.clone();
            async move {
                if finished {
                    return None;
                }
                match inner.next().await? {
                    Ok(chunk) => {
                        let next = u64::try_from(chunk.len())
                            .ok()
                            .and_then(|length| seen.checked_add(length))
                            .filter(|next| *next <= limit);
                        match next {
                            Some(next) => Some((Ok(chunk), (inner, next, false))),
                            None => {
                                flag.store(true, Ordering::SeqCst);
                                Some((
                                    Err(StorageError::PreconditionFailed {
                                        key,
                                        condition: "upload exceeds the ticket byte count"
                                            .to_owned(),
                                    }),
                                    (inner, seen, true),
                                ))
                            }
                        }
                    }
                    Err(error) => Some((Err(error), (inner, seen, true))),
                }
            }
        },
    );
    let bounded = Box::pin(bounded);
    let body = match size_hint {
        Some(size_hint) => StorageByteStream::with_size_hint(bounded, size_hint),
        None => StorageByteStream::new(bounded),
    };
    (body, exceeded)
}
