// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Configures TLS for HTTP clients.
//!
//! Pass a [`TlsOptions`](crate::tls::TlsOptions) value to a client builder to choose the backend and configure TLS. This
//! module re-exports the public types from
//! [`fetch_tls`](https://docs.rs/fetch_tls/latest/fetch_tls/). Enable `rustls` or `native-tls` to
//! make the corresponding backend available.

#[cfg(any(
    test,
    all(feature = "arty", any(feature = "rustls", feature = "native-tls")),
    all(feature = "tokio", any(feature = "rustls", feature = "native-tls"))
))]
use fetch_options::TransportOptions;
#[cfg(any(feature = "native-tls", test))]
pub use fetch_tls::NativeTlsOptions;
#[cfg(any(feature = "rustls", test))]
pub use fetch_tls::RustlsOptions;
pub use fetch_tls::{AutoBackend, ClientIdentity, ClientIdentityError, TlsOptions, TlsOptionsBuilder};
#[cfg(any(
    test,
    all(feature = "arty", any(feature = "rustls", feature = "native-tls")),
    all(feature = "tokio", any(feature = "rustls", feature = "native-tls"))
))]
use fetch_tls::{TlsBackend, TlsBackendBuilder};

/// Builds the TLS backend used by a bundled runtime transport.
///
/// Caller-selected backends, crypto providers, and certificate verifiers take priority. Rustls
/// receives the standard provider and platform verifier when the options do not supply them.
/// Native TLS becomes the default when it is the only enabled backend.
///
/// # Panics
///
/// Panics if platform verifier initialization or backend construction fails.
#[cfg(any(
    test,
    all(feature = "arty", any(feature = "rustls", feature = "native-tls")),
    all(feature = "tokio", any(feature = "rustls", feature = "native-tls"))
))]
pub(crate) fn build_tls_backend(options: &TransportOptions, tls: TlsOptions) -> TlsBackend {
    let mut builder = TlsBackendBuilder::new();
    // The transport contract uses an empty list for no preference, but the TLS builder rejects an
    // empty slice. Omit the setter to preserve the backend defaults.
    if !options.supported_http_versions.is_empty() {
        builder = builder.supported_http_versions(&options.supported_http_versions);
    }

    #[cfg(all(feature = "native-tls", not(feature = "rustls")))]
    let builder = with_native_tls_default(builder);

    // Ref: crates/fetch/TODO.md, "Fallible TLS client construction".
    #[cfg(any(test, all(feature = "rustls", any(feature = "tokio", feature = "arty"))))]
    let backend = match builder.build_backend(tls.clone()) {
        Ok(backend) => Ok(backend),
        Err(error) if backend_needs_rustls_provider(&error) => {
            let provider = std::sync::Arc::new(::rustls::crypto::aws_lc_rs::default_provider());
            let builder = configure_rustls_provider(builder, std::sync::Arc::clone(&provider));
            match builder.build_backend(tls.clone()) {
                Ok(backend) => Ok(backend),
                Err(error) if backend_needs_rustls_verifier(&error) => {
                    configure_rustls_defaults_with_provider(builder, provider).build_backend(tls)
                }
                Err(error) => Err(error),
            }
        }
        // Ref: crates/fetch/TODO.md, "Fallback rustls verifier provider alignment".
        Err(error) if backend_needs_rustls_verifier(&error) => configure_rustls_defaults(builder).build_backend(tls),
        Err(error) => Err(error),
    };
    #[cfg(not(any(test, all(feature = "rustls", any(feature = "tokio", feature = "arty")))))]
    let backend = builder.build_backend(tls);

    backend.expect("TLS backend construction must succeed for the configured TlsOptions")
}

/// Reports whether building the backend still needs a rustls provider.
#[cfg(any(test, all(feature = "rustls", any(feature = "tokio", feature = "arty"))))]
fn backend_needs_rustls_provider(error: &fetch_tls::BackendError) -> bool {
    error.is_missing_rustls_crypto_provider() || error.is_missing_default_backend()
}

/// Reports whether building the backend still needs a rustls certificate verifier.
#[cfg(any(test, all(feature = "rustls", any(feature = "tokio", feature = "arty"))))]
fn backend_needs_rustls_verifier(error: &fetch_tls::BackendError) -> bool {
    error.is_missing_rustls_server_certificate_verifier()
}

