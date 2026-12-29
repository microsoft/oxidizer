// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Builds [`TlsBackend`] values from [`TlsOptions`].

#[cfg(any(feature = "rustls", test))]
use std::sync::Arc;

use http::Version;
#[cfg(any(feature = "rustls", test))]
use rustls::client::danger::ServerCertVerifier;
#[cfg(any(feature = "rustls", test))]
use rustls::crypto::CryptoProvider;

use crate::backend::{BackendError, MissingDefaultBackend, TlsBackend};
use crate::options::{SharedOptions, TlsOptions, TlsOptionsKind};

/// Builds a [`TlsBackend`] from [`TlsOptions`] and environment defaults.
///
/// HTTP client crates provide platform and policy values, such as the crypto
/// provider, root store, and default backend. Each backend that needs these
/// values has a separate method. Native TLS and pre-configured backends do not
/// use rustls defaults.
///
/// A `TlsBackendBuilder` also contains:
///
/// - The default backend for [`TlsOptions`] that does not select one.
/// - The default HTTP versions when the options builder does not set them.
///
/// Use [`new`](Self::new) when you do not need rustls defaults.
#[derive(Clone, Debug)]
pub struct TlsBackendBuilder {
    #[cfg(any(feature = "rustls", test))]
    pub(crate) rustls: Option<RustlsDefaults>,

    pub(crate) default: DefaultBackend,
    pub(crate) supported_http_versions: Vec<Version>,
}

/// Environment defaults for the rustls backend.
#[cfg(any(feature = "rustls", test))]
#[derive(Clone, Debug)]
pub(crate) struct RustlsDefaults {
    pub(crate) crypto_provider: Arc<CryptoProvider>,
    pub(crate) verifier: Option<Arc<dyn ServerCertVerifier>>,
}

impl TlsBackendBuilder {
    /// Creates an empty builder.
    ///
    /// An empty builder can build pre-configured backends. If the `native-tls`
    /// feature is enabled, it can also build native TLS options. Rustls returns
    /// [`BackendError`] unless the options or this builder provide a crypto
    /// provider and server certificate verifier.
    #[must_use]
    // #[gamma::skip(fn_value.default, tag = "equivalent", reason = "Self::default() and inferred Default::default() call the same TlsBackendBuilder implementation")]
    pub fn new() -> Self {
        Self::default()
    }

    /// Sets the default HTTP versions for options that do not set them.
    ///
    /// # Panics
    ///
    /// Panics if `versions` is empty.
    #[must_use]
    pub fn supported_http_versions(mut self, versions: &[Version]) -> Self {
        assert!(
            !versions.is_empty(),
            "supported_http_versions cannot be empty. Configure at least one HTTP version, such as HTTP/1.1 or HTTP/2"
        );
        self.supported_http_versions = versions.to_vec();
        self
    }

