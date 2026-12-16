//! Closes the connection when a request is answered before its body was read.
//!
//! The rule looks at the body alone and not at the kind of answer, so it also
//! holds for answers this crate did not write.

use std::{
    cell::{Cell, RefCell},
    pin::Pin,
    rc::Rc,
    task::{Context, Poll, ready},
};

use futures::Stream;
use hive_router::ntex::{
    http::{self, Payload, Request, error::PayloadError, h1},
    time::{Millis, timeout},
    util::Bytes,
};

/// The most that is read from a body nobody asked for, so that a refused
/// request of ordinary size keeps its connection.
const MAX_DISCARDED_BYTES: usize = 256 * 1024;
/// How long an answer waits for such a body.
const MAX_DISCARD_WAIT: Millis = Millis(1_000);

/// The body of one HTTP/1 request, shared with whatever handles the request.
struct SharedBody {
    payload: RefCell<Option<h1::Payload>>,
    failed: Cell<bool>,
}

/// What a handler gets to read instead of the original body.
struct SharedBodyReader(Rc<SharedBody>);

impl Stream for SharedBodyReader {
    type Item = Result<Bytes, PayloadError>;

    fn poll_next(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        let payload = self.0.payload.borrow();
        let Some(payload) = payload.as_ref() else {
            return Poll::Ready(Some(Err(PayloadError::Incomplete(None))));
        };
        let item = ready!(payload.poll_read(cx));
        if matches!(item, Some(Err(_))) {
            self.0.failed.set(true);
        }
        Poll::Ready(item)
    }
}

/// Watches the body of one request. See [`RequestBody::finish`].
pub(crate) enum RequestBody {
    /// There is no HTTP/1 body to watch.
    None,
    /// The request asked to switch protocols. Without that the connection ends.
    Upgrade,
    Watched(WatchedBody),
}

pub(crate) struct WatchedBody(Rc<SharedBody>);

impl RequestBody {
    pub(crate) fn watch(request: &mut Request) -> Self {
        if request.upgrade() {
            return Self::Upgrade;
        }
        match request.take_payload() {
            Payload::H1(payload) => {
                let body = Rc::new(SharedBody {
                    payload: RefCell::new(Some(payload)),
                    failed: Cell::new(false),
                });
                let reader = SharedBodyReader(body.clone());
                request.replace_payload(Payload::from_stream(reader));
                Self::Watched(WatchedBody(body))
            }
            payload => {
                request.replace_payload(payload);
                Self::None
            }
        }
    }

    /// Ends the body once the request has its answer. Returns `false` if the
    /// connection must close after that answer.
    pub(crate) async fn finish(self, status: http::StatusCode) -> bool {
        match self {
            Self::None => true,
            Self::Upgrade => status == http::StatusCode::SWITCHING_PROTOCOLS,
            Self::Watched(body) => body.finish().await,
        }
    }
}

impl Drop for WatchedBody {
    /// Takes the body away from anything that still holds the request. That
    /// tells the connection that nobody will read the rest.
    fn drop(&mut self) {
        self.0.payload.take();
    }
}

impl WatchedBody {
    async fn finish(self) -> bool {
        let Some(payload) = self.0.payload.take() else {
            return false;
        };
        if self.0.failed.get() {
            return false;
        }
        // ntex 4 also marks a body as ended when reading it failed, so only
        // reading to the end tells the two apart.
        timeout(MAX_DISCARD_WAIT, discard(&payload))
            .await
            .unwrap_or(false)
    }
}

/// Reads up to [`MAX_DISCARDED_BYTES`]. Returns whether the body ended.
async fn discard(payload: &h1::Payload) -> bool {
    let mut discarded = 0;
    while let Some(chunk) = payload.read().await {
        let Ok(chunk) = chunk else {
            return false;
        };
        discarded += chunk.len();
        if discarded > MAX_DISCARDED_BYTES {
            return false;
        }
    }
    true
}
