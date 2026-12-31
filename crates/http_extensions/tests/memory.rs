// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Public body-building behavior with caller-owned allocators.

use std::alloc::{AllocError, Allocator, Global, Layout};
use std::ptr::NonNull;
use std::sync::{Arc, Mutex};

use bytesbuf::{BytesBuf, BytesView};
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
fn body_builder_defaults_to_global() {
    let builder = HttpBodyBuilder::new(&Clock::new_frozen());
    assert_eq!(BytesView::try_from(builder.text("payload")).unwrap(), b"payload");
    assert!(BytesBuf::with_capacity_in(17, builder.allocator().clone()).capacity() >= 17);
}

#[test]
fn custom_allocator_serves_slice_and_text_bodies() {
    let allocs = Arc::new(Mutex::new(Vec::new()));
    let builder = HttpBodyBuilder::new_in(
        ObservedAllocator {
            allocs: Arc::clone(&allocs),
        },
        &Clock::new_frozen(),
    );

    assert_eq!(BytesView::try_from(builder.slice(b"payload")).unwrap(), b"payload");
    assert_eq!(BytesView::try_from(builder.text("payload")).unwrap(), b"payload");
    assert!(allocs.lock().unwrap().len() >= 2);
}
