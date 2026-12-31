// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use bytesbuf::alloc::BufferAllocator;
use fetch::custom::{CustomContext, CustomDeps, Isolation, TelemetryLabels, create_builder};
use fetch::{HttpClient, HttpClientBuilder};
use observed::Sink;
use thread_aware::ThreadAware;
use tick::Clock;

use crate::WinHttpTlsConfig;
use crate::bindings::BindingsFacade;
use crate::transport::{TransportInputs, WinHttpTransport};

/// Supplies the environment and transport extras needed by WinHTTP.
///
/// The clock and telemetry sink are mandatory application services that the
/// transport cannot create for itself. The allocator defaults to
/// [`BufferAllocator::global()`], and TLS / WinHTTP-specific options use strict
/// or unlimited defaults when omitted.
#[derive(Clone, Debug, ThreadAware)]
#[non_exhaustive]
pub struct WinHttpDeps {
    clock: Clock,
    #[thread_aware(skip)]
    allocator: BufferAllocator,
    sink: Sink,
    tls: WinHttpTlsConfig,
}

impl WinHttpDeps {
    /// Starts building dependencies for the WinHTTP transport using the global allocator.
    #[must_use]
    pub fn builder(clock: Clock, sink: Sink) -> WinHttpDepsBuilder {
        WinHttpDepsBuilder {
            clock,
            allocator: BufferAllocator::global(),
            sink,
            tls: WinHttpTlsConfig::default(),
        }
    }

    pub(crate) fn allocator(&self) -> &BufferAllocator {
        &self.allocator
    }

    pub(crate) fn tls(&self) -> &WinHttpTlsConfig {
        &self.tls
    }
}

/// Collects the inputs that become relocatable [`WinHttpDeps`].
#[derive(Clone, Debug, ThreadAware)]
#[non_exhaustive]
pub struct WinHttpDepsBuilder {
    clock: Clock,
    #[thread_aware(skip)]
    allocator: BufferAllocator,
    sink: Sink,
    tls: WinHttpTlsConfig,
}

impl WinHttpDepsBuilder {
    /// Sets a custom allocator for request-body and response-body allocations.
    #[must_use]
    pub fn allocator(mut self, allocator: impl Into<BufferAllocator>) -> Self {
        self.allocator = allocator.into();
        self
    }

    /// Sets the WinHTTP-specific TLS configuration.
    #[must_use]
    pub fn tls(mut self, tls: WinHttpTlsConfig) -> Self {
        self.tls = tls;
        self
    }

    /// Builds the WinHTTP transport dependencies.
    #[must_use]
    pub fn build(self) -> WinHttpDeps {
        WinHttpDeps {
            clock: self.clock,
            allocator: self.allocator,
            sink: self.sink,
            tls: self.tls,
        }
    }
}

/// Adds WinHTTP-backed construction to [`fetch::HttpClient`].
///
/// This foreign-type extension trait enters the ordinary `fetch` custom
/// transport pipeline, so callers can configure the same client layers before
/// building. WinHTTP owns TLS through Schannel, so generic `fetch`
/// [`TlsOptions`](fetch::tls::TlsOptions) are ignored; use
/// [`WinHttpTlsConfig`] in [`WinHttpDeps`] for supported TLS controls.
///
/// Independently built clients never share connections, so a client built with
/// relaxed TLS validation cannot reuse a connection a strict client
/// established. Cloning a built client shares that client's transport
/// resources, as the generic contract requires.
///
/// The trait is sealed: only [`HttpClient`] implements it.
pub trait HttpClientWinHttpExt: sealed::Sealed {
    /// Creates a WinHTTP-backed HTTP client builder.
    ///
    /// Independently built clients do not share connections.
    fn builder_winhttp(deps: impl Into<WinHttpDeps>) -> HttpClientBuilder;
}

impl HttpClientWinHttpExt for HttpClient {
    fn builder_winhttp(deps: impl Into<WinHttpDeps>) -> HttpClientBuilder {
        create_builder_with_bindings(deps.into(), BindingsFacade::real())
    }
}

