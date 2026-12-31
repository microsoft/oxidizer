// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Runs [`HttpClient`] operations on the Tokio runtime.
//!
//! Create [`TokioDeps`](crate::tokio::TokioDeps) with application-owned resources, then pass them to a Tokio builder.
//! [`TokioTransportOptions`](crate::tokio::TokioTransportOptions) configures the transport's TCP sockets. Shared pipeline and transport
//! settings remain on [`HttpClientBuilder`].
//!
//! Enable the `tokio` feature and at least one TLS backend: `rustls` or `native-tls`.

use anyspawn::Spawner;
use bytesbuf::alloc::BufferAllocator;
use fetch_hyper::HyperTransportBuilder;
use fetch_options::SocketOptions;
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
use tower_service::Service;

use crate::custom::{CustomContext, CustomDeps, Isolation, TelemetryLabels};
use crate::error_labels::LABEL_SCHEME_NOT_ALLOWED;
use crate::handlers::TransportHandler;
use crate::{HttpClient, HttpClientBuilder};

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))] // Test-only connector recorder and forwarding traits.
mod connector_calls;
#[cfg(test)]
use connector_calls::HttpConnector;

/// Dependencies for HTTP operations on Tokio.
///
/// Production services should use [`new`](Self::new) or [`new_in`](Self::new_in) with
/// application-owned resources, then pass these dependencies to a Tokio client builder.
///
/// Clones retain the same resource handles.
///
/// [`with_clock`](Self::with_clock) and `Default` are convenience paths for examples and demos.
/// They use [`BufferAllocator::global()`]; `Default` also creates a Tokio clock and a no-op sink.
#[derive(Debug, Clone, ThreadAware)]
#[fundle::deps]
pub struct TokioDeps {
    /// Clock for timing operations and timeouts.
    pub clock: Clock,
    /// Allocator for HTTP body allocations.
    #[thread_aware(skip)]
    pub allocator: BufferAllocator,
    /// Sink for `observed` telemetry.
    pub sink: Sink,
}

impl TokioDeps {
    /// Creates dependencies with an application-owned clock and sink using the global allocator.
    #[must_use]
    pub fn new(clock: &Clock, sink: Sink) -> Self {
        Self::new_in(clock, BufferAllocator::global(), sink)
    }

    /// Creates dependencies with an application-owned clock, allocator and sink.
    #[must_use]
    pub fn new_in(clock: &Clock, allocator: impl Into<BufferAllocator>, sink: Sink) -> Self {
        Self {
            allocator: allocator.into(),
            clock: clock.clone(),
            sink,
        }
    }

    /// Creates example and demo dependencies with the given clock and sink and the global allocator.
    ///
    /// Production services should use [`new`](Self::new) or [`new_in`](Self::new_in) with
    /// application-owned resources.
    #[must_use]
    pub fn with_clock(clock: &Clock, sink: Sink) -> Self {
        Self::new(clock, sink)
    }
}

/// Creates example and demo dependencies with default resources.
///
/// This convenience implementation creates a Tokio clock, uses [`BufferAllocator::global()`], and
/// selects the no-op `Sink::noop()` telemetry sink. Production services should use
/// [`TokioDeps::new`] or [`TokioDeps::new_in`] with application-owned resources.
impl Default for TokioDeps {
    fn default() -> Self {
        Self::with_clock(&Clock::new_tokio(), Sink::noop())
    }
}

