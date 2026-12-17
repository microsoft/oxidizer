// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! TLS backends for HTTP clients.

use std::backtrace::{Backtrace, BacktraceStatus};
#[cfg(any(feature = "native-tls", test))]
use std::collections::HashMap;
use std::error::Error;
use std::fmt;
#[cfg(any(feature = "native-tls", test))]
use std::sync::Arc;

#[cfg(any(feature = "native-tls", test))]
use http::uri::Authority;
use ohno::{Enrichable, EnrichmentEntry, ErrorExt, OhnoCore};

/// A platform native TLS backend.
///
/// Contains the platform connector and server name overrides for TLS handshakes.
#[cfg(any(feature = "native-tls", test))]
#[derive(Debug, Clone)]
pub struct NativeTlsBackend {
    connector: ::native_tls::TlsConnector,
    server_name_overrides: Arc<HashMap<String, String>>,
}

#[cfg(any(feature = "native-tls", test))]
impl NativeTlsBackend {
    pub(crate) fn new(connector: ::native_tls::TlsConnector, server_name_overrides: HashMap<String, String>) -> Self {
        Self {
            connector,
            server_name_overrides: Arc::new(server_name_overrides),
        }
    }

    /// Returns the underlying platform TLS connector.
    #[must_use]
    pub fn connector(&self) -> &::native_tls::TlsConnector {
        &self.connector
    }

    /// Returns the TLS server name override for an endpoint.
    ///
    /// An exact authority match includes the port and takes priority over a
    /// host-only override.
    #[must_use]
    pub fn server_name_for(&self, endpoint: &Authority) -> Option<&str> {
        self.server_name_overrides
            .get(&server_name_override_key(endpoint))
            .or_else(|| {
                self.server_name_overrides
                    .get(&endpoint.host().trim_start_matches('[').trim_end_matches(']').to_ascii_lowercase())
            })
            .map(String::as_str)
    }
}

#[cfg(any(feature = "native-tls", test))]
pub(crate) fn server_name_override_key(endpoint: &Authority) -> String {
    let host = endpoint.host().trim_start_matches('[').trim_end_matches(']').to_ascii_lowercase();
    match endpoint.port_u16() {
        Some(port) if host.contains(':') => format!("[{host}]:{port}"),
        Some(port) => format!("{host}:{port}"),
        None => host,
    }
}

/// A TLS backend that an HTTP client can use.
///
/// [`TlsOptions`](super::TlsOptions) describes the required TLS configuration.
/// `TlsBackend` contains the built configuration. The enabled Cargo features
/// determine which variants are available.
///
/// Use [`TlsBackendBuilder`](super::TlsBackendBuilder) to build this type.
/// Construct it directly only to wrap a backend that you already built.
#[derive(Debug, Clone)]
#[allow(
    clippy::allow_attributes,
    clippy::large_enum_variant,
    reason = "this configuration object stays inline because boxing complicates the public API without a performance benefit"
)]
pub enum TlsBackend {
    /// A rustls backend with a shared `rustls::ClientConfig`.
    #[cfg(any(feature = "rustls", test))]
    Rustls(std::sync::Arc<::rustls::ClientConfig>),

    /// A platform native TLS backend.
    ///
    /// The backend uses `SChannel` on Windows, Security Framework on `macOS`,
    /// and `OpenSSL` on Linux.
    ///
    /// # Migration from `fetch_tls` 0.4
    ///
    /// This variant contains [`NativeTlsBackend`] instead of
    /// [`native_tls::TlsConnector`]. Use `connector.into()` to construct it.
    /// Use [`NativeTlsBackend::connector`] to access the platform connector.
    #[cfg(any(feature = "native-tls", test))]
    NativeTls(NativeTlsBackend),
}

#[cfg(any(feature = "rustls", test))]
impl From<::rustls::ClientConfig> for TlsBackend {
    fn from(config: ::rustls::ClientConfig) -> Self {
        Self::Rustls(std::sync::Arc::new(config))
    }
}

#[cfg(any(feature = "rustls", test))]
impl From<std::sync::Arc<::rustls::ClientConfig>> for TlsBackend {
    fn from(config: std::sync::Arc<::rustls::ClientConfig>) -> Self {
        Self::Rustls(config)
    }
}

#[cfg(any(feature = "native-tls", test))]
impl From<::native_tls::TlsConnector> for NativeTlsBackend {
    fn from(connector: ::native_tls::TlsConnector) -> Self {
        Self::new(connector, HashMap::new())
    }
}

