// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Allocator propagation through the public custom-transport API.

use std::alloc::{AllocError, Allocator, Global, Layout};
use std::ptr::NonNull;
use std::sync::{Arc, Mutex};

use bytesbuf::alloc::BufferAllocator;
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
use tick::Clock;

/// Observes allocations without depending on any global pool metrics.
#[derive(Clone, Debug)]
struct ObservedAllocator {
    allocations: Arc<Mutex<Vec<usize>>>,
}

// SAFETY: delegates directly to Global.
unsafe impl Allocator for ObservedAllocator {
    #[expect(clippy::unwrap_used, reason = "test allocator must fail if its observation lock is poisoned")]
    fn allocate(&self, layout: Layout) -> Result<NonNull<[u8]>, AllocError> {
        self.allocations.lock().unwrap().push(layout.size());
        Global.allocate(layout)
    }

    unsafe fn deallocate(&self, ptr: NonNull<u8>, layout: Layout) {
        // SAFETY: forwarded to Global with identical ptr/layout.
        unsafe { Global.deallocate(ptr, layout) }
    }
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
        let frames = [b"reply " as &[u8], b"payload"]
            .map(|data| Ok(BytesBuf::from_slice_in(data, self.body_builder.allocator().clone()).into_view()));
        Ok(HttpResponse::new(self.body_builder.stream(futures::stream::iter(frames))))
    }
}

/// Builds the same deterministic handler under both supported isolation models.
fn client(isolation: Isolation, allocations: &Arc<Mutex<Vec<usize>>>, options: HttpBodyOptions) -> HttpClient {
    create_builder(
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
            allocator: BufferAllocator::new(ObservedAllocator {
                allocations: Arc::clone(allocations),
            }),
            sink: Sink::noop(),
            extras: (),
        },
    )
    .insecure_allow_http()
    .minimal_pipeline()
    .response_body_options(options)
    .build()
}

/// Observes request, response, and client allocations under both transport isolation models.
#[test]
fn custom_allocator_reaches_requests_responses_and_body_builder() {
    for isolation in [Isolation::Shared, Isolation::Isolated] {
        let allocations = Arc::new(Mutex::new(Vec::new()));
        let client = client(isolation, &allocations, HttpBodyOptions::default());
        let response = block_on(client.post("http://example.test/").text("request payload").fetch()).unwrap();
        assert_eq!(block_on(response.into_body().into_text()).unwrap(), "reply payload");
        let builder: &HttpBodyBuilder = client.as_ref();
        assert!(BytesBuf::with_capacity_in(19, builder.allocator().clone()).capacity() >= 19);

        let observed = allocations.lock().unwrap();
        assert!(
            observed.len() >= 4,
            "expected request, two response frames, and explicit allocation; got {observed:?}"
        );
    }
}

/// Makes sure fake clients forward body allocations to their configured allocator.
#[test]
#[cfg(feature = "test-util")]
fn fake_allocator_reaches_request_bodies() {
    let allocations = Arc::new(Mutex::new(Vec::new()));
    let client = HttpClient::builder_fake(
        http::StatusCode::OK,
        FakeDeps::new(
            &Clock::new_frozen(),
            BufferAllocator::new(ObservedAllocator {
                allocations: Arc::clone(&allocations),
            }),
            Sink::noop(),
        ),
    )
    .minimal_pipeline()
    .build();

    _ = block_on(client.post("https://example.test/").text("request payload").fetch()).unwrap();
    assert!(!allocations.lock().unwrap().is_empty());
}

/// Makes sure that a custom allocator does not bypass the response buffer limit.
#[test]
fn custom_allocator_preserves_response_buffer_limits() {
    let allocations = Arc::new(Mutex::new(Vec::new()));
    // The limit fits either frame alone, but not the complete response.
    let client = client(Isolation::Shared, &allocations, HttpBodyOptions::default().buffer_limit(8));
    let response = block_on(client.post("http://example.test/").text("request payload").fetch()).unwrap();

    let error = block_on(response.into_body().into_buffered()).unwrap_err();
    assert_eq!(error.label(), "body_size_limit");
    assert!(allocations.lock().unwrap().len() >= 3);
}

testing_aids::init_tracing!();