/// Configures the bundled Tokio transport.
///
/// The transport applies these options when it opens outbound TCP sockets. Shared pipeline and
/// transport settings remain on [`HttpClientBuilder`].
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
    /// Controls each outbound TCP connection.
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
    /// Creates a Tokio client builder with default transport options.
    ///
    /// Use [`builder_tokio_with_options`](Self::builder_tokio_with_options) to configure the
    /// transport's TCP sockets. Production services should supply application-owned dependencies.
    pub fn builder_tokio(deps: impl Into<TokioDeps>) -> HttpClientBuilder {
        Self::builder_tokio_with_options(deps, TokioTransportOptions::default())
    }

    /// Creates a Tokio client builder with transport-specific options.
    ///
    /// Shared pipeline and transport settings remain on [`HttpClientBuilder`]. Production services
    /// should supply application-owned dependencies.
    ///
    /// # Panics
    ///
    /// [`HttpClientBuilder::build`] panics if TLS setup fails. Constructing a builder with
    /// caller-supplied dependencies does not require an active Tokio runtime. Requests require a
    /// suitable Tokio runtime with I/O enabled at execution time.
    ///
    /// # Examples
    ///
    /// ```
    /// # use fetch::HttpClient;
    /// # use fetch::options::SocketOptions;
    /// # use fetch::tokio::{TokioDeps, TokioTransportOptions};
    /// # use observed::Sink;
    /// # use tick::Clock;
    /// # fn build(clock: Clock) -> fetch::HttpClientBuilder {
    /// // An application passes its own sink. `Sink::noop()` drops every event.
    /// HttpClient::builder_tokio_with_options(
    ///     TokioDeps::new(&clock, Sink::noop()),
    ///     TokioTransportOptions::default().socket(SocketOptions::default().no_delay(true)),
    /// )
    /// # }
    /// ```
    pub fn builder_tokio_with_options(deps: impl Into<TokioDeps>, options: TokioTransportOptions) -> HttpClientBuilder {
        create_tokio_builder_with_options(deps.into(), options, |cx, options| {
            TransportHandler(build_tokio_handler(cx, options).into())
        })
    }

    /// Creates a Tokio client with default transport and pipeline settings.
    ///
    /// This convenience constructor is for examples and demos. It selects a Tokio clock,
    /// [`BufferAllocator::global()`], and the no-op `Sink::noop()` telemetry sink. Production
    /// services should use [`HttpClient::builder_tokio`] or
    /// [`HttpClient::builder_tokio_with_options`] with [`TokioDeps::new`] or [`TokioDeps::new_in`]
    /// and application-owned resources.
    ///
    /// # Panics
    ///
    /// Panics if TLS setup fails or if no active Tokio runtime is available for the default
    /// [`TokioDeps`] clock task.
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
    let allocator = deps.allocator.clone();
    let sink = deps.sink.clone();

    HttpClient::builder_custom_internal(
        TelemetryLabels {
            runtime: crate::constants::TOKIO_RUNTIME_NAME.into(),
            transport: crate::constants::HYPER_TRANSPORT_NAME.into(),
            io: crate::constants::TOKIO_IO_NAME.into(),
        },
        factory,
        Isolation::Shared,
        CustomDeps {
            clock,
            allocator,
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
        // HttpConnector needs &mut self. Its clone shares configuration and has no resolver state.
        let mut connector = self.connector.clone();
        execute_with_connector(&mut connector, input).await
    }
}