#[cfg(any(feature = "native-tls", test))]
impl From<::native_tls::TlsConnector> for TlsBackend {
    fn from(connector: ::native_tls::TlsConnector) -> Self {
        Self::NativeTls(connector.into())
    }
}

/// An error from building a [`TlsBackend`] from [`TlsOptions`](super::TlsOptions).
///
/// The recovery predicates classify only the condition that stopped the
/// current build attempt. A successful recovery can expose another missing
/// prerequisite, so callers must inspect each retry result independently.
///
/// [`TlsBackendBuilder::build_backend`](super::TlsBackendBuilder::build_backend)
/// consumes its options. A caller that may retry should pass a clone and retain
/// the original options.
pub struct BackendError {
    kind: BackendErrorKind,
    enrichments: Vec<EnrichmentEntry>,
}

/// Stores a setup failure without allocating for fixed diagnostics.
///
/// Genuine upstream failures use `OhnoCore`. The recoverable setup failures
/// stay inline as typed leaves.
#[derive(Debug)]
enum BackendErrorKind {
    /// An error that does not identify a recoverable setup condition.
    #[cfg_attr(
        not(any(feature = "native-tls", feature = "rustls", test)),
        expect(
            dead_code,
            reason = "backend features construct this variant; builds without a backend feature have no upstream setup failures"
        )
    )]
    Other(OhnoCore),
    /// Automatic backend selection has no backend default.
    MissingDefaultBackend(MissingDefaultBackend, Backtrace),
    /// New rustls configuration has no crypto provider.
    MissingRustlsCryptoProvider(MissingRustlsCryptoProvider, Backtrace),
    /// New rustls configuration has no server verifier.
    MissingRustlsServerVerifier(MissingRustlsServerVerifier, Backtrace),
}

/// Identifies automatic TLS selection without a configured default backend.
#[derive(Debug)]
pub(crate) struct MissingDefaultBackend;

impl fmt::Display for MissingDefaultBackend {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(
            "TlsBackendBuilder has no default TLS backend. Enable a backend feature if needed, then select that backend as the default before building automatic TlsOptions",
        )
    }
}

/// Identifies rustls configuration without a crypto provider.
#[derive(Debug)]
pub(crate) struct MissingRustlsCryptoProvider;

impl fmt::Display for MissingRustlsCryptoProvider {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(
            "No rustls crypto provider was provided. Call TlsOptionsBuilder::crypto_provider, TlsBackendBuilder::configure_rustls_crypto_provider, or TlsBackendBuilder::configure_rustls(...)",
        )
    }
}

/// Identifies rustls configuration without a server verifier.
#[derive(Debug)]
pub(crate) struct MissingRustlsServerVerifier;

impl fmt::Display for MissingRustlsServerVerifier {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(
            "No rustls server certificate verifier was provided. Call TlsOptionsBuilder::server_certificate_verifier or TlsBackendBuilder::configure_rustls(...)",
        )
    }
}

impl BackendError {
    /// Wraps an error without classifying it as a recoverable setup condition.
    #[cfg_attr(
        not(any(feature = "native-tls", feature = "rustls", test)),
        expect(
            dead_code,
            reason = "backend features use this constructor; builds without a backend feature have no upstream setup failures"
        )
    )]
    pub(crate) fn other(error: impl Into<Box<dyn Error + Send + Sync>>) -> Self {
        Self {
            kind: BackendErrorKind::Other(OhnoCore::from(error)),
            enrichments: Vec::new(),
        }
    }

    /// Returns whether automatic backend selection needs a default backend.
    ///
    /// The result classifies this failed attempt only. After configuring the
    /// default, retry with a clone of the retained
    /// [`TlsOptions`](super::TlsOptions).
    #[inline]
    #[must_use]
    pub const fn is_missing_default_backend(&self) -> bool {
        matches!(self.kind, BackendErrorKind::MissingDefaultBackend(..))
    }

    /// Returns whether new rustls configuration needs a crypto provider.
    ///
    /// The result classifies this failed attempt only. A retry can report
    /// another missing prerequisite. Pass a clone of the retained
    /// [`TlsOptions`](super::TlsOptions) to retry.
    #[inline]
    #[must_use]
    pub const fn is_missing_rustls_crypto_provider(&self) -> bool {
        matches!(self.kind, BackendErrorKind::MissingRustlsCryptoProvider(..))
    }

    /// Returns whether new rustls configuration needs a certificate verifier.
    ///
    /// The result classifies this failed attempt only. After configuring the
    /// verifier, pass a clone of the retained
    /// [`TlsOptions`](super::TlsOptions) to retry.
    #[inline]
    #[must_use]
    pub const fn is_missing_rustls_server_certificate_verifier(&self) -> bool {
        matches!(self.kind, BackendErrorKind::MissingRustlsServerVerifier(..))
    }
}

