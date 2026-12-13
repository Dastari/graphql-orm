//! What PostgreSQL client connections negotiate on the wire, and which servers
//! they refuse.
//!
//! The same contracts run with both TLS selections, so `postgres-hybrid-tls`
//! cannot change certificate, host name or `sslmode` handling. Only the
//! key-exchange group differs. The group is read from the `ServerHello` that
//! passes a recording relay, not from client configuration.

#![cfg(feature = "postgres")]

#[path = "support/owned_postgres.rs"]
mod owned_postgres;

use std::io::{Read, Write};
use std::net::{Shutdown, SocketAddr, TcpListener, TcpStream};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use graphql_orm::PostgresBackend;
use graphql_orm::db::{ConnectionOptions, Database};
use graphql_orm::sqlx::{self, Connection, PgConnection};
use owned_postgres::{OwnedPostgres, POSTGRES_IMAGE};
#[cfg(feature = "postgres-hybrid-tls")]
use rustls::crypto::aws_lc_rs as selected;
#[cfg(not(feature = "postgres-hybrid-tls"))]
use rustls::crypto::ring as selected;
use rustls::{NamedGroup, crypto::CryptoProvider};

type TestResult = Result<(), Box<dyn std::error::Error>>;

/// PostgreSQL 18 is the first release whose `ssl_groups` takes a list of TLS
/// groups, and this image links OpenSSL 3.5, the first with ML-KEM.
const POSTGRES_18_IMAGE: &str =
    "postgres:18-alpine@sha256:160c9d77c84f677c94b26bd4756374f9e5a482a2d225b727776e4d8ad864bf58";

const SECP256R1: u16 = 0x0017;
const X25519: u16 = 0x001D;
const X25519MLKEM768: u16 = 0x11EC;

/// What this build agrees with a server that accepts hybrid and classical groups.
const PREFERRED_GROUP: u16 = if cfg!(feature = "postgres-hybrid-tls") {
    X25519MLKEM768
} else {
    X25519
};

/// Prefers hybrid key exchange. PostgreSQL applies its own order, not the client's.
const HYBRID_SERVER: &[&str] =
    &["ALTER SYSTEM SET ssl_groups = 'X25519MLKEM768:X25519:prime256v1'"];

/// An owned server whose certificate names only `localhost`.
struct TlsPostgres {
    owned: OwnedPostgres,
    directory: PathBuf,
}

impl TlsPostgres {
    async fn start(
        label: &str,
        image: &str,
        settings: &[&str],
    ) -> Result<Self, Box<dyn std::error::Error>> {
        let owned = OwnedPostgres::start_ready(label, image).await?;
        let certificate = rcgen::generate_simple_self_signed(vec!["localhost".to_owned()])?;
        let other = rcgen::generate_simple_self_signed(vec!["localhost".to_owned()])?;
        owned.write_data_file("server.crt", &certificate.cert.pem())?;
        owned.write_data_file("server.key", &certificate.key_pair.serialize_pem())?;
        let directory = std::env::temp_dir().join(format!(
            "graphql-orm-{label}-{}",
            graphql_orm::uuid::Uuid::new_v4().simple()
        ));
        std::fs::create_dir(&directory)?;
        std::fs::write(directory.join("trusted.pem"), certificate.cert.pem())?;
        std::fs::write(directory.join("other.pem"), other.cert.pem())?;
        let server = Self { owned, directory };

        let mut admin = PgConnection::connect(&server.owned.url).await?;
        for setting in settings {
            sqlx::query(setting).execute(&mut admin).await?;
        }
        sqlx::query("ALTER SYSTEM SET ssl = on")
            .execute(&mut admin)
            .await?;
        sqlx::query("SELECT pg_reload_conf()")
            .execute(&mut admin)
            .await?;
        admin.close().await?;
        // The reload reaches new sessions asynchronously.
        let encrypted = format!("{}?sslmode=require", server.owned.url);
        for _ in 0..100 {
            if let Ok(connection) = PgConnection::connect(&encrypted).await {
                connection.close().await?;
                return Ok(server);
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        Err(format!(
            "owned PostgreSQL did not enable TLS: {}",
            server.owned.logs()?
        )
        .into())
    }

    fn port(&self) -> u16 {
        let (_, after_host) = self.owned.url.rsplit_once(':').expect("port in URL");
        let (port, _) = after_host.split_once('/').expect("database in URL");
        port.parse().expect("numeric port")
    }

    /// The server's URL through `host` and `port`, with TLS parameters.
    fn url(&self, host: &str, port: u16, tls: &str) -> String {
        let (server, database) = self.owned.url.rsplit_once('/').expect("database in URL");
        let (credentials, _) = server.rsplit_once('@').expect("credentials in URL");
        format!("{credentials}@{host}:{port}/{database}?{tls}")
    }

    /// TLS parameters that trust the named certificate in the test directory.
    fn trusting(&self, mode: &str, certificate: &str) -> String {
        let path = self.directory.join(certificate);
        format!("sslmode={mode}&sslrootcert={}", path.display())
    }

    /// Connect directly; `Ok` holds the TLS version the server reports.
    async fn connect(&self, host: &str, tls: &str) -> graphql_orm::Result<String> {
        session_tls_version(&self.url(host, self.port(), tls)).await
    }
}

impl Drop for TlsPostgres {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.directory);
    }
}

