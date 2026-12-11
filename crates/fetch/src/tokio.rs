// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Tokio-runtime entry points for [`HttpClient`].
//!
//! [`TokioDeps`][crate::tokio::TokioDeps] contains runtime dependencies.
//! [`TokioTransportOptions`][crate::tokio::TokioTransportOptions] contains transport-specific
//! options. The factory methods create clients that use Tokio and [`fetch_hyper`].
//!
//! These APIs require the `tokio` feature and at least one TLS backend: `rustls` or `native-tls`.

use anyspawn::Spawner;
use bytesbuf::mem::{GlobalPool, OpaqueMemory};
use fetch_hyper::HyperTransportBuilder;
use fetch_options::{SocketOptions, TransportOptions};
use fetch_tls::{TlsBackend, TlsBackendBuilder};
use http::uri::Scheme;
use http_extensions::{HttpError, Result};
#[cfg(not(test))]
use hyper_util::client::legacy::connect::HttpConnector;
use hyper_util::rt::TokioIo;
use observed::Sink;
use seatbelt::RecoveryInfo;
use templated_uri::BaseUri;
use thread_aware::ThreadAware;
use tick::Clock;
use tower_service::Service as _;

use crate::custom::{CustomContext, CustomDeps, Isolation};
use crate::error_labels::LABEL_SCHEME_NOT_ALLOWED;
use crate::handlers::TransportHandler;
use crate::tls::TlsOptions;
use crate::{HttpClient, HttpClientBuilder};

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))] // Test-only connector recorder and forwarding traits.
#[path = "tokio_connector_calls.rs"]
mod connector_calls;
#[cfg(test)]
use connector_calls::HttpConnector;

/// Dependencies for HTTP operations on Tokio.
///
/// It contains the clock, the memory provider and the `observed` sink.
///
/// Set `memory` to select the provider for HTTP body allocations.
/// Cloning dependencies clones that provider, and relocation forwards to it.
#[derive(Debug, Clone, ThreadAware)]
#[fundle::deps]
pub struct TokioDeps {
    /// Clock for timing operations and timeouts.
    pub clock: Clock,
    /// Memory provider for HTTP body allocations.
    pub memory: OpaqueMemory,
    /// Sink for `observed` telemetry.
    pub sink: Sink,
}

impl TokioDeps {
    /// Creates dependencies with an application-owned clock, memory provider and sink.
    #[must_use]
    pub fn new(clock: &Clock, memory: impl Into<OpaqueMemory>, sink: Sink) -> Self {
        Self {
            memory: memory.into(),
            clock: clock.clone(),
            sink,
        }
    }

    /// Creates demo dependencies with the given clock and sink and a new global pool.
    ///
    /// Production services should use [`new`][Self::new] with an application-owned provider.
    #[must_use]
    pub fn with_clock(clock: &Clock, sink: Sink) -> Self {
        Self::new(clock, GlobalPool::new(), sink)
    }
}

/// Creates demo dependencies with a Tokio clock, a new global pool and no telemetry sink.
impl Default for TokioDeps {
    fn default() -> Self {
        Self::with_clock(&Clock::new_tokio(), Sink::noop())
    }
}

/// Options specific to the Tokio transport.
///
/// These options control the `TCP` sockets that the bundled transport opens. They are separate
/// from [`TransportOptions`] because a transport that does not own sockets cannot apply them.
///
/// Pass an instance to [`HttpClient::builder_tokio_with_options`] to apply it.
///
/// # Examples
///
/// ```
/// use fetch::options::SocketOptions;
/// use fetch::tokio::TokioTransportOptions;
///
/// let options = TokioTransportOptions::default().socket(
///     SocketOptions::default()
///         .no_delay(true)
///         .send_buffer_size(256 * 1024),
/// );
/// ```
#[derive(Debug, Clone, Default)]
#[non_exhaustive]
pub struct TokioTransportOptions {
    /// Socket options for each outbound `TCP` connection.
    pub socket: SocketOptions,
}