pub(crate) mod sealed {
    use fetch::HttpClient;

    #[expect(unnameable_types, reason = "intentional, sealed trait pattern")]
    pub trait Sealed {}
    impl Sealed for HttpClient {}
}

fn create_builder_with_bindings(deps: WinHttpDeps, bindings: BindingsFacade) -> HttpClientBuilder {
    create_builder(
        // These values intentionally match the WinHTTP telemetry contract (fetch_winhttp/docs/design.md §8).
        TelemetryLabels {
            runtime: "winhttp".into(),
            transport: "winhttp".into(),
            io: "winhttp".into(),
        },
        move |context| create_handler(context, bindings.clone()),
        Isolation::Isolated,
        into_custom_deps(deps),
    )
}

fn create_handler(context: CustomContext<WinHttpDeps>, bindings: BindingsFacade) -> WinHttpTransport {
    let inputs = TransportInputs {
        body_builder: context.body_builder,
        clock: context.clock,
        allocator: context.extras.allocator().clone(),
        sink: context.sink,
        runtime: context.runtime,
        transport: context.transport,
        io: context.io,
        client_name: context.client_name,
        options: context.options,
        tls: context.extras.tls().clone(),
    };
    let _ = (context.pool_index, context.tls);

    WinHttpTransport::new(inputs, bindings)
}

