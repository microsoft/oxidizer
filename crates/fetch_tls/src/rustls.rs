// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Configuration for the rustls backend.

use std::fmt::Debug;
use std::sync::Arc;

use rustls::ClientConfig;
use rustls::client::ResolvesClientCert;
use rustls::client::danger::ServerCertVerifier;
use rustls::crypto::CryptoProvider;

use crate::alpn::map_to_alpn;
use crate::backend::{BackendError, MissingRustlsCryptoProvider, MissingRustlsServerVerifier};
use crate::options::{SharedOptions, TlsOptions, TlsOptionsBuilder, TlsOptionsKind};

/// Configuration for the rustls backend.
#[derive(Clone, Debug)]
pub struct RustlsOptions {
    crypto_provider: Option<Arc<CryptoProvider>>,
    verifier_factory: Option<ServerCertVerifierFactory>,
    client_identity_resolver: Option<Arc<dyn ResolvesClientCert>>,
}

impl RustlsOptions {
    pub(crate) fn new() -> Self {
        Self {
            crypto_provider: None,
            verifier_factory: None,
            client_identity_resolver: None,
        }
    }

    /// Builds a rustls [`ClientConfig`](https://docs.rs/rustls/latest/rustls/client/struct.ClientConfig.html).
    pub(crate) fn build(self, backend_defaults: &crate::TlsBackendBuilder, shared: &SharedOptions) -> Result<ClientConfig, BackendError> {
        let rustls_defaults = backend_defaults.rustls.as_ref();
        let crypto_provider = self
            .crypto_provider
            .or_else(|| rustls_defaults.map(|d| Arc::clone(&d.crypto_provider)))
            .ok_or_else(|| BackendError::from(MissingRustlsCryptoProvider))?;
        let verifier = match self.verifier_factory {
            Some(factory) => factory.invoke(Arc::clone(&crypto_provider)),
            None => rustls_defaults
                .and_then(|d| d.verifier.as_ref())
                .map(Arc::clone)
                .ok_or_else(|| BackendError::from(MissingRustlsServerVerifier))?,
        };

        let builder = ClientConfig::builder_with_provider(crypto_provider)
            .with_safe_default_protocol_versions()
            .map_err(BackendError::other)?
            .dangerous()
            .with_custom_certificate_verifier(verifier);

        let mut config = match (self.client_identity_resolver, shared.client_identity.as_ref()) {
            (Some(resolver), _) => Ok(builder.with_client_cert_resolver(resolver)),
            (None, Some(identity)) => builder
                .with_client_auth_cert(identity.cert_chain().to_vec(), identity.private_key().clone_key())
                .map_err(BackendError::other),
            (None, None) => Ok(builder.with_no_client_auth()),
        }?;
        config.alpn_protocols = map_to_alpn(shared.resolved_supported_http_versions(backend_defaults))
            .iter()
            .map(|version| version.as_bytes().to_vec())
            .collect();
        Ok(config)
    }
}

impl TlsOptions {
    /// Creates a builder for the rustls backend.
    pub fn builder_rustls() -> TlsOptionsBuilder<RustlsOptions> {
        TlsOptionsBuilder {
            backend: RustlsOptions::new(),
            shared: SharedOptions::default(),
        }
    }

    /// Creates [`TlsOptions`] with default rustls values.
    ///
    /// This is equivalent to `TlsOptions::builder_rustls().build()`. It gets
    /// the crypto provider and server certificate verifier from the
    /// [`TlsBackendBuilder`](crate::TlsBackendBuilder) passed to
    /// [`TlsBackendBuilder::build_backend`](crate::TlsBackendBuilder::build_backend).
    /// Use [`TlsOptions::builder_rustls`] to replace them or set a client
    /// identity resolver.
    pub fn new_rustls() -> Self {
        Self::builder_rustls().build()
    }
}

/// Converts a pre-built rustls [`ClientConfig`](https://docs.rs/rustls/latest/rustls/client/struct.ClientConfig.html)
/// to [`TlsOptions`].
impl From<ClientConfig> for TlsOptions {
    fn from(config: ClientConfig) -> Self {
        Self {
            inner: TlsOptionsKind::PreConfigured(config.into()),
            shared: SharedOptions::default(),
        }
    }
}