    /// Sets the default rustls
    /// [`CryptoProvider`](https://docs.rs/rustls/latest/rustls/crypto/struct.CryptoProvider.html).
    ///
    /// This replaces the configured provider and clears any verifier previously
    /// supplied by [`configure_rustls`](Self::configure_rustls). The verifier
    /// may have been constructed for the previous provider, so retaining it
    /// could pair incompatible provider and verifier state.
    ///
    /// When this method follows [`configure_rustls`](Self::configure_rustls),
    /// the caller must configure the verifier again through [`TlsOptions`] or
    /// call [`configure_rustls`](Self::configure_rustls) last. When building a
    /// new rustls configuration, including automatically selected and explicit
    /// rustls options, [`build_backend`](Self::build_backend) returns
    /// [`BackendError`] if neither source supplies a verifier. Pre-configured
    /// backends pass through unchanged.
    ///
    /// The method selects rustls as the default backend only when no default is selected.
    #[cfg_attr(
        any(feature = "native-tls", test),
        doc = "Call [`defaults_to_native_tls`](Self::defaults_to_native_tls) afterward to select native TLS as the default backend instead."
    )]
    #[cfg_attr(
        not(any(feature = "native-tls", test)),
        doc = "With the `native-tls` feature enabled, call `defaults_to_native_tls` afterward to select native TLS as the default backend instead."
    )]
    #[cfg(any(feature = "rustls", test))]
    #[must_use]
    pub fn configure_rustls_crypto_provider(mut self, crypto_provider: Arc<CryptoProvider>) -> Self {
        self.rustls = Some(RustlsDefaults {
            crypto_provider,
            verifier: None,
        });

        if matches!(self.default, DefaultBackend::Unselected) {
            self.default = DefaultBackend::Rustls;
        }

        self
    }

    /// Sets the rustls crypto provider and default certificate verifier.
    ///
    /// The builder uses this verifier when the application does not provide one.
    ///
    /// The method selects rustls as the default backend only when no default is selected.
    #[cfg(any(feature = "rustls", test))]
    #[must_use]
    pub fn configure_rustls(mut self, crypto_provider: Arc<CryptoProvider>, verifier: Arc<dyn ServerCertVerifier>) -> Self {
        self.rustls = Some(RustlsDefaults {
            crypto_provider,
            verifier: Some(verifier),
        });

        if matches!(self.default, DefaultBackend::Unselected) {
            self.default = DefaultBackend::Rustls;
        }

        self
    }

    /// Sets the default backend to native-tls.
    ///
    /// This default applies when [`TlsOptions`] does not select a backend.
    #[cfg(any(feature = "native-tls", test))]
    #[must_use]
    pub fn defaults_to_native_tls(mut self) -> Self {
        self.default = DefaultBackend::NativeTls;
        self
    }

    /// Sets the default backend to rustls.
    ///
    /// This default applies when [`TlsOptions`] does not select a backend.
    /// Configure the crypto provider with
    /// [`configure_rustls`](Self::configure_rustls) or
    /// [`configure_rustls_crypto_provider`](Self::configure_rustls_crypto_provider).
    /// Automatic rustls selection requires
    /// [`configure_rustls`](Self::configure_rustls) to provide both the provider
    /// and verifier because automatic options cannot contain an option-level
    /// verifier. Explicitly selected rustls options can instead provide their
    /// own verifier. Otherwise, [`build_backend`](Self::build_backend) returns
    /// [`BackendError`].
    #[cfg(any(feature = "rustls", test))]
    #[must_use]
    pub fn defaults_to_rustls(mut self) -> Self {
        self.default = DefaultBackend::Rustls;
        self
    }

    /// Builds a [`TlsBackend`] from `options`.
    ///
    /// The result depends on how the caller constructed `options`:
    ///
    /// - Default options use the backend selected on this builder.
    /// - Rustls options use their values before this builder's rustls defaults.
    /// - Native TLS options do not use this builder's backend defaults.
    /// - Pre-configured options return the wrapped backend without changes.
    ///
    /// # Errors
    ///
    /// Returns [`BackendError`] when no backend is selected, required rustls
    /// defaults are missing, or the backend cannot use the provided values.
    /// A caller that may retry should pass a clone and retain the original
    /// options because this method consumes them.
    ///
    /// # Panics
    ///
    /// Panics on Apple platforms other than macOS when native TLS options
    /// contain a client identity. `native_tls` does not support client
    /// identities on those platforms.
    pub fn build_backend(&self, options: TlsOptions) -> Result<TlsBackend, BackendError> {
        match options.inner {
            TlsOptionsKind::Auto => self.build_auto_backend(options.shared),
            TlsOptionsKind::PreConfigured(backend) => Ok(backend),
            #[cfg(any(feature = "rustls", test))]
            TlsOptionsKind::Rustls(rustls_backend) => {
                let config = rustls_backend.build(self, &options.shared)?;
                Ok(TlsBackend::Rustls(std::sync::Arc::new(config)))
            }
            #[cfg(any(feature = "native-tls", test))]
            TlsOptionsKind::NativeTls(native_backend) => {
                let (connector, server_name_overrides) = native_backend.build(self, &options.shared)?;
                Ok(TlsBackend::NativeTls(crate::NativeTlsBackend::new(
                    connector,
                    server_name_overrides,
                )))
            }
        }
    }

    #[allow(
        clippy::allow_attributes,
        clippy::no_effect_underscore_binding,
        reason = "feature-gated arms use `shared`. Only Unselected is available when both backend features are disabled"
    )]
    fn build_auto_backend(&self, shared: SharedOptions) -> Result<TlsBackend, BackendError> {
        match self.default {
            #[cfg(any(feature = "rustls", test))]
            DefaultBackend::Rustls => {
                let config = crate::rustls::RustlsOptions::new().build(self, &shared)?;
                Ok(TlsBackend::Rustls(std::sync::Arc::new(config)))
            }
            #[cfg(any(feature = "native-tls", test))]
            DefaultBackend::NativeTls => {
                let (connector, server_name_overrides) = crate::native_tls::NativeTlsOptions::new().build(self, &shared)?;
                Ok(TlsBackend::NativeTls(crate::NativeTlsBackend::new(
                    connector,
                    server_name_overrides,
                )))
            }
            DefaultBackend::Unselected => {
                // Keep shared options in builds where backend features are disabled.
                let _shared = shared;
                Err(MissingDefaultBackend.into())
            }
        }
    }
}