impl From<MissingDefaultBackend> for BackendError {
    fn from(error: MissingDefaultBackend) -> Self {
        Self {
            kind: BackendErrorKind::MissingDefaultBackend(error, Backtrace::capture()),
            enrichments: Vec::new(),
        }
    }
}

impl From<MissingRustlsCryptoProvider> for BackendError {
    fn from(error: MissingRustlsCryptoProvider) -> Self {
        Self {
            kind: BackendErrorKind::MissingRustlsCryptoProvider(error, Backtrace::capture()),
            enrichments: Vec::new(),
        }
    }
}

impl From<MissingRustlsServerVerifier> for BackendError {
    fn from(error: MissingRustlsServerVerifier) -> Self {
        Self {
            kind: BackendErrorKind::MissingRustlsServerVerifier(error, Backtrace::capture()),
            enrichments: Vec::new(),
        }
    }
}

impl From<std::convert::Infallible> for BackendError {
    fn from(error: std::convert::Infallible) -> Self {
        match error {}
    }
}

impl fmt::Debug for BackendError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("BackendError")
            .field("kind", &self.kind)
            .field("enrichments", &self.enrichments)
            .finish()
    }
}

impl fmt::Display for BackendError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let backtrace = match &self.kind {
            BackendErrorKind::Other(error) => return error.fmt(f),
            BackendErrorKind::MissingDefaultBackend(error, backtrace) => {
                error.fmt(f)?;
                backtrace
            }
            BackendErrorKind::MissingRustlsCryptoProvider(error, backtrace) => {
                error.fmt(f)?;
                backtrace
            }
            BackendErrorKind::MissingRustlsServerVerifier(error, backtrace) => {
                error.fmt(f)?;
                backtrace
            }
        };

        for entry in &self.enrichments {
            write!(f, "\n> {entry}")?;
        }

        if matches!(backtrace.status(), BacktraceStatus::Captured) {
            write!(f, "\n\nBacktrace:\n{backtrace}")?;
        }

        Ok(())
    }
}

impl Error for BackendError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match &self.kind {
            BackendErrorKind::Other(error) => error.source(),
            BackendErrorKind::MissingDefaultBackend(..)
            | BackendErrorKind::MissingRustlsCryptoProvider(..)
            | BackendErrorKind::MissingRustlsServerVerifier(..) => None,
        }
    }
}

impl Enrichable for BackendError {
    fn add_enrichment(&mut self, entry: EnrichmentEntry) {
        match &mut self.kind {
            BackendErrorKind::Other(error) => error.add_enrichment(entry),
            BackendErrorKind::MissingDefaultBackend(..)
            | BackendErrorKind::MissingRustlsCryptoProvider(..)
            | BackendErrorKind::MissingRustlsServerVerifier(..) => self.enrichments.push(entry),
        }
    }
}

impl ErrorExt for BackendError {
    fn message(&self) -> String {
        match &self.kind {
            // #[gamma::skip(literal.str_to_empty, literal.str_to_xyzzy, reason = "BackendError::other always constructs OhnoCore with a source error, so the Source::None fallback label is unreachable and makes no observable difference.")]
            BackendErrorKind::Other(error) => error.format_message("BackendError", None),
            BackendErrorKind::MissingDefaultBackend(error, _) => error.to_string(),
            BackendErrorKind::MissingRustlsCryptoProvider(error, _) => error.to_string(),
            BackendErrorKind::MissingRustlsServerVerifier(error, _) => error.to_string(),
        }
    }

    fn backtrace(&self) -> &std::backtrace::Backtrace {
        match &self.kind {
            BackendErrorKind::Other(error) => error.backtrace(),
            BackendErrorKind::MissingDefaultBackend(_, backtrace)
            | BackendErrorKind::MissingRustlsCryptoProvider(_, backtrace)
            | BackendErrorKind::MissingRustlsServerVerifier(_, backtrace) => backtrace,
        }
    }
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use std::fmt::Write as _;

    use super::*;

    static_assertions::assert_impl_all!(
        BackendError:
            From<std::convert::Infallible>,
            Send,
            Sync
    );

    /// Rejects formatting after a configured byte budget.
    struct FailingWriter {
        remaining_bytes: usize,
    }

    impl fmt::Write for FailingWriter {
        fn write_str(&mut self, s: &str) -> fmt::Result {
            if s.len() > self.remaining_bytes {
                return Err(fmt::Error);
            }

            self.remaining_bytes -= s.len();
            Ok(())
        }
    }