/// Connect with the ORM and ask the server which TLS version the session uses.
async fn session_tls_version(url: &str) -> graphql_orm::Result<String> {
    let options = ConnectionOptions {
        max_connections: Some(1),
    };
    let database = Database::<PostgresBackend>::connect_postgres_with_options(url, options).await?;
    let version = sqlx::query_scalar(
        "SELECT COALESCE(version, 'plaintext') FROM pg_stat_ssl WHERE pid = pg_backend_pid()",
    )
    .fetch_one(database.pool())
    .await?;
    database.pool().close().await;
    Ok(version)
}

/// Relays one connection to the server and records what the server sends.
struct Recorder {
    port: u16,
    thread: std::thread::JoinHandle<std::io::Result<Vec<u8>>>,
}

impl Recorder {
    fn start(server_port: u16) -> std::io::Result<Self> {
        let listener = TcpListener::bind(("127.0.0.1", 0))?;
        let port = listener.local_addr()?.port();
        let thread = std::thread::spawn(move || {
            let (mut client, _) = listener.accept()?;
            let mut server = TcpStream::connect(SocketAddr::from(([127, 0, 0, 1], server_port)))?;
            let mut recorded = Vec::new();
            let (mut client_reader, mut server_writer) = (client.try_clone()?, server.try_clone()?);
            let upstream = std::thread::spawn(move || {
                let _ = std::io::copy(&mut client_reader, &mut server_writer);
                let _ = server_writer.shutdown(Shutdown::Write);
            });
            let mut buffer = [0; 8192];
            loop {
                let count = match server.read(&mut buffer) {
                    Ok(0) | Err(_) => break,
                    Ok(count) => count,
                };
                recorded.extend_from_slice(&buffer[..count]);
                if client.write_all(&buffer[..count]).is_err() {
                    break;
                }
            }
            let _ = client.shutdown(Shutdown::Both);
            let _ = upstream.join();
            Ok(recorded)
        });
        Ok(Self { port, thread })
    }

    fn finish(self) -> std::io::Result<Vec<u8>> {
        self.thread.join().expect("relay thread")
    }
}

