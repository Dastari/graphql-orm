//! Keeps `sslmode=verify-ca` working in builds with two rustls providers.

use sqlx::postgres::{PgConnectOptions, PgSslMode};

#[cfg(feature = "postgres-hybrid-tls")]
use rustls::crypto::aws_lc_rs as selected;
#[cfg(not(feature = "postgres-hybrid-tls"))]
use rustls::crypto::ring as selected;

/// Install the provider of this build's PostgreSQL TLS selection as rustls's
/// process-wide default, only for `sslmode=verify-ca` and only if there is none.
///
/// For that mode alone, SQLx verifies certificates with the process-wide
/// provider. rustls installs the only compiled-in provider on first use and
/// panics when there are two, for example when an HTTPS client in the same
/// build brings the other one.
pub(super) fn install_provider(options: &PgConnectOptions) {
    if matches!(options.get_ssl_mode(), PgSslMode::VerifyCa)
        && rustls::crypto::CryptoProvider::get_default().is_none()
    {
        // rustls accepts one installation per process. An error means that the
        // application got there first, and its provider stays.
        let _ = selected::default_provider().install_default();
    }
}
