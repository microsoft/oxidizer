// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Feature-scoped integration tests.

#![allow(unused_imports, dead_code, reason = "feature suites contain focused moved fixtures")]
#![allow(clippy::unwrap_used, reason = "test code")]
#![allow(
    clippy::assertions_on_result_states,
    clippy::cast_lossless,
    clippy::cast_possible_truncation,
    clippy::cast_ptr_alignment,
    clippy::clone_on_ref_ptr,
    clippy::collection_is_never_read,
    clippy::empty_drop,
    clippy::items_after_statements,
    clippy::large_stack_arrays,
    clippy::multiple_unsafe_ops_per_block,
    clippy::needless_pass_by_value,
    clippy::ptr_as_ptr,
    clippy::renamed_function_params,
    clippy::undocumented_unsafe_blocks,
    reason = "moved integration-test fixtures preserve focused setup"
)]
use multitude_testing as common;

mod chunk_footprint {
    use std::alloc::Layout;
    use std::ptr::NonNull;
    use std::sync::{Arc, Mutex};

    use allocator_api2::alloc::{AllocError, Allocator, Global};
    use multitude::Arena;

    const CHUNK_ALIGN: usize = 65_536;
    type RequestLog = Arc<Mutex<Vec<(usize, usize)>>>;

    #[derive(Clone)]
    struct Recorder {
        requests: RequestLog,
    }

    // SAFETY: Forwarding to `Global` preserves the allocator contract, and the
    // observer only records successful request layouts.
    unsafe impl Allocator for Recorder {
        fn allocate(&self, layout: Layout) -> Result<NonNull<[u8]>, AllocError> {
            self.requests.lock().unwrap().push((layout.size(), layout.align()));
            Global.allocate(layout)
        }

        unsafe fn deallocate(&self, ptr: NonNull<u8>, layout: Layout) {
            // SAFETY: the pointer came from the forwarded `Global::allocate` call.
            unsafe { Global.deallocate(ptr, layout) };
        }
    }

    fn recorder() -> (Recorder, RequestLog) {
        let requests = Arc::new(Mutex::new(Vec::new()));
        (
            Recorder {
                requests: Arc::clone(&requests),
            },
            requests,
        )
    }

    fn chunk_sizes(log: &RequestLog) -> Vec<usize> {
        log.lock()
            .unwrap()
            .iter()
            .filter(|(_, align)| *align >= CHUNK_ALIGN)
            .map(|(size, _)| *size)
            .collect()
    }

    #[test]
    fn total_bytes_allocated_matches_real_chunk_footprint() {
        let (rec, log) = recorder();
        let arena = Arena::new_in(rec);
        let _a = arena.alloc_arc(123_u64);

        let real_chunk_bytes: usize = chunk_sizes(&log).iter().sum();
        assert!(real_chunk_bytes > 0, "expected a chunk allocation, got {:?}", log.lock().unwrap());

        let tracked = arena.stats().total_bytes_allocated;
        assert_eq!(
            tracked, real_chunk_bytes as u64,
            "total_bytes_allocated ({tracked}) must equal the real chunk bytes requested from the allocator ({real_chunk_bytes})"
        );
    }
    #[test]
    fn total_bytes_allocated_matches_oversized_chunk_footprint() {
        let (rec, log) = recorder();
        let arena = Arena::new_in(rec);
        // > 64 KiB (oversized), and odd so `header + prefix + payload` is not a
        // multiple of the (8-byte) value alignment, exercising the round-up.
        let data = vec![0xABu8; 70_001];
        let _a = arena.alloc_slice_copy_arc(&data);

        let real_chunk_bytes: usize = chunk_sizes(&log).iter().sum();
        assert!(
            real_chunk_bytes > 70_001,
            "expected an oversized chunk allocation, got {:?}",
            log.lock().unwrap()
        );
        // The real (recorded) allocation size is value-aligned (rounded up).
        assert_eq!(real_chunk_bytes % 8, 0, "the oversized allocation size should be value-aligned");

        let tracked = arena.stats().total_bytes_allocated;
        assert_eq!(
            tracked, real_chunk_bytes as u64,
            "total_bytes_allocated ({tracked}) must equal the real (rounded) oversized chunk footprint ({real_chunk_bytes})"
        );
    }
}