/// Every key-exchange group the server names, in order: a `HelloRetryRequest`
/// group if there is one, then the group of the final `ServerHello`.
fn server_groups(stream: &[u8]) -> Vec<u16> {
    const HANDSHAKE_RECORD: u8 = 22;
    const SERVER_HELLO: u8 = 2;
    const KEY_SHARE: u16 = 51;

    fn u16_at(bytes: &[u8], at: usize) -> usize {
        usize::from(u16::from_be_bytes([bytes[at], bytes[at + 1]]))
    }

    assert_eq!(stream.first(), Some(&b'S'), "the server accepted TLS");
    let mut groups = Vec::new();
    let mut rest = &stream[1..];
    while rest.len() >= 5 {
        let (kind, length) = (rest[0], u16_at(rest, 3));
        let Some(record) = rest.get(5..5 + length) else {
            break;
        };
        rest = &rest[5 + length..];
        if kind != HANDSHAKE_RECORD || record[0] != SERVER_HELLO {
            continue;
        }
        // Header, version, random, session id, cipher suite, compression.
        let hello = &record[4 + 2 + 32..];
        let mut extensions = &hello[1 + usize::from(hello[0]) + 2 + 1..];
        let end = 2 + u16_at(extensions, 0);
        extensions = &extensions[2..end];
        while !extensions.is_empty() {
            let end = 4 + u16_at(extensions, 2);
            if u16_at(extensions, 0) == usize::from(KEY_SHARE) {
                groups.push(u16::from_be_bytes([extensions[4], extensions[5]]));
            }
            extensions = &extensions[end..];
        }
    }
    groups
}

/// Connect through the relay with full verification; return the TLS version
/// and the groups the server named.
async fn negotiate(server: &TlsPostgres) -> Result<(String, Vec<u16>), Box<dyn std::error::Error>> {
    let recorder = Recorder::start(server.port())?;
    let url = server.url(
        "localhost",
        recorder.port,
        &server.trusting("verify-full", "trusted.pem"),
    );
    let version = session_tls_version(&url).await?;
    Ok((version, server_groups(&recorder.finish()?)))
}

fn assert_tls_refusal(result: graphql_orm::Result<String>, expected: &str) {
    let error = result.expect_err("the connection must be refused");
    assert!(
        format!("{error:?}").contains(expected),
        "expected a certificate refusal naming {expected}, got {error:?}"
    );
}

#[tokio::test]
async fn the_wire_carries_the_selected_key_exchange_group() -> TestResult {
    let server = TlsPostgres::start("tls-hybrid", POSTGRES_18_IMAGE, HYBRID_SERVER).await?;
    assert_eq!(
        negotiate(&server).await?,
        ("TLSv1.3".to_owned(), vec![PREFERRED_GROUP])
    );
    Ok(())
}

#[tokio::test]
async fn servers_that_do_not_select_the_hybrid_group_still_connect() -> TestResult {
    // PostgreSQL 17 takes one curve, P-256 by default. Neither selection sends
    // a share for it first, so the server asks for it and the client retries.
    let p256 = TlsPostgres::start("tls-p256", POSTGRES_IMAGE, &[]).await?;
    assert_eq!(
        negotiate(&p256).await?,
        ("TLSv1.3".to_owned(), vec![SECP256R1, SECP256R1])
    );
    drop(p256);

    // PostgreSQL 18 accepts X25519 and P-256 by default. Listing the hybrid group
    // after them is not enough: the server takes the first one both sides offer.
    for (label, settings) in [
        ("tls-default", &[][..]),
        (
            "tls-classical-first",
            &["ALTER SYSTEM SET ssl_groups = 'X25519:X25519MLKEM768'"],
        ),
    ] {
        let classical = TlsPostgres::start(label, POSTGRES_18_IMAGE, settings).await?;
        assert_eq!(
            negotiate(&classical).await?,
            ("TLSv1.3".to_owned(), vec![X25519]),
            "{label}"
        );
    }

    // Both selections keep TLS 1.2, which has no hybrid groups.
    let tls12 = TlsPostgres::start(
        "tls-12",
        POSTGRES_18_IMAGE,
        &["ALTER SYSTEM SET ssl_max_protocol_version = 'TLSv1.2'"],
    )
    .await?;
    let trusted = tls12.trusting("verify-full", "trusted.pem");
    assert_eq!(tls12.connect("localhost", &trusted).await?, "TLSv1.2");
    Ok(())
}

