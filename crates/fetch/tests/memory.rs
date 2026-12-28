// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Memory-provider propagation through the public custom-transport API.
//!
//! Explicit reservations use different ordinary sizes to distinguish access paths, not pool boundaries.

use std::sync::{Arc, LazyLock, Mutex};

use bytesbuf::mem::{GlobalPool, HasMemory, Memory, OpaqueMemory};
use bytesbuf::{BytesBuf, BytesView};
use fetch::custom::{CustomContext, CustomDeps, Isolation, TelemetryLabels, create_builder};
#[cfg(feature = "test-util")]
use fetch::fake::FakeDeps;
use fetch::{HttpBodyBuilder, HttpClient, HttpRequest, HttpResponse};
use futures::executor::block_on;
use http_extensions::HttpBodyOptions;
use layered::Service;
use observed::Sink;
use ohno::Labeled as _;
use thread_aware::{Relocator, Thread, ThreadAware};
use tick::Clock;

static MEMORY: LazyLock<GlobalPool> = LazyLock::new(GlobalPool::new);

/// Observes allocations without depending on any global memory-pool metrics.
#[derive(Debug)]
struct ObservedMemory {
    reservations: Arc<Mutex<Vec<Reservation>>>,
    clones: Arc<Mutex<usize>>,
    generation: usize,
    relocated: bool,
}

impl Clone for ObservedMemory {
    #[expect(clippy::unwrap_used, reason = "test provider must fail if its observation lock is poisoned")]
    fn clone(&self) -> Self {
        *self.clones.lock().unwrap() += 1;
        Self {
            reservations: Arc::clone(&self.reservations),
            clones: Arc::clone(&self.clones),
            generation: self.generation + 1,
            relocated: self.relocated,
        }
    }
}

impl ThreadAware for ObservedMemory {
    fn relocate(&mut self, _source: Option<&Thread>, _destination: &Thread) {
        self.relocated = true;
    }
}

impl Memory for ObservedMemory {
    #[expect(clippy::unwrap_used, reason = "test provider must fail if its observation lock is poisoned")]
    fn reserve(&self, min_bytes: usize) -> BytesBuf {
        self.reservations.lock().unwrap().push(Reservation {
            bytes: min_bytes,
            generation: self.generation,
            relocated: self.relocated,
        });
        MEMORY.reserve(min_bytes)
    }
}

/// Identifies the configured provider instance that serves each allocation.
#[derive(Debug)]
struct Reservation {
    bytes: usize,
    generation: usize,
    relocated: bool,
}

/// Allocates response frames through the factory's body builder, without network I/O.
struct InMemoryTransport {
    body_builder: HttpBodyBuilder,
}

impl Service<HttpRequest> for InMemoryTransport {
    type Out = fetch::Result<HttpResponse>;

    #[expect(clippy::unwrap_used, reason = "test transport only accepts buffered request bodies")]
    async fn execute(&self, input: HttpRequest) -> Self::Out {
        assert_eq!(BytesView::try_from(input.into_body()).unwrap(), b"request payload");
        let frames = [b"reply " as &[u8], b"payload"].map(|data| Ok(BytesView::copied_from_slice(data, &self.body_builder)));
        Ok(HttpResponse::new(self.body_builder.stream(futures::stream::iter(frames))))
    }
}

/// Builds the same deterministic handler under both supported isolation models.
fn client(isolation: Isolation, reservations: &Arc<Mutex<Vec<Reservation>>>, options: HttpBodyOptions) -> (HttpClient, Arc<Mutex<usize>>) {
    let clones = Arc::new(Mutex::new(0));
    let client = create_builder(
        TelemetryLabels {
            runtime: "test".into(),
            transport: "in-memory".into(),
            io: "memory".into(),
        },
        |context: CustomContext| InMemoryTransport {
            body_builder: context.body_builder,
        },
        isolation,
        CustomDeps {
            clock: Clock::new_frozen(),
            memory: OpaqueMemory::new(ObservedMemory {
                reservations: Arc::clone(reservations),
                clones: Arc::clone(&clones),
                generation: 0,
                relocated: false,
            }),
            sink: Sink::noop(),
            extras: (),
        },
    )
    .insecure_allow_http()
    .minimal_pipeline()
    .response_body_options(options)
    .build();
    (client, clones)
}

