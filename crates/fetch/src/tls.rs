// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! TLS configuration for HTTP clients.
//!
//! [`fetch_tls`](https://docs.rs/fetch_tls/latest/fetch_tls/) defines the TLS types. This module re-exports them. The `rustls` and `native-tls`
//! Cargo features select the available backends.

#[cfg(any(
    all(feature = "arty", any(feature = "rustls", feature = "native-tls")),
    all(feature = "tokio", any(feature = "rustls", feature = "native-tls")),
    all(test, feature = "rustls")
))]
use fetch_options::TransportOptions;
#[cfg(any(feature = "native-tls", test))]
pub use fetch_tls::NativeTlsOptions;
#[cfg(any(feature = "rustls", test))]
pub use fetch_tls::RustlsOptions;
pub use fetch_tls::{AutoBackend, ClientIdentity, ClientIdentityError, TlsOptions, TlsOptionsBuilder};
#[cfg(any(
    all(feature = "arty", any(feature = "rustls", feature = "native-tls")),
    all(feature = "tokio", any(feature = "rustls", feature = "native-tls")),
    all(test, feature = "rustls")
))]
use fetch_tls::{TlsBackend, TlsBackendBuilder};

/// Materializes a [`TlsBackend`] from client [`TlsOptions`] and [`TransportOptions`] ALPN
/// preferences for the bundled Tokio and Arty Hyper transports.
///
/// The function leaves `supported_http_versions` unset when it is empty so the backend defaults
/// apply. It supplies the default `aws-lc-rs` crypto provider and OS platform verifier only when
/// [`TlsBackendBuilder`] reports them missing, preserving caller-supplied providers and verifiers.
/// When `native-tls` is enabled without `rustls`, it selects native TLS as the default.
///
/// # Panics
///
/// Panics if platform verifier initialization or backend construction fails. See
/// `crates/fetch/TODO.md`, "Fallible TLS client construction".
#[cfg(any(
    all(feature = "arty", any(feature = "rustls", feature = "native-tls")),
    all(feature = "tokio", any(feature = "rustls", feature = "native-tls")),
    all(test, feature = "rustls")
))]
pub(crate) fn build_tls_backend(options: &TransportOptions, tls: TlsOptions) -> TlsBackend {
    let mut builder = TlsBackendBuilder::new();
    // The transport contract uses an empty list for no preference, but the TLS builder rejects an
    // empty slice. Omit the setter to preserve the backend defaults.
    if !options.supported_http_versions.is_empty() {
        builder = builder.supported_http_versions(&options.supported_http_versions);
    }

    #[cfg(all(feature = "native-tls", not(any(feature = "rustls", test))))]
    let builder = with_native_tls_default(builder);

    // Ref: crates/fetch/TODO.md, "Fallible TLS client construction".
    #[cfg(all(feature = "rustls", any(feature = "tokio", feature = "arty", test)))]
    let backend = match builder.clone().build_backend(tls.clone()) {
        Ok(backend) => Ok(backend),
        Err(error) if backend_needs_rustls_provider(&error) => {
            let builder = configure_rustls_provider(builder);
            match builder.clone().build_backend(tls.clone()) {
                Ok(backend) => Ok(backend),
                Err(error) if backend_needs_rustls_verifier(&error) => configure_rustls_defaults(builder).build_backend(tls),
                Err(error) => Err(error),
            }
        }
        Err(error) if backend_needs_rustls_verifier(&error) => configure_rustls_defaults(builder).build_backend(tls),
        Err(error) => Err(error),
    };
    #[cfg(not(all(feature = "rustls", any(feature = "tokio", feature = "arty", test))))]
    let backend = builder.build_backend(tls);

    backend.expect("TLS backend construction must succeed for the configured TlsOptions")
}

/// Reports whether a [`TlsBackendBuilder`] error indicates that a rustls crypto provider or
/// default backend has not been configured.
#[cfg(all(feature = "rustls", any(feature = "tokio", feature = "arty", test)))]
fn backend_needs_rustls_provider(error: &fetch_tls::BackendError) -> bool {
    let message = error.to_string();
    message.contains("No rustls crypto provider was provided") || message.contains("TlsBackendBuilder has no default TLS backend")
}

/// Reports whether a [`TlsBackendBuilder`] error indicates that a rustls server certificate
/// verifier has not been configured.
#[cfg(all(feature = "rustls", any(feature = "tokio", feature = "arty", test)))]
fn backend_needs_rustls_verifier(error: &fetch_tls::BackendError) -> bool {
    error.to_string().contains("No rustls server certificate verifier was provided")
}

/// Installs the default `aws-lc-rs` crypto provider without replacing a caller-configured
/// certificate verifier.
#[cfg(all(feature = "rustls", any(feature = "tokio", feature = "arty", test)))]
fn configure_rustls_provider(builder: TlsBackendBuilder) -> TlsBackendBuilder {
    let provider = std::sync::Arc::new(::rustls::crypto::aws_lc_rs::default_provider());
    builder.configure_rustls_crypto_provider(provider)
}

