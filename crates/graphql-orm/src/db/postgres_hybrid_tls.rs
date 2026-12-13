//! Proof that this build's PostgreSQL connections offer hybrid post-quantum TLS.
//!
//! SQLx picks its TLS provider from its own Cargo features, and `ring` beats
//! aws-lc-rs when a dependency graph enables both. Any crate in the graph can
//! therefore turn the `postgres-hybrid-tls` selection back into classical key
//! exchange without an error. Cargo gives a crate no way to see that at compile
//! time, so this module runs SQLx's own handshake against an in-memory socket
//! and reads the group it offers. The choice is compiled in, so one check
//! covers every connection of the process.

use std::io;
use std::sync::{Arc, Mutex, OnceLock, PoisonError};
use std::task::{Context, Poll};

use futures::FutureExt;
use sqlx::postgres::{PgConnectOptions, PgSslMode};
use sqlx_core::io::ReadBuf;
use sqlx_core::net::tls::{TlsConfig, handshake};
use sqlx_core::net::{Socket, SocketIntoBox};

/// The IANA code point of `X25519MLKEM768`.
const X25519MLKEM768: u16 = 0x11EC;

const CLASSICAL_TLS: &str = "`postgres-hybrid-tls` is enabled, but SQLx does not offer the hybrid \
     post-quantum group X25519MLKEM768 first in this build. Another crate in the dependency graph \
     enables SQLx's `ring` or native TLS feature, such as `sqlx/runtime-tokio-rustls`, and SQLx \
     prefers it over aws-lc-rs. Find it with `cargo tree -e features -i sqlx-core`";

/// Check that SQLx offers hybrid post-quantum key exchange in this build.
///
/// `Database::connect_postgres` and `connect_postgres_with_options` make this
/// check themselves. Call it at startup when the application builds its own
/// `PgPool`: the ORM only logs an error when such a pool is wrapped in
/// `Database`, and reports nothing when it is passed to a query directly.
///
/// The check inspects the TLS `ClientHello` that SQLx produces. It opens no
/// connection and its result is cached. It proves what this client offers, not
/// what a server selects: a server without `X25519MLKEM768` still connects
/// through a classical group.
///
/// # Errors
///
/// Returns `Error::Configuration` when another crate in the dependency graph
/// makes SQLx use a TLS provider that does not offer `X25519MLKEM768` first.
pub fn verify_postgres_hybrid_tls() -> crate::Result<()> {
    static OFFERS_HYBRID: OnceLock<bool> = OnceLock::new();
    if *OFFERS_HYBRID.get_or_init(|| first_key_share(&client_hello()) == Some(X25519MLKEM768)) {
        Ok(())
    } else {
        Err(sqlx::Error::Configuration(CLASSICAL_TLS.into()))
    }
}

/// Refuse a classical build, and keep `sslmode=verify-ca` working when the
/// graph also has rustls `ring`, for example through `mssql-rustls`.
///
/// For that mode alone, SQLx verifies certificates with rustls's process-wide
/// provider. rustls installs the only compiled-in provider on first use and
/// panics when there are two. This installs aws-lc-rs at the same point, and
/// only if the application has not chosen a provider.
pub(super) fn prepare(options: &PgConnectOptions) -> crate::Result<()> {
    verify_postgres_hybrid_tls()?;
    if matches!(options.get_ssl_mode(), PgSslMode::VerifyCa)
        && rustls::crypto::CryptoProvider::get_default().is_none()
    {
        // An error means another thread installed one first, which is as good.
        let _ = rustls::crypto::aws_lc_rs::default_provider().install_default();
    }
    Ok(())
}

/// Log, once, that a host-built pool uses classical key exchange.
pub(super) fn report_host_pool() {
    static REPORTED: OnceLock<()> = OnceLock::new();
    REPORTED.get_or_init(|| {
        if let Err(error) = verify_postgres_hybrid_tls() {
            tracing::error!(%error, "PostgreSQL pool does not use hybrid post-quantum TLS");
        }
    });
}