impl Default for TlsBackendBuilder {
    fn default() -> Self {
        Self {
            #[cfg(any(feature = "rustls", test))]
            rustls: None,
            default: DefaultBackend::Unselected,
            supported_http_versions: vec![Version::HTTP_11, Version::HTTP_2],
        }
    }
}

/// The default TLS backend when [`TlsOptions`] does not select one.
#[derive(Debug, Clone, Default)]
pub(crate) enum DefaultBackend {
    /// No default backend is selected.
    ///
    /// Building automatic [`TlsOptions`] returns [`BackendError`].
    #[default]
    Unselected,

    #[cfg(any(feature = "rustls", test))]
    Rustls,

    #[cfg(any(feature = "native-tls", test))]
    NativeTls,
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use super::*;

    #[test]
    fn default_supported_http_versions_is_http1_and_http2() {
        let builder = TlsBackendBuilder::new();
        assert_eq!(builder.supported_http_versions, vec![Version::HTTP_11, Version::HTTP_2]);
    }

    #[test]
    fn supported_http_versions_overrides_defaults() {
        let builder = TlsBackendBuilder::new().supported_http_versions(&[Version::HTTP_11]);
        assert_eq!(builder.supported_http_versions, vec![Version::HTTP_11]);
    }

    #[test]
    fn tls_backend_builder_is_cloneable() {
        static_assertions::assert_impl_all!(TlsBackendBuilder: Clone);
    }

    mod build_backend {
        use std::sync::Arc;

        use ::rustls::crypto::aws_lc_rs;

        use super::*;
        use crate::testing::AcceptAllServerCertVerifier as AcceptAll;

        fn rustls_defaults() -> TlsBackendBuilder {
            TlsBackendBuilder::new().configure_rustls(Arc::new(aws_lc_rs::default_provider()), Arc::new(AcceptAll))
        }

        #[test]
        fn auto_without_default_backend_returns_error() {
            let defaults = TlsBackendBuilder::new();

            let err = defaults.build_backend(TlsOptions::default()).unwrap_err();
            let msg = format!("{err}");
            assert!(msg.contains("no default TLS backend"), "unexpected error: {msg}");
            assert!(err.is_missing_default_backend());
        }

        mod rustls {
            use super::*;

            #[test]
            #[cfg_attr(miri, ignore = "rustls crypto provider initialization uses aws-lc-rs foreign functions")]
            fn configure_rustls_crypto_provider_supplies_default_provider() {
                let mut provider_value = aws_lc_rs::default_provider();
                provider_value.cipher_suites.truncate(1);
                let provider = Arc::new(provider_value);
                let verifier_provider = Arc::new(std::sync::Mutex::new(None));
                let tls = TlsOptions::builder_rustls()
                    .server_certificate_verifier({
                        let verifier_provider = Arc::clone(&verifier_provider);
                        move |selected_provider| {
                            *verifier_provider.lock().unwrap() = Some(selected_provider);
                            Arc::new(AcceptAll)
                        }
                    })
                    .build();
                let defaults = TlsBackendBuilder::new().configure_rustls_crypto_provider(Arc::clone(&provider));
                let backend = defaults.build_backend(tls).unwrap();
                let TlsBackend::Rustls(config) = backend else {
                    panic!("expected rustls backend");
                };

                let observed_provider = verifier_provider
                    .lock()
                    .unwrap()
                    .take()
                    .expect("verifier factory receives the selected provider");
                assert!(Arc::ptr_eq(&provider, &observed_provider));
                assert!(Arc::ptr_eq(&provider, config.crypto_provider()));
            }

            #[test]
            #[cfg_attr(miri, ignore = "rustls crypto provider initialization uses aws-lc-rs foreign functions")]
            fn configure_rustls_crypto_provider_clears_prior_verifier() {
                let defaults = rustls_defaults().configure_rustls_crypto_provider(Arc::new(aws_lc_rs::default_provider()));
                let err = defaults.build_backend(TlsOptions::builder_rustls().build()).unwrap_err();
                let msg = format!("{err}");
                assert!(msg.contains("server certificate verifier"), "unexpected error: {msg}");
                assert!(err.is_missing_rustls_server_certificate_verifier());
            }