/// Installs the default `aws-lc-rs` crypto provider and the OS platform certificate verifier
/// (`rustls_platform_verifier::Verifier`).
///
/// # Panics
///
/// Panics if platform verifier initialization fails.
#[cfg(all(feature = "rustls", any(feature = "tokio", feature = "arty", test)))]
fn configure_rustls_defaults(builder: TlsBackendBuilder) -> TlsBackendBuilder {
    let provider = std::sync::Arc::new(::rustls::crypto::aws_lc_rs::default_provider());
    let verifier = std::sync::Arc::new(
        rustls_platform_verifier::Verifier::new(std::sync::Arc::clone(&provider))
            .expect("the platform certificate verifier must initialize with the aws-lc-rs crypto provider"),
    );
    builder.configure_rustls(provider, verifier)
}

/// Selects native TLS as the default backend when `native-tls` is enabled without `rustls`.
#[cfg(all(
    feature = "native-tls",
    any(test, all(not(feature = "rustls"), any(feature = "tokio", feature = "arty")))
))]
fn with_native_tls_default(builder: TlsBackendBuilder) -> TlsBackendBuilder {
    builder.defaults_to_native_tls()
}

#[cfg(all(test, any(feature = "rustls", feature = "native-tls")))]
mod tests {
    #[cfg(feature = "rustls")]
    use std::sync::Arc;

    #[cfg(feature = "rustls")]
    use fetch_options::TransportOptions;
    #[cfg(feature = "rustls")]
    use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
    #[cfg(feature = "rustls")]
    use rustls::pki_types::{CertificateDer, ServerName, UnixTime};
    #[cfg(feature = "rustls")]
    use rustls::{DigitallySignedStruct, SignatureScheme};

    #[cfg(any(feature = "rustls", feature = "native-tls"))]
    use super::TlsBackend;
    use super::TlsOptions;
    #[cfg(feature = "rustls")]
    use super::build_tls_backend;
    #[cfg(feature = "native-tls")]
    use super::{TlsBackendBuilder, with_native_tls_default};

    #[test]
    #[cfg(feature = "native-tls")]
    #[cfg_attr(miri, ignore = "native tests cover platform TLS initialization and default backend selection")]
    fn native_tls_default_is_used_when_no_backend_is_explicit() {
        let builder = with_native_tls_default(TlsBackendBuilder::new());
        let backend = builder.build_backend(TlsOptions::default()).unwrap();

        assert!(matches!(backend, TlsBackend::NativeTls(_)));
    }

    #[test]
    #[cfg(feature = "rustls")]
    #[cfg_attr(miri, ignore = "native tests cover platform TLS initialization and ALPN configuration")]
    fn tls_backend_preserves_explicit_alpn_preference() {
        for versions in [vec![http::Version::HTTP_2], vec![http::Version::HTTP_11]] {
            let mut options = TransportOptions::default();
            options.supported_http_versions = versions.clone();
            let backend = build_tls_backend(&options, TlsOptions::default());
            let TlsBackend::Rustls(config) = backend else {
                panic!("unit-test configuration selects rustls");
            };
            let expected = if versions[0] == http::Version::HTTP_2 {
                b"h2".as_slice()
            } else {
                b"http/1.1".as_slice()
            };
            assert_eq!(config.alpn_protocols, [expected]);
        }
    }

    #[test]
    #[cfg(feature = "rustls")]
    #[cfg_attr(miri, ignore = "native tests cover platform TLS initialization")]
    fn tls_backend_accepts_empty_supported_http_versions() {
        let mut options = TransportOptions::default();
        options.supported_http_versions = Vec::new();

        _ = build_tls_backend(&options, TlsOptions::default());
    }

    #[test]
    #[cfg(feature = "rustls")]
    #[cfg_attr(miri, ignore = "rustls crypto provider initialization is covered by native TLS tests")]
    fn custom_verifier_uses_default_crypto_provider() {
        let tls = TlsOptions::builder_rustls()
            .server_certificate_verifier(|_| Arc::new(RejectHandshake))
            .build();

        let backend = build_tls_backend(&TransportOptions::default(), tls);

        assert!(matches!(backend, TlsBackend::Rustls(_)));
    }

    /// Rejects handshakes so TLS configuration tests never depend on a peer.
    #[cfg(feature = "rustls")]
    #[derive(Debug)]
    struct RejectHandshake;

    #[cfg(feature = "rustls")]
    impl ServerCertVerifier for RejectHandshake {
        fn verify_server_cert(
            &self,
            _end_entity: &CertificateDer<'_>,
            _intermediates: &[CertificateDer<'_>],
            _server_name: &ServerName<'_>,
            _ocsp_response: &[u8],
            _now: UnixTime,
        ) -> Result<ServerCertVerified, rustls::Error> {
            Err(rustls::Error::General("unexpected handshake".into()))
        }

        fn verify_tls12_signature(
            &self,
            _message: &[u8],
            _cert: &CertificateDer<'_>,
            _dss: &DigitallySignedStruct,
        ) -> Result<HandshakeSignatureValid, rustls::Error> {
            Err(rustls::Error::General("unexpected handshake".into()))
        }

        fn verify_tls13_signature(
            &self,
            _message: &[u8],
            _cert: &CertificateDer<'_>,
            _dss: &DigitallySignedStruct,
        ) -> Result<HandshakeSignatureValid, rustls::Error> {
            Err(rustls::Error::General("unexpected handshake".into()))
        }

        fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
            vec![SignatureScheme::ED25519]
        }
    }
}