impl TokioTransportOptions {
    /// Sets the socket options for each outbound `TCP` connection.
    ///
    /// # Examples
    ///
    /// ```
    /// use fetch::options::SocketOptions;
    /// use fetch::tokio::TokioTransportOptions;
    ///
    /// let options = TokioTransportOptions::default().socket(SocketOptions::default().no_delay(true));
    /// assert_eq!(options.socket.no_delay, Some(true));
    /// ```
    #[must_use]
    pub fn socket(mut self, socket: SocketOptions) -> Self {
        self.socket = socket;
        self
    }
}

impl HttpClient {
    /// Creates an HTTP client builder for Tokio.
    ///
    /// This method uses the default transport-specific options. Use
    /// [`builder_tokio_with_options`][Self::builder_tokio_with_options] to pass
    /// [`TokioTransportOptions`].
    ///
    /// Available only when compiled with the `tokio` feature and a TLS backend
    /// (`rustls` and/or `native-tls`).
    pub fn builder_tokio(deps: impl Into<TokioDeps>) -> HttpClientBuilder {
        Self::builder_tokio_with_options(deps, TokioTransportOptions::default())
    }

    /// Creates an HTTP client builder for Tokio with transport-specific options.
    ///
    /// `options` contains settings that only this transport can apply. Shared settings remain on
    /// [`HttpClientBuilder`].
    ///
    /// Available only when compiled with the `tokio` feature and a TLS backend
    /// (`rustls` and/or `native-tls`).
    ///
    /// # Examples
    ///
    /// ```
    /// # use fetch::HttpClient;
    /// # use fetch::options::SocketOptions;
    /// # use fetch::tokio::{TokioDeps, TokioTransportOptions};
    /// # use observed::Sink;
    /// # fn build() -> fetch::HttpClientBuilder {
    /// // An application passes its own sink. `Sink::noop()` drops every event.
    /// HttpClient::builder_tokio_with_options(
    ///     TokioDeps::new(
    ///         &tick::Clock::new_tokio(),
    ///         bytesbuf::mem::GlobalPool::new(),
    ///         Sink::noop(),
    ///     ),
    ///     TokioTransportOptions::default().socket(SocketOptions::default().no_delay(true)),
    /// )
    /// # }
    /// ```
    pub fn builder_tokio_with_options(deps: impl Into<TokioDeps>, options: TokioTransportOptions) -> HttpClientBuilder {
        create_tokio_builder_with_options(deps.into(), options, |cx, options| {
            TransportHandler(build_tokio_handler(cx, options).into())
        })
    }

    /// Creates an HTTP client for Tokio.
    ///
    /// This method creates demo dependencies with the default transport and pipeline configuration.
    /// Production services should use [`builder_tokio`][Self::builder_tokio] with application-owned
    /// memory and sink dependencies.
    ///
    /// Available only when compiled with the `tokio` feature and a TLS backend
    /// (`rustls` and/or `native-tls`).
    ///
    /// # Panics
    ///
    /// Panics if called outside of a Tokio runtime context.
    #[must_use]
    pub fn new_tokio() -> Self {
        Self::builder_tokio(TokioDeps::default()).build()
    }
}

fn create_tokio_builder_with_options(
    deps: TokioDeps,
    options: TokioTransportOptions,
    factory: impl Fn(CustomContext<TokioDeps>, &TokioTransportOptions) -> TransportHandler + Send + Sync + 'static,
) -> HttpClientBuilder {
    create_tokio_builder(deps, move |cx| factory(cx, &options))
}

/// Shares Tokio dependency forwarding with tests that supply a controlled transport.
fn create_tokio_builder(
    deps: TokioDeps,
    factory: impl Fn(CustomContext<TokioDeps>) -> TransportHandler + Send + Sync + 'static,
) -> HttpClientBuilder {
    let clock = deps.clock.clone();
    let memory = deps.memory.clone();
    let sink = deps.sink.clone();

    HttpClient::builder_custom_internal(
        crate::constants::TOKIO_RUNTIME_NAME,
        crate::constants::HYPER_TRANSPORT_NAME,
        factory,
        Isolation::Shared,
        CustomDeps {
            clock,
            memory,
            sink,
            extras: deps,
        },
    )
}

