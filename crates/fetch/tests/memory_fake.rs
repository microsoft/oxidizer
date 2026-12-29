// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Allocator propagation through the public fake-client API.

use std::alloc::{AllocError, Allocator, Global, Layout};
use std::ptr::NonNull;
use std::sync::{Arc, Mutex};

use bytesbuf::alloc::BufferAllocator;
use fetch::HttpClient;
use fetch::fake::FakeDeps;
use futures::executor::block_on;
use observed::Sink;
use tick::Clock;

#[derive(Clone, Debug)]
struct ObservedAllocator {
    allocations: Arc<Mutex<Vec<usize>>>,
}

// SAFETY: Delegates directly to `Global`.
unsafe impl Allocator for ObservedAllocator {
    #[expect(clippy::unwrap_used, reason = "test allocator must fail if its observation lock is poisoned")]
    fn allocate(&self, layout: Layout) -> Result<NonNull<[u8]>, AllocError> {
        self.allocations.lock().unwrap().push(layout.size());
        Global.allocate(layout)
    }

    unsafe fn deallocate(&self, ptr: NonNull<u8>, layout: Layout) {
        // SAFETY: Forwarding to `Global`.
        unsafe { Global.deallocate(ptr, layout) };
    }
}

/// Makes sure fake clients forward body allocations to their configured allocator.
#[test]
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

testing::init_tracing!();
