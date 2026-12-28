// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Memory-provider propagation through the public fake-client API.

use std::sync::{Arc, LazyLock, Mutex};

use bytesbuf::BytesBuf;
use bytesbuf::mem::{GlobalPool, Memory};
use fetch::HttpClient;
use fetch::fake::FakeDeps;
use futures::executor::block_on;
use observed::Sink;
use thread_aware::{Thread, ThreadAware};
use tick::Clock;

static MEMORY: LazyLock<GlobalPool> = LazyLock::new(GlobalPool::new);

#[derive(Clone, Debug)]
struct ObservedMemory {
    reservations: Arc<Mutex<Vec<usize>>>,
}

impl ThreadAware for ObservedMemory {
    fn relocate(&mut self, _source: Option<&Thread>, _destination: &Thread) {}
}

impl Memory for ObservedMemory {
    #[expect(clippy::unwrap_used, reason = "test provider must fail if its observation lock is poisoned")]
    fn reserve(&self, min_bytes: usize) -> BytesBuf {
        self.reservations.lock().unwrap().push(min_bytes);
        MEMORY.reserve(min_bytes)
    }
}

/// Makes sure fake clients forward body and direct reservations to their provider.
#[test]
fn fake_memory_reaches_request_bodies_and_client_memory() {
    let reservations = Arc::new(Mutex::new(Vec::new()));
    let client = HttpClient::builder_fake(
        http::StatusCode::OK,
        FakeDeps::new(
            &Clock::new_frozen(),
            ObservedMemory {
                reservations: Arc::clone(&reservations),
            },
            Sink::noop(),
        ),
    )
    .minimal_pipeline()
    .build();

    _ = block_on(client.post("https://example.test/").text("request payload").fetch()).unwrap();
    assert!(client.reserve(19).capacity() >= 19);
    assert_eq!(*reservations.lock().unwrap(), [15, 19]);
}

testing::init_tracing!();