/// Converts a shared, pre-built rustls `ClientConfig` to [`TlsOptions`].
///
/// This conversion does not clone the `rustls::ClientConfig`.
impl From<Arc<ClientConfig>> for TlsOptions {
    fn from(config: Arc<ClientConfig>) -> Self {
        Self {
            inner: TlsOptionsKind::PreConfigured(config.into()),
            shared: SharedOptions::default(),
        }
    }
}

impl TlsOptionsBuilder<RustlsOptions> {
    /// Selects the rustls
    /// [`CryptoProvider`](https://docs.rs/rustls/latest/rustls/crypto/struct.CryptoProvider.html).
    ///
    /// This value takes priority over a backend provider from
    /// [`TlsBackendBuilder::configure_rustls`](crate::TlsBackendBuilder::configure_rustls)
    /// or
    /// [`TlsBackendBuilder::configure_rustls_crypto_provider`](crate::TlsBackendBuilder::configure_rustls_crypto_provider).
    /// If neither the option nor the builder provides one,
    /// [`TlsBackendBuilder::build_backend`](crate::TlsBackendBuilder::build_backend)
    /// returns [`BackendError`](crate::BackendError).
    pub fn crypto_provider(mut self, crypto_provider: Arc<rustls::crypto::CryptoProvider>) -> Self {
        self.backend.crypto_provider = Some(crypto_provider);
        self
    }

    /// Sets the factory that creates the server certificate verifier from the selected
    /// [`CryptoProvider`](https://docs.rs/rustls/latest/rustls/crypto/struct.CryptoProvider.html).
    ///
    /// [`TlsBackendBuilder::build_backend`](crate::TlsBackendBuilder::build_backend)
    /// calls the factory with the provider selected for these options. An
    /// option-level provider takes priority over the backend provider from
    /// [`TlsBackendBuilder::configure_rustls`](crate::TlsBackendBuilder::configure_rustls)
    /// or
    /// [`TlsBackendBuilder::configure_rustls_crypto_provider`](crate::TlsBackendBuilder::configure_rustls_crypto_provider).
    /// The factory must implement `Fn + Send + Sync + 'static`. It can ignore
    /// the provider and return a pre-built verifier, such as
    /// `|_| Arc::new(MyVerifier)`.
    ///
    /// This value takes priority over the verifier from
    /// [`TlsBackendBuilder::configure_rustls`](crate::TlsBackendBuilder::configure_rustls).
    /// If neither source provides one,
    /// [`TlsBackendBuilder::build_backend`](crate::TlsBackendBuilder::build_backend)
    /// returns [`BackendError`](crate::BackendError).
    pub fn server_certificate_verifier<F>(mut self, factory: F) -> Self
    where
        F: Fn(Arc<CryptoProvider>) -> Arc<dyn ServerCertVerifier> + Send + Sync + 'static,
    {
        self.backend.verifier_factory = Some(ServerCertVerifierFactory::new(factory));
        self
    }

    /// Sets a
    /// [`ResolvesClientCert`](https://docs.rs/rustls/latest/rustls/client/trait.ResolvesClientCert.html)
    /// for mutual TLS authentication.
    ///
    /// Use this when an external signer, such as an `HSM` or secure enclave,
    /// holds the private key. This resolver takes priority over
    /// [`TlsOptionsBuilder::client_identity`](crate::TlsOptionsBuilder::client_identity).
    pub fn client_identity_resolver(mut self, resolver: Arc<dyn ResolvesClientCert>) -> Self {
        self.backend.client_identity_resolver = Some(resolver);
        self
    }

    /// Builds the final [`TlsOptions`] with the rustls backend.
    pub fn build(self) -> TlsOptions {
        TlsOptions {
            inner: TlsOptionsKind::Rustls(self.backend),
            shared: self.shared,
        }
    }
}

/// Creates a
/// [`ServerCertVerifier`](https://docs.rs/rustls/latest/rustls/client/danger/trait.ServerCertVerifier.html)
/// from a [`CryptoProvider`](https://docs.rs/rustls/latest/rustls/crypto/struct.CryptoProvider.html).
type ServerCertVerifierFactoryType = Arc<dyn Fn(Arc<CryptoProvider>) -> Arc<dyn ServerCertVerifier> + Send + Sync>;

#[derive(Clone)]
struct ServerCertVerifierFactory(ServerCertVerifierFactoryType);