/// Plain-TCP connector for the Tokio transport.
///
/// Opens a TCP stream to the request authority. The transport adds TLS.
///
/// [`HttpConnector`] performs name resolution and RFC 6555 address-family fallback for hosts with
/// IPv4 and IPv6 addresses. It starts the fallback family after its delay, or immediately after the
/// preferred family fails. This type converts [`BaseUri`] into [`http::Uri`] and applies
/// [`SocketOptions`] through hyper.
///
/// Hyper logs rejected socket options but does not fail the connection.
#[derive(Clone, Debug)]
struct TokioConnector {
    connector: HttpConnector,
}

impl TokioConnector {
    /// Builds a connector that attempts `options` for every connection it opens.
    fn new(options: SocketOptions) -> Self {
        let mut connector = HttpConnector::new();

        // The transport adds TLS after this connector. HTTPS targets retain their scheme, so
        // enforce_http(true) rejects them. execute validates the scheme instead.
        connector.enforce_http(false);

        if let Some(no_delay) = options.no_delay {
            connector.set_nodelay(no_delay);
        }

        connector.set_send_buffer_size(options.send_buffer_size.map(widen_socket_buffer_size));
        connector.set_recv_buffer_size(options.receive_buffer_size.map(widen_socket_buffer_size));

        // ClientConnector applies one connect_timeout to resolution and all connection attempts.

        Self { connector }
    }
}

impl layered::Service<BaseUri> for TokioConnector {
    type Out = Result<TokioIo<::tokio::net::TcpStream>>;

    async fn execute(&self, input: BaseUri) -> Self::Out {
        // RequestFilter::HttpAndHttps admits any scheme. Because enforce_http(false) disables the
        // hyper guard, this guard rejects FTP before dialing.
        let scheme = input.origin().scheme();
        if scheme != &Scheme::HTTP && scheme != &Scheme::HTTPS {
            return Err(HttpError::other(
                format!("the connector supports only http and https, not '{scheme}'"),
                RecoveryInfo::never(),
                LABEL_SCHEME_NOT_ALLOWED,
            ));
        }

        // Resolve the port through templated_uri instead of the hyper scheme defaults.
        // #[gamma::skip(try.propagate_to_unwrap, tag = "equivalent", reason = "the preceding scheme guard permits only http and https, which both have a default effective port")]
        let port = input.try_effective_port()?;
        let uri = http::Uri::from(input.with_port(port));

        // HttpConnector needs &mut self. Its clone shares configuration and has no resolver state.
        let mut connector = self.connector.clone();

        // #[gamma::skip(try.propagate_to_unwrap, tag = "equivalent", reason = "the concrete HttpConnector uses GaiResolver whose poll_ready always returns Ready(Ok(())); no readiness error can propagate")]
        std::future::poll_fn(|cx| connector.poll_ready(cx))
            .await
            .map_err(map_connect_error)?;

        connector.call(uri).await.map_err(map_connect_error)
    }
}

/// Widens a socket buffer size for hyper's `usize`-typed setters.
#[inline]
fn widen_socket_buffer_size(size: u32) -> usize {
    usize::try_from(size).expect("fetch supports only targets with pointers at least 32 bits wide")
}

/// Converts a connector failure into an [`HttpError`].
///
/// A hyper connect error contains only a static summary. This function reads the underlying
/// [`std::io::Error`] from the source chain. The resulting label and retry classification then
/// match a directly propagated I/O error.
///
/// This function is generic because hyper does not expose a name for its error type. It is called
/// only with that type.
fn map_connect_error<E: std::error::Error + Send + Sync + 'static>(error: E) -> HttpError {
    let kind = io_error_kind(&error);
    std::io::Error::new(kind, error).into()
}