#[tokio::test]
async fn certificate_host_name_and_sslmode_rules_hold() -> TestResult {
    let server = TlsPostgres::start("tls-trust", POSTGRES_18_IMAGE, HYBRID_SERVER).await?;

    // The weaker modes keep their documented meaning.
    for (mode, version) in [
        ("require", "TLSv1.3"),
        ("prefer", "TLSv1.3"),
        ("disable", "plaintext"),
    ] {
        let tls = format!("sslmode={mode}");
        assert_eq!(server.connect("127.0.0.1", &tls).await?, version, "{mode}");
    }

    // `verify-ca` last: it alone needs rustls's process-wide provider, and no
    // other mode installs one. The ORM must then do so, because rustls panics
    // when a build contains two providers and nothing has chosen.
    for mode in ["verify-full", "verify-ca"] {
        assert!(CryptoProvider::get_default().is_none(), "before {mode}");
        let trusted = server.trusting(mode, "trusted.pem");
        assert_eq!(server.connect("localhost", &trusted).await?, "TLSv1.3");
        // Neither the configured certificate nor the public roots vouch for it.
        assert_tls_refusal(
            server
                .connect("localhost", &server.trusting(mode, "other.pem"))
                .await,
            "InvalidCertificate(",
        );
        assert_tls_refusal(
            server
                .connect("localhost", &format!("sslmode={mode}"))
                .await,
            "InvalidCertificate(",
        );
    }
    let installed = CryptoProvider::get_default().expect("installed for verify-ca");
    assert_eq!(
        installed.kx_groups[0].name(),
        NamedGroup::from(PREFERRED_GROUP)
    );

    // A trusted certificate for another name.
    assert_tls_refusal(
        server
            .connect("127.0.0.1", &server.trusting("verify-full", "trusted.pem"))
            .await,
        "InvalidCertificate(NotValidForName",
    );
    Ok(())
}

/// A provider that the application installed stays, and `verify-ca` works with it.
/// A process has one provider for its lifetime, so run this test alone.
#[tokio::test]
#[ignore = "needs a process of its own"]
async fn a_provider_installed_by_the_application_is_kept() -> TestResult {
    let mut provider = selected::default_provider();
    provider.kx_groups = vec![selected::kx_group::SECP384R1];
    provider
        .install_default()
        .expect("nothing installed before");
    let installed = CryptoProvider::get_default().expect("installed");

    let server = TlsPostgres::start("tls-host-provider", POSTGRES_18_IMAGE, HYBRID_SERVER).await?;
    let trusted = server.trusting("verify-ca", "trusted.pem");
    assert_eq!(server.connect("localhost", &trusted).await?, "TLSv1.3");
    assert_tls_refusal(
        server
            .connect("localhost", &server.trusting("verify-ca", "other.pem"))
            .await,
        "InvalidCertificate(",
    );

    let kept = CryptoProvider::get_default().expect("still installed");
    assert!(Arc::ptr_eq(installed, kept));
    Ok(())
}

/// Simulates a dependency graph in which another crate selects SQLx's `ring`
/// provider. Run it with that feature on:
/// `--features postgres-hybrid-tls,sqlx/runtime-tokio-rustls -- --ignored`.
#[cfg(feature = "postgres-hybrid-tls")]
#[tokio::test]
#[ignore = "needs a build in which SQLx also enables ring"]
async fn a_classical_build_is_refused_before_connecting() {
    let error = graphql_orm::db::verify_postgres_hybrid_tls().expect_err("SQLx uses ring");
    assert!(matches!(error, sqlx::Error::Configuration(_)), "{error:?}");

    // A listener that would accept proves that nothing connects.
    let listener = TcpListener::bind(("127.0.0.1", 0)).expect("listener");
    listener.set_nonblocking(true).expect("nonblocking");
    let port = listener.local_addr().expect("address").port();
    for mode in ["disable", "prefer", "require", "verify-ca", "verify-full"] {
        let url = format!("postgres://user:password@127.0.0.1:{port}/app?sslmode={mode}");
        let error = Database::<PostgresBackend>::connect_postgres(&url)
            .await
            .expect_err("the build must be refused");
        assert!(error.to_string().contains("X25519MLKEM768"), "{error}");
    }
    let refused = listener.accept().expect_err("no connection was opened");
    assert_eq!(refused.kind(), std::io::ErrorKind::WouldBlock);
}