/// Adds the default rustls provider while retaining any configured verifier.
#[cfg(any(test, all(feature = "rustls", any(feature = "tokio", feature = "arty"))))]
fn configure_rustls_provider(builder: TlsBackendBuilder, provider: std::sync::Arc<::rustls::crypto::CryptoProvider>) -> TlsBackendBuilder {
    builder.configure_rustls_crypto_provider(provider)
}

/// Adds the default rustls provider and platform certificate verifier.
///
/// # Panics
///
/// Panics if the platform certificate verifier cannot initialize.
#[cfg(any(test, all(feature = "rustls", any(feature = "tokio", feature = "arty"))))]
fn configure_rustls_defaults(builder: TlsBackendBuilder) -> TlsBackendBuilder {
    let provider = std::sync::Arc::new(::rustls::crypto::aws_lc_rs::default_provider());
    configure_rustls_defaults_with_provider(builder, provider)
}

/// Adds a platform certificate verifier to a selected rustls provider.
///
/// # Panics
///
/// Panics if the platform certificate verifier cannot initialize.
#[cfg(any(test, all(feature = "rustls", any(feature = "tokio", feature = "arty"))))]
fn configure_rustls_defaults_with_provider(
    builder: TlsBackendBuilder,
    provider: std::sync::Arc<::rustls::crypto::CryptoProvider>,
) -> TlsBackendBuilder {
    let verifier = std::sync::Arc::new(
        rustls_platform_verifier::Verifier::new(std::sync::Arc::clone(&provider))
            .expect("the platform certificate verifier must initialize with the aws-lc-rs crypto provider"),
    );
    builder.configure_rustls(provider, verifier)
}

/// Selects native TLS when it is the only enabled TLS backend.
#[cfg(any(
    test,
    all(feature = "native-tls", not(feature = "rustls"), any(feature = "tokio", feature = "arty"))
))]
fn with_native_tls_default(builder: TlsBackendBuilder) -> TlsBackendBuilder {
    builder.defaults_to_native_tls()
}

#[cfg(test)]
mod tests {
    use std::panic::{AssertUnwindSafe, catch_unwind};
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{Arc, Mutex};

    use fetch_options::TransportOptions;
    use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
    use rustls::pki_types::{CertificateDer, ServerName, UnixTime};
    use rustls::{DigitallySignedStruct, SignatureScheme};

    use super::{TlsBackend, TlsBackendBuilder, TlsOptions, build_tls_backend, with_native_tls_default};

    #[test]
    #[cfg_attr(miri, ignore = "native tests cover platform TLS initialization and default backend selection")]
    fn native_tls_default_is_used_when_no_backend_is_explicit() {
        let builder = with_native_tls_default(TlsBackendBuilder::new());
        let backend = builder.build_backend(TlsOptions::default()).unwrap();

        assert!(matches!(backend, TlsBackend::NativeTls(_)));
    }

