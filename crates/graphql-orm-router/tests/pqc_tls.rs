//! Outbound router TLS clients prefer hybrid post-quantum `X25519MLKEM768`
//! key exchange and fall back cleanly to classical `X25519`.

use std::io::{Read, Write};
use std::net::{Ipv4Addr, SocketAddr, TcpListener};
use std::sync::Arc;
use std::time::Duration;

use graphql_orm_router::{
    AuthenticationProvider, JwksAuthenticationConfig, JwksAuthenticationProvider, RouterConfig,
    StaticSubgraph,
};
use hive_router::ntex;
use rustls::NamedGroup;
use rustls::crypto::{CryptoProvider, SupportedKxGroup};

struct LocalTlsServer {
    port: u16,
    cert_der: Vec<u8>,
    thread: std::thread::JoinHandle<NamedGroup>,
}

impl LocalTlsServer {
    fn spawn_http_ok(server_kx_groups: Vec<&'static dyn SupportedKxGroup>) -> Self {
        let (port, cert_der, server_config, listener) = prepare_server(server_kx_groups, true);
        let thread = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().expect("client connects");
            stream
                .set_read_timeout(Some(Duration::from_secs(5)))
                .expect("read timeout");
            stream
                .set_write_timeout(Some(Duration::from_secs(5)))
                .expect("write timeout");
            let mut connection =
                rustls::ServerConnection::new(server_config).expect("server connection");
            let mut tls = rustls::Stream::new(&mut connection, &mut stream);
            let mut request = Vec::new();
            let mut buf = [0_u8; 1024];
            while !request.windows(4).any(|window| window == b"\r\n\r\n") {
                let count = tls.read(&mut buf).expect("read HTTP request over TLS");
                assert!(count > 0, "unexpected EOF before HTTP request headers");
                request.extend_from_slice(&buf[..count]);
            }
            tls.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok")
                .expect("write HTTP response over TLS");
            tls.flush().expect("flush HTTP response over TLS");
            connection
                .negotiated_key_exchange_group()
                .expect("negotiated key exchange group")
                .name()
        });
        Self {
            port,
            cert_der,
            thread,
        }
    }

    fn spawn_handshake_only(server_kx_groups: Vec<&'static dyn SupportedKxGroup>) -> Self {
        let (port, cert_der, server_config, listener) = prepare_server(server_kx_groups, false);
        let thread = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().expect("router client connects");
            drop(listener);
            stream
                .set_read_timeout(Some(Duration::from_secs(5)))
                .expect("read timeout");
            stream
                .set_write_timeout(Some(Duration::from_secs(5)))
                .expect("write timeout");
            let mut connection =
                rustls::ServerConnection::new(server_config).expect("server connection");
            let mut io_result = Ok((0, 0));
            while connection.is_handshaking() {
                io_result = connection.complete_io(&mut stream);
                if io_result.is_err() {
                    break;
                }
            }
            let _ = stream.flush();
            let negotiated = connection
                .negotiated_key_exchange_group()
                .expect("negotiated key exchange group")
                .name();
            if let Err(error) = io_result
                && let Some(rustls::Error::AlertReceived(alert)) =
                    error.get_ref().and_then(|inner| inner.downcast_ref())
            {
                assert!(
                    matches!(
                        alert,
                        rustls::AlertDescription::BadCertificate
                            | rustls::AlertDescription::UnknownCA
                            | rustls::AlertDescription::CertificateUnknown
                    ),
                    "expected certificate verification alert after key exchange, got {alert:?}"
                );
            }
            negotiated
        });
        Self {
            port,
            cert_der,
            thread,
        }
    }

    fn finish(self) -> NamedGroup {
        self.thread.join().expect("TLS server thread")
    }
}

fn prepare_server(
    server_kx_groups: Vec<&'static dyn SupportedKxGroup>,
    http1_alpn: bool,
) -> (u16, Vec<u8>, Arc<rustls::ServerConfig>, TcpListener) {
    let generated =
        rcgen::generate_simple_self_signed(vec!["127.0.0.1".to_owned()]).expect("test cert");
    let cert_der = generated.cert.der().to_vec();
    let certificate = rustls::pki_types::CertificateDer::from(cert_der.clone());
    let key = rustls::pki_types::PrivateKeyDer::Pkcs8(generated.key_pair.serialize_der().into());
    let provider = CryptoProvider {
        kx_groups: server_kx_groups,
        ..rustls::crypto::aws_lc_rs::default_provider()
    };
    let mut server_config = rustls::ServerConfig::builder_with_provider(Arc::new(provider))
        .with_safe_default_protocol_versions()
        .expect("server protocol versions")
        .with_no_client_auth()
        .with_single_cert(vec![certificate], key)
        .expect("server certificate");
    if http1_alpn {
        server_config.alpn_protocols = vec![b"http/1.1".to_vec()];
    }
    let listener = TcpListener::bind(SocketAddr::from((Ipv4Addr::LOCALHOST, 0))).expect("listener");
    let port = listener.local_addr().expect("address").port();
    (port, cert_der, Arc::new(server_config), listener)
}

