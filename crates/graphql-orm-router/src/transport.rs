//! Transport settings shared by the public and administrative listeners.
//!
//! The router builds its own Ntex servers instead of using the engine's entry
//! point, so Ntex's own defaults apply here. Ntex 4 changed several of them.
//! Every setting that Ntex 4 changed is pinned to the value the router used
//! before, so an engine upgrade never moves a limit, timeout, or watermark.

use std::{
    future::{Future as _, poll_fn},
    pin::pin,
    task::Poll,
};

use hive_router::ntex::{
    self, Middleware, SharedCfg,
    http::HttpServiceConfig,
    io::IoConfig,
    server::{Affinity, LoadBalancing},
    service::{Ctx, Service},
    time::Seconds,
    web::{self, DefaultError, WebError, WebRequest, WebResponse},
};

/// Read and write high watermark of every accepted connection: one 16 KiB
/// Ntex page. Ntex 4 raised the defaults to 32 KiB (read) and 64 KiB (write).
/// Keeping one page keeps how much a connection buffers before a writer that
/// waits for the socket, such as the engine's WebSocket handler, pauses. The
/// WebSocket gateway bounds unsent results with its own per-connection result
/// budget, not with this watermark.
const IO_BACKPRESSURE_BYTES: usize = 16 * 1024 - 24;

/// The request line shares the parse buffer of the whole request head.
/// Ntex 4 added a separate 16 KiB default that would refuse long `GET` URLs
/// with `414` before the configured header limit applies.
const MAX_REQUEST_HEAD_BYTES: usize = 64 * 1024;

/// Seconds within which a client has to send more of a request head, the longest
/// one may take, and the bytes that extend the deadline. Ntex 3 checked its
/// default of one second on a coarse timer, so a pause could last up to two.
/// Ntex 4 is exact, and one second is about what resending a lost packet takes.
const HEAD_READ_RATE: (Seconds, Seconds, u32) = (Seconds(2), Seconds(16), 256);

/// Worker threads are not pinned to CPU cores. Ntex 4 pins them by default,
/// ignoring container CPU quotas.
pub(crate) const AFFINITY: Affinity = Affinity::Disabled;

/// New connections go to the workers in turn, as before Ntex 4.
pub(crate) const LOAD_BALANCING: LoadBalancing = LoadBalancing::RoundRobin;

/// Connection settings for one listener.
pub(crate) fn listener_config(name: &'static str) -> SharedCfg {
    SharedCfg::new(name)
        .add(
            IoConfig::new()
                .set_read_backpressure(IO_BACKPRESSURE_BYTES)
                .set_write_backpressure(IO_BACKPRESSURE_BYTES),
        )
        .add(
            HttpServiceConfig::new()
                .set_max_buf_size(MAX_REQUEST_HEAD_BYTES)
                .set_max_start_line_size(MAX_REQUEST_HEAD_BYTES)
                .set_headers_read_rate(HEAD_READ_RATE.0, HEAD_READ_RATE.1, HEAD_READ_RATE.2)
                // Ntex 4 closes a connection whose response stays blocked for
                // ten seconds. Byte routes have their own idle timeout and
                // deadline, which must stay the ones that end a slow download.
                .set_write_timeout(Seconds::ZERO)
                // A client that closes its side of the connection is gone.
                // See `DisconnectGuard` for the requests still being handled.
                .set_half_close(false)
                // Byte-route prefixes are matched against, and refused on, the
                // target exactly as the client sent it.
                .set_request_target_normalization(false),
        )
        .into()
}

/// Outermost middleware that cancels a request whose client has gone.
///
/// Ntex 3 dropped the running handler when the peer closed the connection, so
/// an abandoned operation stopped its subgraph requests. Ntex 4 only records
/// the end of input, and otherwise detaches the handler to run to completion.
/// Dropping the handler here restores the earlier behaviour. The connection
/// task is woken for the end of input and polls this future with it, so no
/// timer is needed.
///
/// No request is exempt. A request header such as `Upgrade` must not decide
/// this, and a WebSocket needs no exemption because its dispatcher runs on a
/// task of its own.
pub(crate) struct DisconnectGuard;

impl<S, St> Middleware<S, St> for DisconnectGuard {
    type Service = DisconnectGuardService<S>;

    fn create(&self, _: &St, service: S) -> Self::Service {
        DisconnectGuardService { service }
    }
}

pub(crate) struct DisconnectGuardService<S> {
    service: S,
}

/// The client is gone, so this response is never delivered.
#[derive(Debug, thiserror::Error)]
#[error("client disconnected")]
struct ClientDisconnected;

impl<St> web::WebResponseError<St, DefaultError> for ClientDisconnected {
    fn error_response(&self, _: &St) -> web::HttpResponse {
        web::HttpResponse::BadRequest().build()
    }
}

impl<S, St> Service<St, WebRequest<()>> for DisconnectGuardService<S>
where
    St: web::State<Error = DefaultError>,
    S: Service<St, WebRequest<()>, Res = WebResponse, Error = WebError<St, DefaultError>>,
{
    type Res = WebResponse;
    type Error = S::Error;

    ntex::forward_bind!(St, service);
    ntex::forward_ready!(St, service);
    ntex::forward_shutdown!(St, service);

    async fn call(
        &self,
        request: WebRequest<()>,
        ctx: Ctx<'_, Self, St>,
    ) -> Result<Self::Res, Self::Error> {
        // Only a request that no connection carries has none.
        let Some(connection) = request.io().cloned() else {
            return ctx.call(&self.service, request).await;
        };
        let mut handler = pin!(ctx.call(&self.service, request));
        poll_fn(|cx| {
            if let Poll::Ready(result) = handler.as_mut().poll(cx) {
                return Poll::Ready(result);
            }
            if connection.is_read_eof() || connection.is_closed() {
                connection.terminate();
                return Poll::Ready(Err(WebError::from_err(ClientDisconnected)));
            }
            Poll::Pending
        })
        .await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The values Ntex 3 used. The HTTP settings have no public accessors, so
    /// their debug form is compared.
    #[test]
    fn listeners_keep_the_connection_settings_of_ntex_3() {
        let shared = listener_config("test");
        let io = shared.get::<IoConfig>();
        assert_eq!(io.read_backpressure(), 16 * 1024 - 24);
        assert_eq!(io.write_backpressure(), 16 * 1024 - 24);
        assert_eq!(io.shutdown_timeout(), Seconds(1));
        assert!(io.frame_read_rate().is_none());

        let http = format!("{:?}", *shared.get::<HttpServiceConfig>());
        for expected in [
            "max_buf_size: 65536",
            "max_start_line_size: 65536",
            "write_timeout: Seconds(0)",
            "half_close: false",
            "normalize_target: false",
            "keep_alive: Seconds(5)",
            "ws_deflate: None",
            "headers_read_rate: Some(FrameReadRate { timeout: Seconds(2), max_timeout: Seconds(16), rate: 256 })",
        ] {
            assert!(http.contains(expected), "{expected} in {http}");
        }
        assert!(matches!(AFFINITY, Affinity::Disabled));
        assert!(matches!(LOAD_BALANCING, LoadBalancing::RoundRobin));
    }
}