    #[test]
    fn backend_error_display_propagates_primary_message_write_failure() {
        let errors = [
            BackendError::from(MissingDefaultBackend),
            BackendError::from(MissingRustlsCryptoProvider),
            BackendError::from(MissingRustlsServerVerifier),
        ];

        for error in errors {
            let mut writer = FailingWriter { remaining_bytes: 0 };
            assert!(write!(&mut writer, "{error}").is_err());
        }
    }

    #[test]
    fn backend_error_display_propagates_enrichment_write_failure() {
        let mut error = BackendError::from(MissingDefaultBackend);
        let primary_message_length = error.message().len();
        error.add_enrichment(EnrichmentEntry::new("extra context", file!(), line!()));
        let mut writer = FailingWriter {
            remaining_bytes: primary_message_length,
        };

        assert!(write!(&mut writer, "{error}").is_err());
    }

    #[test]
    fn backend_error_other_display_includes_added_enrichment() {
        let mut error = BackendError::other("generic error");
        error.add_enrichment(EnrichmentEntry::new("extra context", file!(), line!()));

        assert!(error.to_string().contains("extra context"));
    }

    #[test]
    fn recoverable_backend_error_display_includes_added_enrichment() {
        let mut error = BackendError::from(MissingDefaultBackend);
        error.add_enrichment(EnrichmentEntry::new("extra context", file!(), line!()));

        assert!(error.to_string().contains("extra context"));
    }

    #[test]
    fn backend_error_other_message_preserves_source_message() {
        let error = BackendError::other("generic error");

        assert_eq!(error.message(), "generic error");
    }

    #[test]
    fn backend_error_debug_is_not_empty() {
        let error = BackendError::other("generic error");

        assert!(!format!("{error:?}").is_empty());
    }

    #[test]
    fn missing_default_backend_message_matches_display() {
        let error = BackendError::from(MissingDefaultBackend);
        let display = error.to_string();
        let message = error.message();

        assert!(!display.is_empty());
        assert_eq!(display.lines().next(), Some(message.as_str()));
    }

    #[test]
    fn missing_rustls_crypto_provider_message_matches_display() {
        let error = BackendError::from(MissingRustlsCryptoProvider);
        let display = error.to_string();
        let message = error.message();

        assert!(!display.is_empty());
        assert_eq!(display.lines().next(), Some(message.as_str()));
    }

    #[test]
    fn missing_rustls_server_verifier_message_matches_display() {
        let error = BackendError::from(MissingRustlsServerVerifier);
        let display = error.to_string();
        let message = error.message();

        assert!(!display.is_empty());
        assert_eq!(display.lines().next(), Some(message.as_str()));
    }

    #[test]
    #[cfg_attr(miri, ignore = "Miri does not support native backtrace capture")]
    fn recoverable_backend_error_display_appends_captured_backtrace_after_enrichment() {
        let mut error = BackendError {
            kind: BackendErrorKind::MissingDefaultBackend(MissingDefaultBackend, Backtrace::force_capture()),
            enrichments: Vec::new(),
        };
        let message = error.message();
        let enrichment = EnrichmentEntry::new("extra context", file!(), line!());
        let expected_prefix = format!("{message}\n> {enrichment}\n\nBacktrace:\n");
        error.add_enrichment(enrichment);

        assert_eq!(error.to_string(), format!("{expected_prefix}{}", error.backtrace()));
    }

    #[test]
    fn recoverable_backend_error_display_omits_disabled_backtrace() {
        let error = BackendError {
            kind: BackendErrorKind::MissingDefaultBackend(MissingDefaultBackend, Backtrace::disabled()),
            enrichments: Vec::new(),
        };

        assert_eq!(error.to_string(), error.message());
    }

    #[test]
    #[cfg_attr(miri, ignore = "Miri does not support native backtrace capture")]
    fn backend_error_display_propagates_backtrace_write_failure() {
        let error = BackendError {
            kind: BackendErrorKind::MissingDefaultBackend(MissingDefaultBackend, Backtrace::force_capture()),
            enrichments: Vec::new(),
        };
        let mut writer = FailingWriter {
            remaining_bytes: error.message().len(),
        };

        assert!(write!(&mut writer, "{error}").is_err());
    }