/// What SQLx sends before it needs an answer: the `ClientHello`.
fn client_hello() -> Vec<u8> {
    let sent = Arc::new(Mutex::new(Vec::new()));
    let config = TlsConfig {
        // Trust settings do not affect the offer, and no server answers here.
        accept_invalid_certs: true,
        accept_invalid_hostnames: true,
        hostname: "localhost",
        root_cert_path: None,
        client_cert_path: None,
        client_key_path: None,
    };
    // The socket never waits, so one poll reaches the end of the stream. The
    // handshake then fails; only the recorded bytes matter.
    let _ = handshake(Recorder(sent.clone()), config, SocketIntoBox).now_or_never();
    let mut sent = sent.lock().unwrap_or_else(PoisonError::into_inner);
    std::mem::take(&mut *sent)
}

/// Records what is written and reports the end of the stream to a reader.
struct Recorder(Arc<Mutex<Vec<u8>>>);

impl Socket for Recorder {
    fn try_read(&mut self, _buf: &mut dyn ReadBuf) -> io::Result<usize> {
        Ok(0)
    }

    fn try_write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .extend_from_slice(buf);
        Ok(buf.len())
    }

    fn poll_read_ready(&mut self, _cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Poll::Ready(Ok(()))
    }

    fn poll_write_ready(&mut self, _cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Poll::Ready(Ok(()))
    }

    fn poll_shutdown(&mut self, _cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Poll::Ready(Ok(()))
    }
}

/// The group of the first key share in a TLS 1.3 `ClientHello` record
/// (RFC 8446, 4.1.2 and 4.2.8). A server can accept a group without another
/// round trip only when the client sent a share for it.
fn first_key_share(record: &[u8]) -> Option<u16> {
    const HANDSHAKE_RECORD: u8 = 22;
    const CLIENT_HELLO: u8 = 1;
    const KEY_SHARE: u16 = 51;

    let mut record = Reader(record);
    if record.u8()? != HANDSHAKE_RECORD {
        return None;
    }
    record.take(2)?; // legacy record version
    let mut message = record.vec16()?;
    if message.u8()? != CLIENT_HELLO {
        return None;
    }
    message.take(3 + 2 + 32)?; // length, legacy version, random
    let session_id = message.u8()?;
    message.take(session_id.into())?;
    message.vec16()?; // cipher suites
    let compression_methods = message.u8()?;
    message.take(compression_methods.into())?;
    let mut extensions = message.vec16()?;
    loop {
        let kind = extensions.u16()?;
        let mut body = extensions.vec16()?;
        if kind == KEY_SHARE {
            return body.vec16()?.u16();
        }
    }
}

/// Reads length-prefixed TLS fields; `None` when the input is too short.
struct Reader<'a>(&'a [u8]);

impl<'a> Reader<'a> {
    fn take(&mut self, len: usize) -> Option<&'a [u8]> {
        let (taken, rest) = self.0.split_at_checked(len)?;
        self.0 = rest;
        Some(taken)
    }

    fn u8(&mut self) -> Option<u8> {
        self.take(1).map(|bytes| bytes[0])
    }

    fn u16(&mut self) -> Option<u16> {
        self.take(2)
            .map(|bytes| u16::from_be_bytes([bytes[0], bytes[1]]))
    }

    fn vec16(&mut self) -> Option<Reader<'a>> {
        let len = self.u16()?;
        self.take(len.into()).map(Reader)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sqlx_sends_a_hybrid_key_share_first() {
        assert_eq!(first_key_share(&client_hello()), Some(X25519MLKEM768));
        verify_postgres_hybrid_tls().unwrap();
    }

    #[test]
    fn incomplete_or_foreign_bytes_are_never_hybrid() {
        let hello = client_hello();
        // The record length covers the whole message, so no prefix parses.
        for end in 0..hello.len() {
            assert_eq!(
                first_key_share(&hello[..end]),
                None,
                "prefix of {end} bytes"
            );
        }
        let mut alert = hello.clone();
        alert[0] = 21;
        assert_eq!(first_key_share(&alert), None);
        let mut server_hello = hello;
        server_hello[5] = 2;
        assert_eq!(first_key_share(&server_hello), None);
    }
}