/// Applies the Tokio connector's URI policy and forwards the connection operation.
async fn execute_with_connector<C>(connector: &mut C, input: BaseUri) -> Result<C::Response>
where
    C: Service<http::Uri>,
    C::Error: std::error::Error + Send + Sync + 'static,
{
    // RequestFilter::HttpAndHttps admits any scheme. Because enforce_http(false) disables the
    // hyper guard, this guard rejects every other scheme before dialing.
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

    std::future::poll_fn(|cx| connector.poll_ready(cx))
        .await
        .map_err(map_connect_error)?;

    connector.call(uri).await.map_err(map_connect_error)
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
    let tls_backend = crate::tls::build_tls_backend(&cx.options, cx.tls);
    let connector = TokioConnector::new(options.socket);

    HyperTransportBuilder::new(connector, Spawner::new_tokio(None), cx.clock, cx.body_builder, cx.options, cx.sink)
        .pool_index(cx.pool_index)
        .client_attributes(cx.runtime, cx.transport, cx.io, cx.client_name)
        .build(tls_backend)
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use std::alloc::{AllocError, Allocator, Global, Layout};
    use std::future::Ready;
    use std::ptr::NonNull;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{Arc, Mutex};
    use std::task::{Context, Poll};
    use std::time::{Duration, SystemTime};

    use bytesbuf::BytesBuf;
    use bytesbuf::alloc::BufferAllocator;
    use future_assert::FutureTestExt as _;
    use http::StatusCode;
    use http_extensions::FakeHandler;
    use layered::Service as _;
    use observed::{Sink, SinkId};
    use thread_aware::Relocator;
    use tick::{Clock, ClockControl};

    use super::{SocketOptions, TokioConnector};

    static_assertions::assert_impl_all!(super::TokioDeps: Default);

    #[tokio::test]
    #[cfg_attr(miri, ignore = "real loopback TCP sockets require unsupported OS access under Miri")]
    async fn connected_socket_preserves_nodelay_and_accepts_all_options() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();

        for (scheme, nodelay) in [("http", false), ("https", true)] {
            let endpoint = format!("{scheme}://{address}");
            let options = SocketOptions::default()
                .receive_buffer_size(64 * 1024)
                .send_buffer_size(64 * 1024)
                .no_delay(nodelay);
            let input = super::BaseUri::try_from(endpoint.as_str()).unwrap();
            let socket = TokioConnector::new(options).execute(input).await.unwrap();

            assert_eq!(socket.into_inner().nodelay().unwrap(), nodelay);
        }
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

    use super::{TokioDeps, create_tokio_builder};
    use crate::handlers::TransportHandler;
    use crate::pipeline::Pipeline;
    use crate::{HttpClient, HttpResponseBuilder};

    // This runtime omits Tokio's I/O and time drivers for Miri compatibility.
    // It is only for runtime-context construction and in-process fake requests.
    fn run_tokio(future: impl Future<Output = ()>) {
        let runtime = tokio::runtime::Builder::new_current_thread().build().unwrap();
        runtime.block_on(future);
    }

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
    fn tokio_dependencies_preserve_caller_selected_allocator() {
        #[derive(Clone, Debug)]
        struct CountingAlloc(Arc<Mutex<Vec<usize>>>);

        // SAFETY: delegates directly to Global.
        unsafe impl Allocator for CountingAlloc {
            fn allocate(&self, layout: Layout) -> Result<NonNull<[u8]>, AllocError> {
                self.0.lock().unwrap().push(layout.size());
                Global.allocate(layout)
            }

            unsafe fn deallocate(&self, ptr: NonNull<u8>, layout: Layout) {
                // SAFETY: forwarded to Global with identical ptr/layout.
                unsafe { Global.deallocate(ptr, layout) }
            }
        }

        let allocations = Arc::new(Mutex::new(Vec::new()));
        let alloc = BufferAllocator::new(CountingAlloc(Arc::clone(&allocations)));
        let client = create_tokio_builder(
            TokioDeps {
                clock: Clock::new_frozen(),
                allocator: alloc,
                sink: Sink::noop(),
            },
            |cx| {
                // Exercise both factory inputs without initializing TLS or opening sockets.
                assert!(BytesBuf::with_capacity_in(17, cx.body_builder.allocator().clone()).capacity() >= 17);
                assert!(BytesBuf::with_capacity_in(19, cx.extras.allocator).capacity() >= 19);
                TransportHandler::new(FakeHandler::from_fn(|_| HttpResponseBuilder::new_fake().build()))
            },
        )
        .minimal_pipeline()
        .build();
        let cloned = client.clone();

        let builder: &http_extensions::HttpBodyBuilder = client.as_ref();
        assert!(BytesBuf::with_capacity_in(29, builder.allocator().clone()).capacity() >= 29);
        let cloned_builder: &http_extensions::HttpBodyBuilder = cloned.as_ref();
        assert!(BytesBuf::with_capacity_in(37, cloned_builder.allocator().clone()).capacity() >= 37);
        assert_eq!(allocations.lock().unwrap().len(), 4);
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

    #[test]
    #[cfg_attr(
        miri,
        ignore = "rustls platform-verifier initialization calls Windows certificate FFI; pure Tokio builder factory tests and native transport tests retain coverage"
    )]
    fn test_builder_tokio() {
        run_tokio(async {
            let clock = Clock::new_tokio();
            let client = HttpClient::builder_tokio(TokioDeps::with_clock(&clock, Sink::noop()))
                .minimal_pipeline()
                .build();

            assert!(matches!(client.pipeline(), Pipeline::Minimal(_)));

            if let Pipeline::Minimal(dispatch) = client.pipeline() {
                assert!(matches!(dispatch.mode, crate::handlers::DispatchMode::Single(_)));
            }
        });
    }

    #[test]
    fn tokio_transport_options_default() {
        assert_eq!(
            super::TokioTransportOptions::default().socket,
            fetch_options::SocketOptions::default()
        );
    }

    #[test]
    fn configure_tokio_transport_options() {
        let options = super::TokioTransportOptions::default().socket(fetch_options::SocketOptions::default().no_delay(true));

        assert_eq!(options.socket.no_delay, Some(true));
    }

    #[test]
    fn socket_buffer_sizes_are_widened_verbatim() {
        assert_eq!(super::widen_socket_buffer_size(0), 0);
        assert_eq!(super::widen_socket_buffer_size(1), 1);
        assert_eq!(super::widen_socket_buffer_size(u32::MAX), u32::MAX as usize);
    }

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

    #[test]
    #[cfg_attr(
        miri,
        ignore = "rustls platform-verifier initialization calls Windows certificate FFI; pure Tokio builder factory tests and native transport tests retain coverage"
    )]
    fn test_new_tokio() {
        run_tokio(async {
            let clock = Clock::new_tokio();
            let client = HttpClient::builder_tokio(TokioDeps::with_clock(&clock, Sink::noop())).build();

            assert!(client.pipeline().is_standard());
        });
    }

    #[test]
    #[cfg_attr(
        miri,
        ignore = "rustls platform-verifier initialization calls Windows certificate FFI; pure Tokio builder factory tests and native transport tests retain coverage"
    )]
    fn new_tokio_uses_default_deps() {
        run_tokio(async {
            // new_tokio uses TokioDeps::new, Clock::new_tokio, and the standard pipeline.
            let client = HttpClient::new_tokio();

            assert!(client.pipeline().is_standard());
        });
    }

    #[test]
    #[cfg_attr(
        miri,
        ignore = "rustls platform-verifier initialization calls Windows certificate FFI; native relocation tests retain transport coverage"
    )]
    fn tokio_client_works_after_relocation() {
        run_tokio(async {
            let clock = Clock::new_tokio();
            let pipeline_factory_calls = Arc::new(AtomicUsize::new(0));

            let mut client = HttpClient::builder_tokio(TokioDeps::with_clock(&clock, Sink::noop()))
                .custom_pipeline({
                    let pipeline_factory_calls = Arc::clone(&pipeline_factory_calls);
                    move |_root, _ctx| {
                        // This same-thread smoke check orders no other state through the counter.
                        pipeline_factory_calls.fetch_add(1, Ordering::Relaxed);
                        FakeHandler::from_fn(|_request| HttpResponseBuilder::new_fake().status(StatusCode::OK).build())
                    }
                })
                .build();

            // Send a request before relocation.
            let response = client.get("https://example.com").fetch().await.unwrap();
            assert_eq!(response.status(), StatusCode::OK);

            // Move the client to another thread coordinate.
            _ = Relocator::between_threads().source(false).relocate(&mut client);

            // Send a request after relocation.
            let response = client.get("https://example.com/after-relocation").fetch().await.unwrap();
            assert_eq!(response.status(), StatusCode::OK);
            // Relocation and both requests complete on this thread, so a relaxed read
            // observes the factory invocation without stronger synchronization.
            assert_eq!(pipeline_factory_calls.load(Ordering::Relaxed), 1);
        });
    }

    /// Records requests to a scripted connector without opening a socket.
    #[derive(Clone, Default)]
    struct ScriptedConnector {
        calls: Arc<Mutex<Vec<http::Uri>>>,
        failure: Option<std::io::ErrorKind>,
        readiness_failure: Option<std::io::ErrorKind>,
    }

    impl tower_service::Service<http::Uri> for ScriptedConnector {
        type Response = ();
        type Error = WrappingError;
        type Future = Ready<Result<Self::Response, Self::Error>>;

        fn poll_ready(&mut self, _cx: &mut Context<'_>) -> Poll<Result<(), Self::Error>> {
            Poll::Ready(match self.readiness_failure {
                Some(kind) => Err(WrappingError(std::io::Error::from(kind))),
                None => Ok(()),
            })
        }

        fn call(&mut self, req: http::Uri) -> Self::Future {
            self.calls.lock().unwrap().push(req);
            std::future::ready(match self.failure {
                Some(kind) => Err(WrappingError(std::io::Error::from(kind))),
                None => Ok(()),
            })
        }
    }

    #[test]
    fn connector_forwards_http_and_https_effective_ports() {
        let mut connector = ScriptedConnector::default();
        for uri in [
            "http://example.test/path/",
            "https://example.test/path/",
            "http://example.test:8123/path/",
            "https://example.test:9443/path/",
        ] {
            super::execute_with_connector(&mut connector, uri.parse().unwrap())
                .unwrap_ready()
                .unwrap();
        }

        assert_eq!(
            connector.calls.lock().unwrap().iter().map(ToString::to_string).collect::<Vec<_>>(),
            [
                "http://example.test:80/path/",
                "https://example.test:443/path/",
                "http://example.test:8123/path/",
                "https://example.test:9443/path/",
            ]
        );
    }

    #[test]
    fn connector_propagates_poll_ready_error_without_calling_the_service() {
        let mut connector = ScriptedConnector {
            readiness_failure: Some(std::io::ErrorKind::ConnectionRefused),
            ..ScriptedConnector::default()
        };

        let result = super::execute_with_connector(&mut connector, "http://example.test".parse().unwrap()).unwrap_ready();

        assert!(result.is_err());
        assert!(connector.calls.lock().unwrap().is_empty());
    }

    #[test]
    fn connector_rejects_non_http_schemes_without_calling_the_service() {
        use ohno::Labeled as _;
        use seatbelt::{Recovery as _, RecoveryKind};

        let mut connector = ScriptedConnector::default();
        let error = super::execute_with_connector(&mut connector, "ftp://example.test:21".parse().unwrap())
            .unwrap_ready()
            .expect_err("the connector rejects every non-HTTP scheme before calling the service");

        assert_eq!(error.label().as_str(), "scheme_not_allowed");
        assert_eq!(error.recovery().kind(), RecoveryKind::Never);
        assert!(error.to_string().contains("ftp"));
        assert!(connector.calls.lock().unwrap().is_empty());
    }

    #[test]
    fn connector_maps_injected_connection_refused_without_losing_its_cause() {
        use seatbelt::{Recovery as _, RecoveryInfo};

        let mut connector = ScriptedConnector {
            failure: Some(std::io::ErrorKind::ConnectionRefused),
            ..ScriptedConnector::default()
        };
        let error = super::execute_with_connector(&mut connector, "http://example.test".parse().unwrap())
            .unwrap_ready()
            .expect_err("the scripted connector refuses the connection");

        assert!(
            std::error::Error::source(&error).is_some(),
            "the underlying I/O cause must be preserved, got: {error}"
        );
        assert_eq!(
            error.recovery().kind(),
            RecoveryInfo::from(std::io::ErrorKind::ConnectionRefused).kind(),
            "the refused connection must keep the recovery classification of a plain I/O error"
        );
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