    #[test]
    fn backend_error_predicates_only_match_their_classification() {
        let errors = [
            (BackendError::from(MissingDefaultBackend), (true, false, false)),
            (BackendError::from(MissingRustlsCryptoProvider), (false, true, false)),
            (BackendError::from(MissingRustlsServerVerifier), (false, false, true)),
            (BackendError::other("generic error"), (false, false, false)),
        ];

        for (error, expected) in errors {
            assert_eq!(
                (
                    error.is_missing_default_backend(),
                    error.is_missing_rustls_crypto_provider(),
                    error.is_missing_rustls_server_certificate_verifier(),
                ),
                expected
            );
        }
    }

    #[test]
    fn recoverable_backend_errors_have_no_source() {
        assert!(BackendError::from(MissingDefaultBackend).source().is_none());
        assert!(BackendError::from(MissingRustlsCryptoProvider).source().is_none());
        assert!(BackendError::from(MissingRustlsServerVerifier).source().is_none());
    }

    #[test]
    fn backend_error_other_forwards_ohno_source() {
        let error = BackendError::other(std::io::Error::other("upstream error"));

        let source = error.source().unwrap();
        assert!(source.is::<std::io::Error>());
        assert_eq!(source.to_string(), "upstream error");
    }

    #[test]
    fn backend_errors_expose_captured_backtraces() {
        let errors = [
            BackendError::other("generic error"),
            BackendError::from(MissingDefaultBackend),
            BackendError::from(MissingRustlsCryptoProvider),
            BackendError::from(MissingRustlsServerVerifier),
        ];

        for error in errors {
            let expected_status = Backtrace::capture().status();
            assert_eq!(error.backtrace().status(), expected_status);
        }
    }

    #[test]
    #[cfg_attr(
        miri,
        ignore = "native TLS connector construction calls Windows CertOpenStore; native TLS tests cover authority override selection"
    )]
    fn native_tls_backend_prefers_exact_authority_over_host() {
        let connector = ::native_tls::TlsConnector::new().unwrap();
        let backend = NativeTlsBackend::new(
            connector,
            HashMap::from([
                ("localhost".to_owned(), "host.example.test".to_owned()),
                ("localhost:8443".to_owned(), "endpoint.example.test".to_owned()),
            ]),
        );

        assert_eq!(
            backend.server_name_for(&"localhost:8443".parse().unwrap()),
            Some("endpoint.example.test")
        );
        assert_eq!(
            backend.server_name_for(&"localhost:9443".parse().unwrap()),
            Some("host.example.test")
        );
        assert_eq!(backend.server_name_for(&"example.com".parse().unwrap()), None);
    }

    #[test]
    #[cfg_attr(
        miri,
        ignore = "native TLS connector construction calls Windows CertOpenStore; native TLS tests cover case-insensitive host overrides"
    )]
    fn native_tls_backend_matches_host_case_insensitively() {
        let connector = ::native_tls::TlsConnector::new().unwrap();
        let backend = NativeTlsBackend::new(
            connector,
            HashMap::from([
                ("example.com".to_owned(), "host.example.test".to_owned()),
                ("example.com:8443".to_owned(), "endpoint.example.test".to_owned()),
            ]),
        );

        assert_eq!(
            backend.server_name_for(&"EXAMPLE.COM:8443".parse().unwrap()),
            Some("endpoint.example.test")
        );
        assert_eq!(
            backend.server_name_for(&"EXAMPLE.COM:9443".parse().unwrap()),
            Some("host.example.test")
        );
    }

    #[test]
    #[cfg_attr(
        miri,
        ignore = "native TLS connector construction calls Windows CertOpenStore; native TLS tests cover IPv6 override keys"
    )]
    fn native_tls_backend_preserves_ipv6_brackets_in_exact_key() {
        let connector = ::native_tls::TlsConnector::new().unwrap();
        let backend = NativeTlsBackend::new(
            connector,
            HashMap::from([("[::1]:8443".to_owned(), "loopback.example.test".to_owned())]),
        );

        assert_eq!(
            backend.server_name_for(&"[::1]:8443".parse().unwrap()),
            Some("loopback.example.test")
        );
    }

    #[test]
    fn native_tls_backend_is_unwind_safe() {
        static_assertions::assert_impl_all!(
            NativeTlsBackend: std::panic::UnwindSafe,
            std::panic::RefUnwindSafe
        );
    }

    #[test]
    #[cfg_attr(
        miri,
        ignore = "native TLS connector construction calls Windows CertOpenStore; native TLS tests cover connector conversion"
    )]
    fn native_tls_connector_converts_to_backend_payload() {
        let backend: NativeTlsBackend = ::native_tls::TlsConnector::new().unwrap().into();
        assert!(backend.server_name_overrides.is_empty());
        assert!(std::ptr::eq(backend.connector(), &raw const backend.connector));
    }
}