impl ServerCertVerifierFactory {
    pub(crate) fn new<F>(factory: F) -> Self
    where
        F: Fn(Arc<CryptoProvider>) -> Arc<dyn ServerCertVerifier> + Send + Sync + 'static,
    {
        Self(Arc::new(factory))
    }

    pub(crate) fn invoke(&self, crypto_provider: Arc<CryptoProvider>) -> Arc<dyn ServerCertVerifier> {
        self.0.as_ref()(crypto_provider)
    }
}

impl Debug for ServerCertVerifierFactory {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ServerCertVerifierFactory")
            .field("factory", &"<custom verifier factory>")
            .finish()
    }
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use rustls::crypto::aws_lc_rs;

    use super::*;
    use crate::client_identity::ClientIdentity;
    use crate::testing::{AcceptAllServerCertVerifier as AcceptAll, NoClientCertResolver as StubResolver};

    fn provider() -> Arc<rustls::crypto::CryptoProvider> {
        Arc::new(aws_lc_rs::default_provider())
    }

    fn shared_with(identity: Option<ClientIdentity>) -> SharedOptions {
        SharedOptions {
            client_identity: identity,
            ..SharedOptions::default()
        }
    }

    #[test]
    fn new_defaults_to_none() {
        let rustls = RustlsOptions::new();
        assert!(rustls.crypto_provider.is_none());
        assert!(rustls.verifier_factory.is_none());
        assert!(rustls.client_identity_resolver.is_none());
    }

    #[test]
    fn builder_rustls_returns_rustls_backend() {
        let builder = TlsOptions::builder_rustls();
        assert!(builder.backend.crypto_provider.is_none());
        assert!(builder.backend.verifier_factory.is_none());
        assert!(builder.backend.client_identity_resolver.is_none());
    }

    #[test]
    fn server_certificate_verifier_stores_verifier() {
        let builder = TlsOptions::builder_rustls().server_certificate_verifier(|_| Arc::new(AcceptAll));
        let verifier_factory = builder.backend.verifier_factory.unwrap();
        assert!(!format!("{verifier_factory:?}").is_empty());
    }

    #[test]
    #[cfg_attr(
        miri,
        ignore = "rustls backend construction initializes aws-lc-rs crypto FFI; non-Miri rustls tests cover verifier callbacks"
    )]
    fn server_certificate_verifier_factory_receives_provider() {
        use std::sync::atomic::{AtomicBool, Ordering};

        static CALLED: AtomicBool = AtomicBool::new(false);
        let rustls_backend = RustlsOptions {
            crypto_provider: Some(provider()),
            verifier_factory: Some(ServerCertVerifierFactory::new(|_provider| {
                CALLED.store(true, Ordering::SeqCst);
                Arc::new(AcceptAll)
            })),
            client_identity_resolver: None,
        };
        rustls_backend.build(&crate::TlsBackendBuilder::new(), &shared_with(None)).unwrap();
        assert!(CALLED.load(Ordering::SeqCst));
    }

    #[test]
    fn crypto_provider_stores_provider() {
        let builder = TlsOptions::builder_rustls().crypto_provider(provider());
        assert!(builder.backend.crypto_provider.is_some());
    }

    #[test]
    fn client_identity_sets_identity_in_shared() {
        let identity = ClientIdentity::from_der(vec![vec![0x30u8, 0x00]], vec![0x30u8, 0x00]);
        let builder = TlsOptions::builder_rustls().client_identity(identity);
        assert!(builder.shared.client_identity.is_some());
    }

    #[test]
    fn rustls_build_produces_tls_options() {
        let tls = TlsOptions::builder_rustls().build();
        assert!(matches!(tls.inner, TlsOptionsKind::Rustls(_)));
    }

    #[test]
    fn new_rustls_produces_rustls_tls_options() {
        let tls = TlsOptions::new_rustls();
        assert!(matches!(tls.inner, TlsOptionsKind::Rustls(_)));
        assert!(tls.shared.client_identity.is_none());
    }

    #[test]
    #[cfg_attr(
        miri,
        ignore = "rustls backend construction initializes aws-lc-rs crypto FFI; non-Miri rustls tests cover client configuration"
    )]
    fn build_produces_client_config_without_identity() {
        let _config = TlsOptions::builder_rustls()
            .server_certificate_verifier(|_| Arc::new(AcceptAll))
            .build();
        // Build another backend because `.build()` consumed the first one.
        let rustls_backend = RustlsOptions {
            crypto_provider: None,
            verifier_factory: Some(ServerCertVerifierFactory::new(|_| Arc::new(AcceptAll))),
            client_identity_resolver: None,
        };
        let config = rustls_backend
            .build(
                &crate::TlsBackendBuilder::new().configure_rustls(provider(), Arc::new(AcceptAll)),
                &shared_with(None),
            )
            .unwrap();
        assert_eq!(config.alpn_protocols, vec![b"h2".to_vec(), b"http/1.1".to_vec()]);
    }

    #[test]
    #[cfg_attr(
        miri,
        ignore = "rustls backend construction initializes aws-lc-rs crypto FFI; non-Miri rustls tests cover ALPN mapping"
    )]
    fn build_sets_alpn_from_supported_versions() {
        let rustls_backend = RustlsOptions {
            crypto_provider: None,
            verifier_factory: Some(ServerCertVerifierFactory::new(|_| Arc::new(AcceptAll))),
            client_identity_resolver: None,
        };
        let shared = SharedOptions {
            supported_http_versions: Some(vec![http::Version::HTTP_11]),
            client_identity: None,
        };
        let config = rustls_backend
            .build(
                &crate::TlsBackendBuilder::new().configure_rustls(provider(), Arc::new(AcceptAll)),
                &shared,
            )
            .unwrap();
        assert_eq!(config.alpn_protocols, vec![b"http/1.1".to_vec()]);
    }

    #[test]
    #[cfg_attr(
        miri,
        ignore = "rustls backend construction initializes aws-lc-rs crypto FFI; non-Miri rustls tests cover invalid identities"
    )]
    fn build_returns_error_on_invalid_client_identity() {
        let identity = ClientIdentity::from_der(vec![vec![0x30u8, 0x00]], vec![0x30u8, 0x00]);
        let rustls_backend = RustlsOptions {
            crypto_provider: None,
            verifier_factory: Some(ServerCertVerifierFactory::new(|_| Arc::new(AcceptAll))),
            client_identity_resolver: None,
        };
        let err = rustls_backend
            .build(
                &crate::TlsBackendBuilder::new().configure_rustls(provider(), Arc::new(AcceptAll)),
                &shared_with(Some(identity)),
            )
            .unwrap_err();
        // Make sure that the wrapped rustls error has display text.
        let msg = format!("{err}");
        assert!(!msg.is_empty());
    }

    #[test]
    #[cfg_attr(
        miri,
        ignore = "rustls backend construction initializes aws-lc-rs crypto FFI; non-Miri rustls tests cover verifier fallback"
    )]
    fn build_falls_back_to_default_verifier() {
        RustlsOptions::new()
            .build(
                &crate::TlsBackendBuilder::new().configure_rustls(provider(), Arc::new(AcceptAll)),
                &shared_with(None),
            )
            .unwrap();
    }

    #[test]
    fn build_without_crypto_provider_returns_error() {
        let err = RustlsOptions::new()
            .build(&crate::TlsBackendBuilder::new(), &shared_with(None))
            .unwrap_err();
        let msg = format!("{err}");
        assert!(msg.contains("crypto provider"), "unexpected error: {msg}");
        assert!(err.is_missing_rustls_crypto_provider());
    }

    #[test]
    fn build_without_verifier_returns_error() {
        // The backend has a crypto provider but no verifier.
        let rustls_backend = RustlsOptions {
            crypto_provider: Some(provider()),
            verifier_factory: None,
            client_identity_resolver: None,
        };
        let err = rustls_backend
            .build(&crate::TlsBackendBuilder::new(), &shared_with(None))
            .unwrap_err();
        let msg = format!("{err}");
        assert!(msg.contains("server certificate verifier"), "unexpected error: {msg}");
        assert!(err.is_missing_rustls_server_certificate_verifier());
    }

    #[test]
    #[cfg_attr(
        miri,
        ignore = "rustls backend construction initializes aws-lc-rs crypto FFI; non-Miri rustls tests cover successful construction with a configured crypto provider"
    )]
    fn build_uses_builder_crypto_provider_without_defaults() {
        let rustls_backend = RustlsOptions {
            crypto_provider: Some(provider()),
            verifier_factory: Some(ServerCertVerifierFactory::new(|_| Arc::new(AcceptAll))),
            client_identity_resolver: None,
        };
        rustls_backend
            .build(
                &crate::TlsBackendBuilder::new().configure_rustls(provider(), Arc::new(AcceptAll)),
                &shared_with(None),
            )
            .unwrap();
    }

    #[test]
    #[cfg_attr(
        miri,
        ignore = "rustls client configuration invokes aws-lc-rs crypto FFI; non-Miri rustls tests cover owned preconfiguration"
    )]
    fn tls_options_from_client_config_wraps_as_preconfigured() {
        let config = rustls::ClientConfig::builder_with_provider(provider())
            .with_safe_default_protocol_versions()
            .unwrap()
            .dangerous()
            .with_custom_certificate_verifier(Arc::new(AcceptAll))
            .with_no_client_auth();
        let tls = TlsOptions::from(config);
        assert!(matches!(tls.inner, TlsOptionsKind::PreConfigured(_)));
    }

    #[test]
    #[cfg_attr(
        miri,
        ignore = "rustls client configuration invokes aws-lc-rs crypto FFI; non-Miri rustls tests cover shared preconfiguration"
    )]
    fn tls_options_from_arc_client_config_wraps_as_preconfigured() {
        let config = Arc::new(
            rustls::ClientConfig::builder_with_provider(provider())
                .with_safe_default_protocol_versions()
                .unwrap()
                .dangerous()
                .with_custom_certificate_verifier(Arc::new(AcceptAll))
                .with_no_client_auth(),
        );
        let tls = TlsOptions::from(Arc::clone(&config));
        assert!(matches!(tls.inner, TlsOptionsKind::PreConfigured(_)));
        assert!(tls.shared.client_identity.is_none());
    }

    #[test]
    fn client_identity_resolver_stores_resolver() {
        let builder = TlsOptions::builder_rustls().client_identity_resolver(Arc::new(StubResolver));
        assert!(builder.backend.client_identity_resolver.is_some());
    }

    #[test]
    #[cfg_attr(
        miri,
        ignore = "rustls backend construction initializes aws-lc-rs crypto FFI; non-Miri rustls tests cover client-auth resolution"
    )]
    fn build_uses_resolver_for_client_auth() {
        let rustls_backend = RustlsOptions {
            crypto_provider: None,
            verifier_factory: Some(ServerCertVerifierFactory::new(|_| Arc::new(AcceptAll))),
            client_identity_resolver: Some(Arc::new(StubResolver)),
        };
        rustls_backend
            .build(
                &crate::TlsBackendBuilder::new().configure_rustls(provider(), Arc::new(AcceptAll)),
                &shared_with(None),
            )
            .unwrap();
    }

    #[test]
    #[cfg_attr(
        miri,
        ignore = "rustls backend construction initializes aws-lc-rs crypto FFI; non-Miri rustls tests cover resolver precedence"
    )]
    fn build_resolver_takes_precedence_over_identity() {
        // The identity bytes are invalid. The build succeeds only when the
        // resolver takes priority and skips identity parsing.
        let identity = ClientIdentity::from_der(vec![vec![0x30u8, 0x00]], vec![0x30u8, 0x00]);
        let rustls_backend = RustlsOptions {
            crypto_provider: None,
            verifier_factory: Some(ServerCertVerifierFactory::new(|_| Arc::new(AcceptAll))),
            client_identity_resolver: Some(Arc::new(StubResolver)),
        };
        rustls_backend
            .build(
                &crate::TlsBackendBuilder::new().configure_rustls(provider(), Arc::new(AcceptAll)),
                &shared_with(Some(identity)),
            )
            .unwrap();
    }

    #[test]
    fn server_cert_verifier_factory_returns_verifier_and_invokes_closure() {
        use std::sync::atomic::{AtomicBool, Ordering};

        let called = Arc::new(AtomicBool::new(false));
        let observed = Arc::clone(&called);
        // `invoke` runs this closure inline on the same thread before the load and publishes no other state.
        let factory = ServerCertVerifierFactory::new(move |_| {
            observed.store(true, Ordering::Relaxed);
            Arc::new(AcceptAll)
        });
        let verifier = factory.invoke(provider());

        assert!(called.load(Ordering::Relaxed));
        assert_eq!(verifier.supported_verify_schemes(), AcceptAll.supported_verify_schemes());
    }
}