/// Finds the [`std::io::ErrorKind`] of the first [`std::io::Error`] in `error`'s source chain.
///
/// If the chain has no I/O error, returns [`std::io::ErrorKind::Other`].
/// [`RecoveryInfo`] classifies it as never recoverable. A hyper connect error without an I/O cause
/// reports a permanent malformed target, such as a missing scheme or host.
fn io_error_kind(mut error: &(dyn std::error::Error + 'static)) -> std::io::ErrorKind {
    loop {
        if let Some(io_error) = error.downcast_ref::<std::io::Error>() {
            return io_error.kind();
        }

        match error.source() {
            Some(source) => error = source,
            None => return std::io::ErrorKind::Other,
        }
    }
}

fn build_tokio_handler(cx: CustomContext<TokioDeps>, options: &TokioTransportOptions) -> fetch_hyper::HyperTransport {
    let tls_backend = build_tls_backend(&cx.options, cx.tls);
    let connector = TokioConnector::new(options.socket);

    HyperTransportBuilder::new(connector, Spawner::new_tokio(None), cx.clock, cx.body_builder, cx.options, cx.sink)
        .pool_index(cx.pool_index)
        .client_attributes(cx.runtime, cx.transport, cx.client_name)
        .build(tls_backend)
}

/// Builds a [`TlsBackend`] from the client [`TlsOptions`].
///
/// With `rustls`, defaults use the installed provider and the platform trust store.
/// The `tls` feature supplies an `aws-lc-rs` fallback. Complete caller configuration needs neither.
/// If only `native-tls` is enabled, native TLS is the default.
fn build_tls_backend(options: &TransportOptions, tls: TlsOptions) -> TlsBackend {
    let mut builder = TlsBackendBuilder::new();
    if !options.supported_http_versions.is_empty() {
        builder = builder.supported_http_versions(&options.supported_http_versions);
    }

    #[cfg(any(feature = "rustls", test))]
    {
        let provider = ::rustls::crypto::CryptoProvider::get_default().cloned();
        #[cfg(any(feature = "tls", test))]
        let provider = provider.or_else(|| Some(std::sync::Arc::new(::rustls::crypto::aws_lc_rs::default_provider())));
        builder = with_rustls_default(builder, provider);
    }

    #[cfg(all(feature = "native-tls", not(any(feature = "rustls", test))))]
    let builder = with_native_tls_default(builder);

    // Transport build is infallible, so invalid TlsOptions are a programming error reported
    // during client construction.
    builder
        .build_backend(tls)
        .expect(
            "TLS backend construction must succeed for the configured TlsOptions. For rustls, enable the `tls` feature, \
             install a crypto provider, or supply complete TlsOptions with a provider and certificate verifier or a preconfigured ClientConfig",
        )
}

#[cfg(any(feature = "rustls", test))]
fn with_rustls_default(
    builder: TlsBackendBuilder,
    provider: Option<std::sync::Arc<::rustls::crypto::CryptoProvider>>,
) -> TlsBackendBuilder {
    let builder = builder.defaults_to_rustls();
    if let Some(provider) = provider {
        let verifier = std::sync::Arc::new(
            rustls_platform_verifier::Verifier::new(std::sync::Arc::clone(&provider))
                .expect("the platform certificate verifier must initialize with the selected crypto provider"),
        );
        builder.configure_rustls(provider, verifier)
    } else {
        builder
    }
}

#[cfg(any(test, all(feature = "native-tls", not(feature = "rustls"))))]
fn with_native_tls_default(builder: TlsBackendBuilder) -> TlsBackendBuilder {
    builder.defaults_to_native_tls()
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use std::sync::{Arc, Mutex};
    use std::time::{Duration, SystemTime};

    use bytesbuf::mem::{CallbackMemory, GlobalPool, HasMemory as _, Memory as _, OpaqueMemory};
    use http::StatusCode;
    use http_extensions::FakeHandler;
    use observed::{Sink, SinkId};
    use thread_aware::{Relocator, unaware};
    use tick::{Clock, ClockControl};

    use super::{HttpConnector, SocketOptions, TokioConnector, widen_socket_buffer_size};

    static_assertions::assert_impl_all!(super::TokioDeps: Default);

    #[test]
    fn absent_provider_keeps_rustls_selected_and_reports_the_missing_provider() {
        let builder = super::with_rustls_default(super::TlsBackendBuilder::new(), None);
        let error = builder.build_backend(super::TlsOptions::default()).unwrap_err();

        assert!(error.to_string().contains("No rustls crypto provider was provided"), "{error}");
    }

    #[test]
    #[cfg_attr(miri, ignore = "native tests cover platform TLS initialization and default backend selection")]
    fn native_tls_default_is_used_when_no_backend_is_explicit() {
        let builder = super::with_native_tls_default(super::TlsBackendBuilder::new());
        let backend = builder.build_backend(super::TlsOptions::default()).unwrap();

        assert!(matches!(backend, super::TlsBackend::NativeTls(_)));
    }

    #[test]
    #[cfg_attr(miri, ignore = "native tests cover platform TLS initialization and socket option forwarding")]
    fn public_tokio_builder_forwards_every_socket_option_without_dialing() {
        for socket in [
            SocketOptions::default()
                .no_delay(false)
                .send_buffer_size(0)
                .receive_buffer_size(u32::MAX),
            SocketOptions::default().no_delay(true).send_buffer_size(31).receive_buffer_size(47),
        ] {
            let _client = crate::HttpClient::builder_tokio_with_options(
                super::TokioDeps::with_clock(&Clock::new_frozen(), Sink::noop()),
                super::TokioTransportOptions::default().socket(socket),
            )
            .minimal_pipeline()
            .build();
            let observed = super::connector_calls::observed().unwrap();
            assert_eq!(observed.no_delay, socket.no_delay);
            assert_eq!(observed.send_buffer_size, socket.send_buffer_size);
            assert_eq!(observed.receive_buffer_size, socket.receive_buffer_size);
        }
    }

    #[test]
    #[cfg_attr(miri, ignore = "native tests cover platform TLS initialization and ALPN configuration")]
    fn tls_backend_preserves_explicit_alpn_preference() {
        for versions in [vec![http::Version::HTTP_2], vec![http::Version::HTTP_11]] {
            let mut options = fetch_options::TransportOptions::default();
            options.supported_http_versions = versions.clone();
            let backend = super::build_tls_backend(&options, crate::tls::TlsOptions::default());
            let fetch_tls::TlsBackend::Rustls(config) = backend else {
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
    fn socket_buffer_sizes_are_forwarded_before_connecting() {
        for options in [
            SocketOptions::default().send_buffer_size(12_345),
            SocketOptions::default().receive_buffer_size(23_456),
        ] {
            let actual = TokioConnector::new(options);
            let mut expected = HttpConnector::new();
            expected.enforce_http(false);
            expected.set_send_buffer_size(options.send_buffer_size.map(widen_socket_buffer_size));
            expected.set_recv_buffer_size(options.receive_buffer_size.map(widen_socket_buffer_size));
            assert_eq!(format!("{:?}", actual.connector), format!("{expected:?}"));
        }
    }

    use super::{TokioDeps, create_tokio_builder};
    use crate::handlers::TransportHandler;
    use crate::pipeline::Pipeline;
    use crate::{HttpClient, HttpResponseBuilder};

    #[test]
    fn tokio_builder_factory_receives_the_nondefault_transport_options() {
        let seen = Arc::new(Mutex::new(Vec::new()));
        let observed = Arc::clone(&seen);
        let options =
            super::TokioTransportOptions::default().socket(SocketOptions::default().send_buffer_size(123).receive_buffer_size(456));
        let _client = super::create_tokio_builder_with_options(
            TokioDeps::with_clock(&Clock::new_frozen(), Sink::noop()),
            options,
            move |_, actual| {
                observed
                    .lock()
                    .unwrap()
                    .push((actual.socket.send_buffer_size, actual.socket.receive_buffer_size));
                TransportHandler::new(FakeHandler::from_fn(|_| HttpResponseBuilder::new_fake().build()))
            },
        )
        .minimal_pipeline()
        .build();
        assert_eq!(*seen.lock().unwrap(), [(Some(123), Some(456))]);
    }

    /// Observes client allocations through the Tokio dependency conversion in ordinary test builds.
    #[test]
    fn tokio_dependencies_preserve_caller_selected_memory() {
        let reservations = Arc::new(Mutex::new(Vec::new()));
        let memory = CallbackMemory::new(unaware(Arc::clone(&reservations)), |reservations, min_bytes| {
            reservations.lock().unwrap().push(min_bytes);
            GlobalPool::new().reserve(min_bytes)
        });
        let client = create_tokio_builder(
            TokioDeps {
                clock: Clock::new_frozen(),
                memory: OpaqueMemory::new(memory),
                sink: Sink::noop(),
            },
            |cx| {
                // Exercise both factory inputs without initializing TLS or opening sockets.
                assert!(cx.body_builder.reserve(17).capacity() >= 17);
                assert!(cx.extras.memory.reserve(19).capacity() >= 19);
                TransportHandler::new(FakeHandler::from_fn(|_| HttpResponseBuilder::new_fake().build()))
            },
        )
        .minimal_pipeline()
        .build();
        let cloned = client.clone();

        // Different ordinary requests distinguish the access paths, not pool boundaries.
        assert!(client.reserve(29).capacity() >= 29);
        assert!(client.memory().reserve(31).capacity() >= 31);
        assert!(cloned.reserve(37).capacity() >= 37);
        assert_eq!(*reservations.lock().unwrap(), [17, 19, 29, 31, 37]);
    }

    #[test]
    #[cfg_attr(miri, ignore = "native tests cover platform TLS initialization and deps forwarding")]
    fn tokio_deps_with_clock_keeps_clock_and_sink() {
        let time = SystemTime::UNIX_EPOCH + Duration::from_secs(1_000_000);
        let deps = TokioDeps::with_clock(&ClockControl::new_at(time).to_clock(), Sink::builder("tokio_with_clock").build());
        let seen = Arc::new(Mutex::new(Vec::new()));
        let seen_in_pipeline = Arc::clone(&seen);

        let _client = HttpClient::builder_tokio(deps)
            .custom_pipeline(move |dispatch, context| {
                seen_in_pipeline
                    .lock()
                    .unwrap()
                    .push((context.clock().system_time(), context.sink().id()));
                dispatch
            })
            .build();

        assert_eq!(*seen.lock().unwrap(), [(time, SinkId::new("tokio_with_clock"))]);
    }

    #[cfg_attr(miri, ignore)]
    #[tokio::test]
    async fn test_builder_tokio() {
        let clock = Clock::new_tokio();
        let client = HttpClient::builder_tokio(TokioDeps::with_clock(&clock, Sink::noop()))
            .minimal_pipeline()
            .build();

        assert!(matches!(client.pipeline(), Pipeline::Minimal(_)));

        if let Pipeline::Minimal(dispatch) = client.pipeline() {
            assert!(matches!(dispatch.mode, crate::handlers::DispatchMode::Single(_)));
        }
    }

    #[cfg_attr(miri, ignore)]
    #[test]
    fn tokio_transport_options_default() {
        insta::assert_debug_snapshot!(super::TokioTransportOptions::default());
    }

    #[cfg_attr(miri, ignore)]
    #[test]
    fn configure_tokio_transport_options() {
        let options = super::TokioTransportOptions::default().socket(fetch_options::SocketOptions::default().no_delay(true));

        assert_eq!(options.socket.no_delay, Some(true));
    }

    #[cfg_attr(miri, ignore)]
    #[test]
    fn socket_buffer_sizes_are_widened_verbatim() {
        assert_eq!(super::widen_socket_buffer_size(0), 0);
        assert_eq!(super::widen_socket_buffer_size(1), 1);
        assert_eq!(super::widen_socket_buffer_size(u32::MAX), u32::MAX as usize);
    }

    #[cfg_attr(miri, ignore)]
    #[test]
    fn assert_tokio_transport_options_type() {
        static_assertions::assert_impl_all!(
            super::TokioTransportOptions: Send,
            Sync,
            Clone,
            std::fmt::Debug,
            Default
        );
    }

    #[cfg_attr(miri, ignore)]
    #[tokio::test]
    async fn test_new_tokio() {
        let clock = Clock::new_tokio();
        let client = HttpClient::builder_tokio(TokioDeps::with_clock(&clock, Sink::noop())).build();

        assert!(client.pipeline().is_standard());
    }

    #[cfg_attr(miri, ignore)]
    #[tokio::test]
    async fn new_tokio_uses_default_deps() {
        // new_tokio uses TokioDeps::new, Clock::new_tokio, and the standard pipeline.
        let client = HttpClient::new_tokio();

        assert!(client.pipeline().is_standard());
    }

    #[cfg_attr(miri, ignore)]
    #[tokio::test]
    async fn tokio_client_works_after_relocation() {
        let clock = Clock::new_tokio();

        let mut client = HttpClient::builder_tokio(TokioDeps::with_clock(&clock, Sink::noop()))
            .custom_pipeline(|_root, _ctx| FakeHandler::from_fn(|_request| HttpResponseBuilder::new_fake().status(StatusCode::OK).build()))
            .build();

        // Send a request before relocation.
        let response = client.get("https://example.com").fetch().await.unwrap();
        assert_eq!(response.status(), StatusCode::OK);

        // Move the client to another thread coordinate.
        _ = Relocator::between_threads().source(false).relocate(&mut client);

        // Send a request after relocation.
        let response = client.get("https://example.com/after-relocation").fetch().await.unwrap();
        assert_eq!(response.status(), StatusCode::OK);
    }

    #[cfg_attr(miri, ignore)]
    #[test]
    fn build_tls_backend_skips_empty_supported_http_versions() {
        use fetch_options::TransportOptions;

        use crate::tls::TlsOptions;

        // An empty supported_http_versions list means no preference. Do not pass it to
        // TlsBackendBuilder::supported_http_versions because that method panics on an empty slice.
        let mut options = TransportOptions::default();
        options.supported_http_versions = Vec::new();

        // Skip the empty list.
        let _backend = super::build_tls_backend(&options, TlsOptions::default());
    }

    /// Dials `127.0.0.1:port` over `http` through a [`TokioConnector`] configured with `options`.
    async fn connect_with(options: fetch_options::SocketOptions, port: u16) -> http_extensions::Result<tokio::net::TcpStream> {
        connect_to(options, &format!("http://127.0.0.1:{port}")).await
    }

    /// Dials `uri` through a [`TokioConnector`] configured with `options`.
    async fn connect_to(options: fetch_options::SocketOptions, uri: &str) -> http_extensions::Result<tokio::net::TcpStream> {
        use layered::Service as _;

        let base_uri = templated_uri::BaseUri::try_from(uri)?;

        super::TokioConnector::new(options)
            .execute(base_uri)
            .await
            .map(hyper_util::rt::TokioIo::into_inner)
    }

    #[cfg_attr(miri, ignore)]
    #[tokio::test]
    async fn connector_connects_with_default_options() -> http_extensions::Result<()> {
        use fetch_options::SocketOptions;

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let port = listener.local_addr()?.port();

        // Default options request no tuning and leave the effective behavior to lower layers.
        let stream = connect_with(SocketOptions::default(), port).await?;
        assert_eq!(stream.peer_addr()?.port(), port);
        Ok(())
    }

    #[cfg_attr(miri, ignore)]
    #[tokio::test]
    async fn connector_applies_no_delay() -> http_extensions::Result<()> {
        use fetch_options::SocketOptions;

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let port = listener.local_addr()?.port();

        // `no_delay` is applied to the connected stream, so it is observable on the result.
        let stream = connect_with(SocketOptions::default().no_delay(true), port).await?;
        assert!(stream.nodelay()?);

        let stream = connect_with(SocketOptions::default().no_delay(false), port).await?;
        assert!(!stream.nodelay()?);

        Ok(())
    }

    #[cfg_attr(miri, ignore)]
    #[tokio::test]
    async fn connector_connects_with_all_options_set() -> http_extensions::Result<()> {
        use fetch_options::SocketOptions;

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let port = listener.local_addr()?.port();

        // The kernel is free to clamp or scale the requested buffer sizes, and hyper only warns
        // when it rejects one outright, so the sizes are not observable on the result. What is
        // asserted is that requesting them does not prevent the connection from being made.
        let options = SocketOptions::default()
            .receive_buffer_size(64 * 1024)
            .send_buffer_size(64 * 1024)
            .no_delay(true);

        let stream = connect_with(options, port).await?;
        assert_eq!(stream.peer_addr()?.port(), port);
        assert!(stream.nodelay()?);
        Ok(())
    }

    #[cfg_attr(miri, ignore)]
    #[tokio::test]
    async fn connector_accepts_https_targets() -> http_extensions::Result<()> {
        use fetch_options::SocketOptions;

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let port = listener.local_addr()?.port();

        // The transport adds TLS after this connector. HTTPS targets retain their scheme but this
        // connector must open plain TCP. Therefore, enforce_http(false) is required.
        let stream = connect_to(SocketOptions::default(), &format!("https://127.0.0.1:{port}")).await?;

        assert_eq!(stream.peer_addr()?.port(), port);
        Ok(())
    }

    #[cfg_attr(miri, ignore)]
    #[tokio::test]
    async fn connector_rejects_non_http_schemes() -> http_extensions::Result<()> {
        use ohno::Labeled as _;
        use seatbelt::{Recovery as _, RecoveryKind};

        // RequestFilter::HttpAndHttps admits any scheme and enforce_http(false) disables the hyper
        // check. The explicit guard rejects FTP before dialing. The explicit port makes the scheme
        // guard, not default-port resolution, reject the request.
        let error = connect_to(fetch_options::SocketOptions::default(), "ftp://127.0.0.1:21")
            .await
            .expect_err("the connector rejects every non-HTTP scheme before dialing");

        assert_eq!(error.label().as_str(), "scheme_not_allowed");
        assert!(
            error.to_string().contains("'ftp'"),
            "the diagnostic must identify the rejected scheme: {error}"
        );
        assert_eq!(error.recovery().kind(), RecoveryKind::Never);
        Ok(())
    }

    #[cfg_attr(miri, ignore)]
    #[tokio::test]
    async fn connector_surfaces_connect_failure_as_recoverable_io_error() -> http_extensions::Result<()> {
        use seatbelt::{Recovery as _, RecoveryInfo};

        // Drop the listener so the connection fails. Another process can bind the port during the
        // short interval before the connection, but that interval is only a few microseconds.
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let port = listener.local_addr()?.port();
        drop(listener);

        let error = connect_with(fetch_options::SocketOptions::default().send_buffer_size(64 * 1024), port)
            .await
            .expect_err("the listener was dropped before dialing, so the connection must be refused");

        // hyper's own `Display` is only a static summary, so the operating system detail has to
        // survive in the source chain for the message to be diagnosable at all.
        assert!(
            std::error::Error::source(&error).is_some(),
            "the underlying I/O cause must be preserved, got: {error}"
        );
        assert_eq!(
            error.recovery().kind(),
            RecoveryInfo::from(std::io::ErrorKind::ConnectionRefused).kind(),
            "the refused connection must keep the recovery classification of a plain I/O error"
        );
        Ok(())
    }

    /// An error that is not itself an [`std::io::Error`] but wraps one, mirroring the shape of
    /// hyper's connect error.
    #[derive(Debug)]
    struct WrappingError(std::io::Error);

    impl std::fmt::Display for WrappingError {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.write_str("tcp connect error")
        }
    }

    impl std::error::Error for WrappingError {
        fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
            Some(&self.0)
        }
    }

    #[cfg_attr(miri, ignore)]
    #[test]
    fn io_error_kind_walks_the_source_chain() {
        // hyper's connect error is not an `io::Error` and only carries a static message, so the
        // kind has to be recovered from its source rather than from the outermost error.
        let wrapped = WrappingError(std::io::Error::new(std::io::ErrorKind::TimedOut, "timed out"));
        assert_eq!(super::io_error_kind(&wrapped), std::io::ErrorKind::TimedOut);

        // An error that is itself an I/O error is matched without walking any further.
        let direct = std::io::Error::new(std::io::ErrorKind::ConnectionRefused, "refused");
        assert_eq!(super::io_error_kind(&direct), std::io::ErrorKind::ConnectionRefused);

        // An error chain without any I/O error falls back to the conservative default.
        let opaque = http::Uri::try_from("::not a uri::").unwrap_err();
        assert_eq!(super::io_error_kind(&opaque), std::io::ErrorKind::Other);
    }
}
