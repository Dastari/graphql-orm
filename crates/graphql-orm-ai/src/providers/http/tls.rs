//! Compile-time TLS stack selection and ring client configuration for HTTP
//! provider adapters.

#[cfg(feature = "provider-tls-ring")]
use crate::ProviderError;

#[cfg(any(
    all(feature = "provider-tls-aws-lc", feature = "provider-tls-ring"),
    all(feature = "provider-tls-aws-lc", feature = "provider-tls-native"),
    all(feature = "provider-tls-ring", feature = "provider-tls-native"),
))]
compile_error!(
    "graphql-orm-ai provider adapters require exactly one TLS feature: \
     provider-tls-aws-lc, provider-tls-ring or provider-tls-native"
);

#[cfg(not(any(
    feature = "provider-tls-aws-lc",
    feature = "provider-tls-ring",
    feature = "provider-tls-native",
)))]
compile_error!(
    "graphql-orm-ai provider adapters (`provider-*-core` features) require one TLS feature: \
     provider-tls-aws-lc, provider-tls-ring or provider-tls-native"
);

#[cfg(feature = "provider-tls-ring")]
pub(super) fn ring_client_config() -> Result<rustls::ClientConfig, ProviderError> {
    use rustls_platform_verifier::BuilderVerifierExt;

    let unavailable = || {
        ProviderError::InvalidConfiguration("provider TLS configuration is unavailable".to_owned())
    };
    let provider = std::sync::Arc::new(rustls::crypto::ring::default_provider());
    let mut config = rustls::ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .map_err(|_| unavailable())?
        .with_platform_verifier()
        .map_err(|_| unavailable())?
        .with_no_client_auth();
    config.alpn_protocols = vec![b"h2".to_vec(), b"http/1.1".to_vec()];
    Ok(config)
}