            #[test]
            #[cfg_attr(
                miri,
                ignore = "rustls backend construction initializes aws-lc-rs crypto FFI; non-Miri rustls tests cover the default verifier"
            )]
            fn rustls_falls_back_to_default_verifier() {
                let tls = TlsOptions::builder_rustls().build();
                let backend = rustls_defaults().build_backend(tls).unwrap();
                assert!(matches!(backend, TlsBackend::Rustls(_)));
            }

            #[test]
            #[cfg_attr(
                miri,
                ignore = "rustls backend construction initializes aws-lc-rs crypto FFI; non-Miri rustls tests cover custom verification"
            )]
            fn rustls_uses_caller_verifier_when_set() {
                let tls = TlsOptions::builder_rustls()
                    .server_certificate_verifier(|_| Arc::new(AcceptAll))
                    .build();
                let backend = rustls_defaults().build_backend(tls).unwrap();
                assert!(matches!(backend, TlsBackend::Rustls(_)));
            }

            #[test]
            fn rustls_without_defaults_returns_error() {
                let tls = TlsOptions::builder_rustls().build();
                let err = TlsBackendBuilder::new().build_backend(tls).unwrap_err();
                let msg = format!("{err}");
                assert!(msg.contains("crypto provider"), "unexpected error: {msg}");
                assert!(err.is_missing_rustls_crypto_provider());
            }

            #[test]
            #[cfg_attr(
                miri,
                ignore = "rustls backend construction initializes aws-lc-rs crypto FFI; non-Miri rustls tests cover preconfigured clients"
            )]
            fn preconfigured_passes_backend_through_unchanged() {
                let config = ::rustls::ClientConfig::builder_with_provider(Arc::new(aws_lc_rs::default_provider()))
                    .with_safe_default_protocol_versions()
                    .unwrap()
                    .dangerous()
                    .with_custom_certificate_verifier(Arc::new(AcceptAll))
                    .with_no_client_auth();
                let tls = TlsOptions::from(config);
                let backend = rustls_defaults().build_backend(tls).unwrap();
                assert!(matches!(backend, TlsBackend::Rustls(_)));
            }
        }

        mod native_tls {
            use super::*;

            #[test]
            #[cfg_attr(
                miri,
                ignore = "native TLS connector construction calls Windows CertOpenStore; native TLS tests cover backend selection"
            )]
            fn native_tls_ignores_rustls_defaults() {
                let tls = TlsOptions::builder_native_tls().build();
                let backend = TlsBackendBuilder::new().build_backend(tls).unwrap();
                assert!(matches!(backend, TlsBackend::NativeTls(_)));
            }

            #[test]
            #[cfg_attr(
                miri,
                ignore = "native TLS connector construction calls Windows CertOpenStore; native TLS tests cover server-name overrides"
            )]
            fn native_tls_preserves_server_name_overrides() {
                let tls = TlsOptions::builder_native_tls()
                    .server_name_override("localhost:8443", "expected.example.test")
                    .build();
                let backend = TlsBackendBuilder::new().build_backend(tls).unwrap();
                let TlsBackend::NativeTls(backend) = backend else {
                    panic!("expected native TLS backend");
                };

                assert_eq!(
                    backend.server_name_for(&"localhost:8443".parse().unwrap()),
                    Some("expected.example.test")
                );
            }
        }

        mod auto {
            use super::*;

            #[test]
            #[cfg_attr(miri, ignore = "rustls crypto provider initialization uses aws-lc-rs foreign functions")]
            fn configure_rustls_crypto_provider_promotes_unselected_to_rustls() {
                let defaults = TlsBackendBuilder::new().configure_rustls_crypto_provider(Arc::new(aws_lc_rs::default_provider()));
                let err = defaults.build_backend(TlsOptions::default()).unwrap_err();
                let msg = format!("{err}");
                assert!(
                    msg.contains("server certificate verifier"),
                    "configuration did not promote rustls with configured provider: {msg}"
                );
                assert!(err.is_missing_rustls_server_certificate_verifier());
            }

            #[test]
            #[cfg_attr(miri, ignore = "rustls crypto provider initialization uses aws-lc-rs foreign functions")]
            fn configure_rustls_crypto_provider_after_native_default_preserves_native_tls() {
                let defaults = TlsBackendBuilder::new()
                    .defaults_to_native_tls()
                    .configure_rustls_crypto_provider(Arc::new(aws_lc_rs::default_provider()));
                let backend = defaults.build_backend(TlsOptions::default()).unwrap();
                assert!(matches!(backend, TlsBackend::NativeTls(_)));
            }

            #[test]
            #[cfg_attr(
                miri,
                ignore = "rustls backend construction initializes aws-lc-rs crypto FFI; non-Miri rustls tests cover automatic routing"
            )]
            fn builder_routes_through_default_backend() {
                let tls = TlsOptions::builder().build();
                let backend = rustls_defaults().build_backend(tls).unwrap();
                assert!(matches!(backend, TlsBackend::Rustls(_)));
            }

            #[test]
            #[cfg_attr(
                miri,
                ignore = "native TLS connector construction calls Windows CertOpenStore; non-Miri runs cover automatic NativeTls backend selection with HTTP/2 configured"
            )]
            fn builder_propagates_shared_options_to_chosen_backend() {
                let tls = TlsOptions::builder().supported_http_versions(&[Version::HTTP_2]).build();
                let backend = TlsBackendBuilder::new().defaults_to_native_tls().build_backend(tls).unwrap();
                assert!(matches!(backend, TlsBackend::NativeTls(_)));
            }

            #[test]
            #[cfg_attr(
                miri,
                ignore = "rustls backend construction initializes aws-lc-rs crypto FFI; non-Miri rustls tests cover automatic promotion"
            )]
            fn configure_rustls_auto_promotes_unselected_to_rustls() {
                let backend = rustls_defaults().build_backend(TlsOptions::default()).unwrap();
                assert!(matches!(backend, TlsBackend::Rustls(_)));
            }

            #[test]
            #[cfg_attr(
                miri,
                ignore = "rustls backend construction initializes aws-lc-rs crypto FFI; non-Miri rustls tests cover explicit rustls defaults"
            )]
            fn defaults_to_rustls_selects_rustls() {
                let defaults = rustls_defaults().defaults_to_rustls();
                let backend = defaults.build_backend(TlsOptions::default()).unwrap();
                assert!(matches!(backend, TlsBackend::Rustls(_)));
            }

            #[test]
            fn defaults_to_rustls_without_rustls_defaults_returns_crypto_provider_error() {
                let defaults = TlsBackendBuilder::new().defaults_to_rustls();
                let err = defaults.build_backend(TlsOptions::default()).unwrap_err();
                let msg = format!("{err}");
                assert!(msg.contains("crypto provider"), "unexpected error: {msg}");
                assert!(err.is_missing_rustls_crypto_provider());
            }

            #[test]
            #[cfg_attr(
                miri,
                ignore = "native TLS connector construction calls Windows CertOpenStore; native TLS tests cover explicit native defaults"
            )]
            fn defaults_to_native_tls_selects_native_tls() {
                let defaults = TlsBackendBuilder::new().defaults_to_native_tls();
                let backend = defaults.build_backend(TlsOptions::default()).unwrap();
                assert!(matches!(backend, TlsBackend::NativeTls(_)));
            }

            #[test]
            #[cfg_attr(
                miri,
                ignore = "native TLS connector construction calls Windows CertOpenStore; native TLS tests cover default override precedence"
            )]
            fn defaults_to_native_tls_after_configure_rustls_overrides_promotion() {
                let defaults = rustls_defaults().defaults_to_native_tls();
                let backend = defaults.build_backend(TlsOptions::default()).unwrap();
                assert!(matches!(backend, TlsBackend::NativeTls(_)));
            }

            #[test]
            #[cfg_attr(
                miri,
                ignore = "native TLS connector construction calls Windows CertOpenStore; native TLS tests cover retained native defaults"
            )]
            fn configure_rustls_after_defaults_to_native_tls_keeps_native_tls() {
                let defaults = TlsBackendBuilder::new()
                    .defaults_to_native_tls()
                    .configure_rustls(Arc::new(aws_lc_rs::default_provider()), Arc::new(AcceptAll));
                let backend = defaults.build_backend(TlsOptions::default()).unwrap();
                assert!(matches!(backend, TlsBackend::NativeTls(_)));
            }
        }
    }
}