/// Observes request, response, and client allocations under both transport isolation models.
#[test]
fn custom_memory_reaches_requests_responses_and_client_memory() {
    for isolation in [Isolation::Shared, Isolation::Isolated] {
        let reservations = Arc::new(Mutex::new(Vec::new()));
        let (client, _) = client(isolation, &reservations, HttpBodyOptions::default());
        let response = block_on(client.post("http://example.test/").text("request payload").fetch()).unwrap();
        assert_eq!(block_on(response.into_body().into_text()).unwrap(), "reply payload");
        assert!(client.reserve(19).capacity() >= 19);
        assert!(client.memory().reserve(23).capacity() >= 23);

        let observed = reservations.lock().unwrap();
        assert_eq!(observed.iter().map(|entry| entry.bytes).collect::<Vec<_>>(), [15, 6, 7, 19, 23]);
        assert!(observed.iter().all(|entry| entry.generation > 0));
        assert!(observed.iter().all(|entry| !entry.relocated));
    }
}

/// Makes sure fake clients forward body and direct reservations to their provider.
#[test]
#[cfg(feature = "test-util")]
fn fake_memory_reaches_request_bodies_and_client_memory() {
    let reservations = Arc::new(Mutex::new(Vec::new()));
    let clones = Arc::new(Mutex::new(0));
    let client = HttpClient::builder_fake(
        http::StatusCode::OK,
        FakeDeps::new(
            &Clock::new_frozen(),
            ObservedMemory {
                reservations: Arc::clone(&reservations),
                clones,
                generation: 0,
                relocated: false,
            },
            Sink::noop(),
        ),
    )
    .minimal_pipeline()
    .build();

    _ = block_on(client.post("https://example.test/").text("request payload").fetch()).unwrap();
    assert!(client.reserve(19).capacity() >= 19);

    assert_eq!(
        reservations.lock().unwrap().iter().map(|entry| entry.bytes).collect::<Vec<_>>(),
        [15, 19]
    );
}

/// Separates client-provider relocation from isolated-handler reconstruction.
///
/// Shared handlers retain their existing context.
#[test]
fn relocating_a_client_clone_reaches_its_provider() {
    for isolation in [Isolation::Shared, Isolation::Isolated] {
        let reservations = Arc::new(Mutex::new(Vec::new()));
        let (client, _) = client(isolation, &reservations, HttpBodyOptions::default());
        let mut relocated = client.clone();
        _ = Relocator::between_threads().source(false).relocate(&mut relocated);

        assert!(relocated.reserve(17).capacity() >= 17);
        assert!(client.reserve(18).capacity() >= 18);
        let observed = reservations.lock().unwrap();
        assert_eq!(observed.len(), 2);
        assert!(observed[0].relocated);
        assert!(!observed[1].relocated);
        assert!(observed[0].generation > observed[1].generation);
        drop(observed);

        // An isolated transport must also rebuild its factory context with relocated memory.
        let response = block_on(relocated.post("http://example.test/").text("request payload").fetch()).unwrap();
        assert_eq!(block_on(response.into_body().into_text()).unwrap(), "reply payload");
        let observed = reservations.lock().unwrap();
        assert!(observed[2].relocated);
        if isolation == Isolation::Isolated {
            assert!(observed[3..].iter().all(|entry| entry.relocated));
        }
    }
}

/// Makes sure that a custom provider does not bypass the response buffer limit.
#[test]
fn custom_memory_preserves_response_buffer_limits() {
    let reservations = Arc::new(Mutex::new(Vec::new()));
    // The limit fits either frame alone, but not the complete response.
    let (client, _) = client(Isolation::Shared, &reservations, HttpBodyOptions::default().buffer_limit(8));
    let response = block_on(client.post("http://example.test/").text("request payload").fetch()).unwrap();

    let error = block_on(response.into_body().into_buffered()).unwrap_err();
    assert_eq!(error.label(), "body_size_limit");
    assert_eq!(
        reservations.lock().unwrap().iter().map(|entry| entry.bytes).collect::<Vec<_>>(),
        [15, 6, 7]
    );
}

/// Keeps repeated allocations on retained providers under both transport isolation models.
#[test]
fn repeated_reservations_and_bodies_do_not_clone_the_provider() {
    for isolation in [Isolation::Shared, Isolation::Isolated] {
        let reservations = Arc::new(Mutex::new(Vec::new()));
        let (client, clones) = client(isolation, &reservations, HttpBodyOptions::default());
        let retained = client.memory();
        let builder: &HttpBodyBuilder = client.as_ref();
        let initial_clones = *clones.lock().unwrap();

        // Ordinary request sizes distinguish repeated calls without depending on pool boundaries.
        for size in [3, 7, 17] {
            assert!(client.reserve(size).capacity() >= size);
            assert!(retained.reserve(size).capacity() >= size);
            assert_eq!(BytesView::try_from(builder.slice(b"payload")).unwrap(), b"payload");
            assert_eq!(BytesView::try_from(builder.text("payload")).unwrap(), b"payload");
        }

        assert_eq!(*clones.lock().unwrap(), initial_clones);
        assert_eq!(reservations.lock().unwrap().len(), 12);
    }
}

testing_aids::init_tracing!();
