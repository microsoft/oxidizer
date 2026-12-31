// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! JSON body-building and lazy JSON reading behavior with caller-owned allocators.

use std::alloc::{AllocError, Allocator, Global, Layout};
use std::ptr::NonNull;
use std::sync::{Arc, Mutex};

use bytesbuf::BytesView;
use http_extensions::HttpBodyBuilder;
use tick::Clock;

#[derive(Clone, Debug)]
struct ObservedAllocator {
    allocs: Arc<Mutex<Vec<usize>>>,
}

// SAFETY: Delegates directly to `Global`.
unsafe impl Allocator for ObservedAllocator {
    #[expect(clippy::unwrap_used, reason = "test allocator must panic if lock is poisoned")]
    fn allocate(&self, layout: Layout) -> Result<NonNull<[u8]>, AllocError> {
        self.allocs.lock().unwrap().push(layout.size());
        Global.allocate(layout)
    }

    unsafe fn deallocate(&self, ptr: NonNull<u8>, layout: Layout) {
        // SAFETY: Forwarding to `Global`.
        unsafe { Global.deallocate(ptr, layout) };
    }
}

#[test]
fn lazy_json_can_be_read_repeatedly() {
    let builder = HttpBodyBuilder::new(&Clock::new_frozen());
    let mut json = futures::executor::block_on(builder.text(r#""payload""#).into_json_ref::<String>()).unwrap();
    assert_eq!(json.read().unwrap(), "payload");
    assert_eq!(json.read().unwrap(), "payload");
}

#[test]
fn custom_allocator_serves_json_body() {
    let allocs = Arc::new(Mutex::new(Vec::new()));
    let builder = HttpBodyBuilder::new_in(
        ObservedAllocator {
            allocs: Arc::clone(&allocs),
        },
        &Clock::new_frozen(),
    );

    assert_eq!(BytesView::try_from(builder.json(&"payload").unwrap()).unwrap(), b"\"payload\"");
    assert!(!allocs.lock().unwrap().is_empty());
}