fn into_custom_deps(deps: WinHttpDeps) -> CustomDeps<WinHttpDeps> {
    CustomDeps {
        clock: deps.clock.clone(),
        allocator: deps.allocator.clone(),
        sink: deps.sink.clone(),
        extras: deps,
    }
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use std::alloc::{AllocError, Allocator, Global, Layout};
    use std::ffi::c_void;
    use std::fmt::Debug;
    use std::panic::{RefUnwindSafe, UnwindSafe};
    use std::ptr::NonNull;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{Arc, Mutex};
    use std::time::Duration;

    use bytesbuf::BytesBuf;
    use bytesbuf::alloc::BufferAllocator;
    use fetch::options::{ConnectionLifetime, ConnectionPoolOptions, Http2Options, PoolSelection};
    use fetch::tls::TlsOptions;
    use fetch::{Recovery, RecoveryInfo};
    use observed::{Severity, Sink, SinkId};
    use observed_testing::{ExpectedEvent, TEST_ID, test_emitter};
    use static_assertions::{assert_impl_all, assert_not_impl_any};
    use thread_aware::{Relocator, ThreadAware};
    use tick::{Clock, ClockControl};

    use super::{WinHttpDeps, WinHttpDepsBuilder, create_builder_with_bindings, into_custom_deps};
    use crate::WinHttpTlsConfig;
    use crate::bindings::{BindingsFacade, MockBindings};
    use crate::error::{WinHttpError, WinHttpOperation};
    use crate::handle::RawHandle;
    use crate::mocks::drive;
    use crate::session::SESSION_OPTIONS_WITHOUT_KEEP_ALIVE;

    assert_impl_all!(WinHttpDeps: Send, Sync, Clone, Debug, ThreadAware);
    assert_impl_all!(WinHttpDepsBuilder: Send, Sync, Clone, Debug, ThreadAware);
    // The configured memory pool and telemetry sink contain user-erased state.
    assert_not_impl_any!(WinHttpDeps: UnwindSafe, RefUnwindSafe);
    assert_not_impl_any!(WinHttpDepsBuilder: UnwindSafe, RefUnwindSafe);
    assert_not_impl_any!(WinHttpDeps: Default);
    assert_not_impl_any!(WinHttpDepsBuilder: Default);

    #[test]
    fn optional_configuration_uses_defaults() {
        let deps = complete_builder().build();

        assert!(!deps.tls().accepts_invalid_certs());
        assert!(!deps.tls().accepts_invalid_hostnames());
    }

    #[test]
    fn optional_configuration_is_forwarded() {
        let deps = complete_builder()
            .tls(WinHttpTlsConfig::builder().accept_invalid_certs(true).build())
            .build();
        let custom_deps = into_custom_deps(deps);

        assert!(custom_deps.extras.tls().accepts_invalid_certs());

        let _body_pool_buffer = BytesBuf::with_capacity_in(1, custom_deps.allocator);
        let _transport_pool_buffer = BytesBuf::with_capacity_in(1, custom_deps.extras.allocator().clone());
    }

    #[test]
    fn into_custom_deps_forwards_sink() {
        let deps = WinHttpDeps::builder(clock(), Sink::builder("winhttp_test").build()).build();

        assert_eq!(into_custom_deps(deps).sink.id(), SinkId::new("winhttp_test"));
    }

    #[test]
    fn transport_events_have_the_client_attributes() {
        let (sink, processor) = test_emitter(TEST_ID);
        let mut bindings = MockBindings::new();
        bindings
            .expect_open()
            .times(1)
            .returning(|_, _| Err(WinHttpError::new(12029, WinHttpOperation::Open)));
        let deps = WinHttpDeps::builder(clock(), sink).build();

        let _client = create_builder_with_bindings(deps, BindingsFacade::mock(Arc::new(bindings)))
            .name("books")
            .minimal_pipeline()
            .build();

        assert_eq!(
            processor.single_event(),
            ExpectedEvent::new("fetch.winhttp.session.initialization.failure", Severity::Error)
                .body("WinHTTP transport initialization failed")
                .dimension("winhttp.operation", "open")
                .dimension("winhttp.error_code", 12029_u32)
                .dimension("fetch.runtime", "winhttp")
                .dimension("fetch.transport", "winhttp")
                .dimension("fetch.io", "winhttp")
                .dimension("http.client.name", "books"),
        );
    }

    /// Observes allocator forwarding and cloning without calling the Windows API.
    #[test]
    fn client_and_clone_use_the_supplied_allocator() {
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
        let deps = WinHttpDeps::builder(clock(), Sink::noop()).allocator(alloc).build();
        let custom_deps = into_custom_deps(deps.clone());
        assert!(BytesBuf::with_capacity_in(17, custom_deps.allocator).capacity() >= 17);
        assert!(BytesBuf::with_capacity_in(19, custom_deps.extras.allocator().clone()).capacity() >= 19);

        let (facade, opens, closes) = successful_bindings_facade(1);
        let client = create_builder_with_bindings(deps, facade).minimal_pipeline().build();
        let cloned = client.clone();

        let builder: &fetch::HttpBodyBuilder = client.as_ref();
        assert!(BytesBuf::with_capacity_in(29, builder.allocator().clone()).capacity() >= 29);
        let cloned_builder: &fetch::HttpBodyBuilder = cloned.as_ref();
        assert!(BytesBuf::with_capacity_in(37, cloned_builder.allocator().clone()).capacity() >= 37);
        assert_eq!(allocations.lock().unwrap().len(), 4);
        assert_eq!(opens.load(Ordering::SeqCst), 1);
        drop(cloned);
        drop(client);
        assert_eq!(closes.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn cloned_client_reuses_one_materialized_session() {
        let (facade, opens, closes) = successful_bindings_facade(1);
        let client = create_builder_with_bindings(complete_builder().build(), facade)
            .insecure_allow_http()
            .minimal_pipeline()
            .supported_http_versions(&[http::Version::HTTP_10])
            .build();
        let clone = client.clone();

        assert_eq!(opens.load(Ordering::SeqCst), 1);
        drop(clone);
        assert_eq!(closes.load(Ordering::SeqCst), 0);

        let error = drive(client.get("http://example.com").fetch()).unwrap_err();
        assert_eq!(error.recovery(), RecoveryInfo::never());

        drop(client);
        assert_eq!(closes.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn separate_builds_materialize_independent_sessions() {
        let (facade, opens, closes) = successful_bindings_facade(2);
        let builder = create_builder_with_bindings(complete_builder().build(), facade)
            .insecure_allow_http()
            .minimal_pipeline()
            .supported_http_versions(&[http::Version::HTTP_10]);
        let first = builder.clone().build();
        let second = builder.build();

        for client in [&first, &second] {
            drive(client.get("http://example.com").fetch()).unwrap_err();
        }

        assert_eq!(opens.load(Ordering::SeqCst), 2);
        drop(first);
        drop(second);
        assert_eq!(closes.load(Ordering::SeqCst), 2);
    }

    #[test]
    fn multiple_pool_slots_materialize_independent_sessions() {
        let (facade, opens, closes) = successful_bindings_facade(2);
        let client = create_builder_with_bindings(complete_builder().build(), facade)
            .insecure_allow_http()
            .minimal_pipeline()
            .connection_pool_options(
                ConnectionPoolOptions::default().multiple_pools(2, PoolSelection::saturating(PoolSelection::DEFAULT_REQUESTS_PER_CLIENT)),
            )
            .build();

        assert_eq!(opens.load(Ordering::SeqCst), 2);
        drop(client);
        assert_eq!(closes.load(Ordering::SeqCst), 2);
    }

    #[test]
    fn relocation_materializes_an_independent_session_for_the_destination_thread() {
        let (facade, opens, closes) = successful_bindings_facade(2);
        let client = create_builder_with_bindings(complete_builder().build(), facade)
            .insecure_allow_http()
            .minimal_pipeline()
            .supported_http_versions(&[http::Version::HTTP_10])
            .build();
        let mut relocated = client.clone();

        _ = Relocator::between_threads().source(false).relocate(&mut relocated);

        assert_eq!(opens.load(Ordering::SeqCst), 2);
        drive(relocated.get("http://example.com").fetch()).unwrap_err();

        drop(relocated);
        drop(client);
        assert_eq!(closes.load(Ordering::SeqCst), 2);
    }

    #[test]
    fn unsupported_generic_configuration_is_ignored_without_extra_session_options() {
        let (facade, opens, closes) = successful_bindings_facade(1);
        let client = create_builder_with_bindings(complete_builder().build(), facade)
            .insecure_allow_http()
            .minimal_pipeline()
            .connection_pool_options(
                ConnectionPoolOptions::default()
                    .max_connections(1)
                    .connection_lifetime(ConnectionLifetime::fixed(Duration::from_secs(2))),
            )
            .http2_options(Http2Options::default().initial_max_send_streams(1).adaptive_window(true))
            .tls_options(TlsOptions::default())
            .build();

        assert_eq!(opens.load(Ordering::SeqCst), 1);
        drop(client);
        assert_eq!(closes.load(Ordering::SeqCst), 1);
    }

    fn complete_builder() -> WinHttpDepsBuilder {
        WinHttpDeps::builder(clock(), Sink::noop())
    }

    fn clock() -> Clock {
        ClockControl::new().to_clock()
    }

    fn successful_bindings_facade(session_count: usize) -> (BindingsFacade, Arc<AtomicUsize>, Arc<AtomicUsize>) {
        let opens = Arc::new(AtomicUsize::new(0));
        let closes = Arc::new(AtomicUsize::new(0));
        let mut bindings = MockBindings::new();

        let open_count = Arc::clone(&opens);
        bindings.expect_open().times(session_count).returning(move |_, _| {
            let value = open_count.fetch_add(1, Ordering::SeqCst) + 1;
            Ok(raw_handle(value))
        });
        bindings
            .expect_set_timeouts()
            .times(session_count)
            .returning(|_, _, _, _, _| Ok(()));
        bindings
            .expect_set_option()
            .times(session_count * SESSION_OPTIONS_WITHOUT_KEEP_ALIVE)
            .returning(|_, _, _| Ok(()));
        bindings
            .expect_set_status_callback()
            .times(session_count)
            .returning(|_, _, _| Ok(()));

        let close_count = Arc::clone(&closes);
        bindings.expect_close_handle().times(session_count).returning(move |_| {
            close_count.fetch_add(1, Ordering::SeqCst);
            Ok(())
        });

        (BindingsFacade::mock(Arc::new(bindings)), opens, closes)
    }

    fn raw_handle(value: usize) -> RawHandle {
        RawHandle::new(std::ptr::without_provenance_mut::<c_void>(value)).unwrap()
    }
}