    #[test]
    #[cfg_attr(
        miri,
        ignore = "rustls platform-verifier initialization calls Windows certificate FFI unsupported by Miri; native tests retain the ALPN preference check"
    )]
    fn tls_backend_preserves_explicit_alpn_preference() {
        for versions in [vec![crate::Version::HTTP_2], vec![crate::Version::HTTP_11]] {
            let mut options = TransportOptions::default();
            options.supported_http_versions = versions.clone();
            let backend = build_tls_backend(&options, TlsOptions::builder_rustls().build());
            let TlsBackend::Rustls(config) = backend else {
                panic!("unit-test configuration selects rustls");
            };
            let expected = if versions[0] == crate::Version::HTTP_2 {
                b"h2".as_slice()
            } else {
                b"http/1.1".as_slice()
            };
            assert_eq!(config.alpn_protocols, [expected]);
        }
    }

    #[test]
    #[cfg_attr(miri, ignore = "native tests cover platform TLS initialization")]
    fn tls_backend_accepts_empty_supported_http_versions() {
        let mut options = TransportOptions::default();
        options.supported_http_versions = Vec::new();

        _ = build_tls_backend(&options, TlsOptions::builder_rustls().build());
    }

    #[test]
    #[cfg_attr(miri, ignore = "rustls crypto provider initialization is covered by native TLS tests")]
    fn custom_verifier_uses_default_crypto_provider() {
        let provider_seen = Arc::new(Mutex::new(None));
        let tls = TlsOptions::builder_rustls()
            .server_certificate_verifier({
                let provider_seen = Arc::clone(&provider_seen);
                move |provider| {
                    *provider_seen.lock().unwrap() = Some(provider);
                    Arc::new(RejectHandshake)
                }
            })
            .build();

        let backend = build_tls_backend(&TransportOptions::default(), tls);

        let TlsBackend::Rustls(config) = backend else {
            panic!("explicit rustls options must select the rustls backend");
        };
        let provider = provider_seen.lock().unwrap().clone().unwrap();
        let expected = rustls::crypto::aws_lc_rs::default_provider();
        let suites = provider.cipher_suites.iter().map(rustls::SupportedCipherSuite::suite);
        let expected_suites = expected.cipher_suites.iter().map(rustls::SupportedCipherSuite::suite);
        assert!(suites.eq(expected_suites));
        assert!(Arc::ptr_eq(&provider, config.crypto_provider()));
    }

    #[test]
    #[cfg_attr(miri, ignore = "rustls crypto provider initialization uses aws-lc-rs foreign functions")]
    fn custom_crypto_provider_uses_default_verifier() {
        let mut provider = rustls::crypto::aws_lc_rs::default_provider();
        provider.cipher_suites.truncate(1);
        let tls = TlsOptions::builder_rustls().crypto_provider(Arc::new(provider)).build();

        let backend = build_tls_backend(&TransportOptions::default(), tls);

        let TlsBackend::Rustls(config) = backend else {
            panic!("explicit rustls options must select the rustls backend");
        };
        assert_eq!(config.crypto_provider().cipher_suites.len(), 1);
    }

    #[test]
    #[expect(
        clippy::assertions_on_result_states,
        reason = "the test contract requires the build to panic after catching it"
    )]
    #[cfg_attr(miri, ignore = "rustls crypto provider initialization uses aws-lc-rs foreign functions")]
    fn unrelated_provider_failure_does_not_retry_verifier_factory() {
        let mut provider = rustls::crypto::aws_lc_rs::default_provider();
        provider.cipher_suites.clear();
        let calls = Arc::new(AtomicUsize::new(0));
        let tls = TlsOptions::builder_rustls()
            .crypto_provider(Arc::new(provider))
            .server_certificate_verifier({
                let calls = Arc::clone(&calls);
                move |_| {
                    // The factory and assertion run on this thread, so no cross-thread ordering is needed.
                    calls.fetch_add(1, Ordering::Relaxed);
                    Arc::new(RejectHandshake)
                }
            })
            .build();

        let result = catch_unwind(AssertUnwindSafe(|| build_tls_backend(&TransportOptions::default(), tls)));

        assert!(result.is_err());
        // The factory and assertion run on this thread, so no cross-thread ordering is needed.
        assert_eq!(calls.load(Ordering::Relaxed), 1);
    }

    #[test]
    #[expect(
        clippy::assertions_on_result_states,
        reason = "the test contract requires the build to panic after catching it"
    )]
    #[cfg_attr(miri, ignore = "rustls crypto provider initialization uses aws-lc-rs foreign functions")]
    fn unrelated_identity_failure_does_not_retry_verifier_factory() {
        let calls = Arc::new(AtomicUsize::new(0));
        let tls = TlsOptions::builder_rustls()
            .server_certificate_verifier({
                let calls = Arc::clone(&calls);
                move |_| {
                    // The factory and assertion run on this thread, so no cross-thread ordering is needed.
                    calls.fetch_add(1, Ordering::Relaxed);
                    Arc::new(RejectHandshake)
                }
            })
            .client_identity(super::ClientIdentity::from_der(vec![vec![0x30_u8, 0x00]], vec![0x30_u8, 0x00]))
            .build();

        let result = catch_unwind(AssertUnwindSafe(|| build_tls_backend(&TransportOptions::default(), tls)));

        assert!(result.is_err());
        // The factory and assertion run on this thread, so no cross-thread ordering is needed.
        assert_eq!(calls.load(Ordering::Relaxed), 1);
    }

    /// Rejects handshakes so TLS configuration tests never depend on a peer.
    #[derive(Debug)]
    struct RejectHandshake;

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