#[ntex::test]
async fn router_outbound_reqwest_client_prefers_x25519mlkem768_and_falls_back_to_x25519() {
    hive_router::init_rustls_crypto_provider();

    // Put classical X25519 first on the server with default client-order
    // preference so X25519MLKEM768 is negotiated only when the client prefers
    // it over X25519.
    let pqc_server = LocalTlsServer::spawn_http_ok(vec![
        rustls::crypto::aws_lc_rs::kx_group::X25519,
        rustls::crypto::aws_lc_rs::kx_group::X25519MLKEM768,
    ]);
    let pqc_client = reqwest::Client::builder()
        .no_proxy()
        .add_root_certificate(
            reqwest::Certificate::from_der(&pqc_server.cert_der).expect("root cert"),
        )
        .timeout(Duration::from_secs(5))
        .build()
        .expect("reqwest client");
    let response = pqc_client
        .get(format!("https://127.0.0.1:{}/", pqc_server.port))
        .send()
        .await
        .expect("PQC HTTPS response");
    assert_eq!(response.status(), reqwest::StatusCode::OK);
    assert_eq!(response.text().await.expect("body"), "ok");
    assert_eq!(pqc_server.finish(), NamedGroup::X25519MLKEM768);

    // Classical-only server must still succeed cleanly via X25519 fallback.
    let classical_server =
        LocalTlsServer::spawn_http_ok(vec![rustls::crypto::aws_lc_rs::kx_group::X25519]);
    let classical_client = reqwest::Client::builder()
        .no_proxy()
        .add_root_certificate(
            reqwest::Certificate::from_der(&classical_server.cert_der).expect("root cert"),
        )
        .timeout(Duration::from_secs(5))
        .build()
        .expect("reqwest client");
    let response = classical_client
        .get(format!("https://127.0.0.1:{}/", classical_server.port))
        .send()
        .await
        .expect("classical fallback HTTPS response");
    assert_eq!(response.status(), reqwest::StatusCode::OK);
    assert_eq!(response.text().await.expect("body"), "ok");
    assert_eq!(classical_server.finish(), NamedGroup::X25519);
}

#[ntex::test]
async fn router_schema_and_jwks_clients_prefer_x25519mlkem768_and_fall_back_to_x25519() {
    hive_router::init_rustls_crypto_provider();

    // Schema fetch path (RouterConfig::prepare)
    for (server_groups, expected) in [
        (
            vec![
                rustls::crypto::aws_lc_rs::kx_group::X25519,
                rustls::crypto::aws_lc_rs::kx_group::X25519MLKEM768,
            ],
            NamedGroup::X25519MLKEM768,
        ),
        (
            vec![rustls::crypto::aws_lc_rs::kx_group::X25519],
            NamedGroup::X25519,
        ),
    ] {
        let server = LocalTlsServer::spawn_handshake_only(server_groups);
        let result = RouterConfig::new(SocketAddr::from((Ipv4Addr::LOCALHOST, 0)))
            .allow_anonymous_development(true)
            .with_schema_fetch_timeout(Duration::from_secs(5))
            .with_subgraph(StaticSubgraph::new(
                "values",
                format!("https://127.0.0.1:{}/graphql", server.port),
                format!("https://127.0.0.1:{}/sdl", server.port),
            ))
            .prepare()
            .await;
        assert!(
            result.is_err(),
            "schema client must refuse untrusted self-signed certificate"
        );
        assert_eq!(server.finish(), expected);
    }

    // JWKS fetch path (JwksAuthenticationProvider::initialize)
    for (server_groups, expected) in [
        (
            vec![
                rustls::crypto::aws_lc_rs::kx_group::X25519,
                rustls::crypto::aws_lc_rs::kx_group::X25519MLKEM768,
            ],
            NamedGroup::X25519MLKEM768,
        ),
        (
            vec![rustls::crypto::aws_lc_rs::kx_group::X25519],
            NamedGroup::X25519,
        ),
    ] {
        let server = LocalTlsServer::spawn_handshake_only(server_groups);
        let config = JwksAuthenticationConfig::new(
            format!("https://127.0.0.1:{}/jwks", server.port),
            "https://issuer.test",
            ["graphql-router"],
        )
        .expect("JWKS config")
        .with_request_timeout(Duration::from_secs(5));
        let provider = JwksAuthenticationProvider::new(config).expect("JWKS provider");
        let result = provider.initialize().await;
        assert!(
            result.is_err(),
            "JWKS client must refuse untrusted self-signed certificate"
        );
        assert_eq!(server.finish(), expected);
    }
}

#[test]
fn hive_router_default_rustls_provider_prefers_x25519mlkem768() {
    hive_router::init_rustls_crypto_provider();
    let provider = rustls::crypto::CryptoProvider::get_default()
        .expect("hive_router::init_rustls_crypto_provider installs a default provider");
    assert_eq!(
        provider
            .kx_groups
            .first()
            .expect("default provider has key exchange groups")
            .name(),
        NamedGroup::X25519MLKEM768
    );
}
