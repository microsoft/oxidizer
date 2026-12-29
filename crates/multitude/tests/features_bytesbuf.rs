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
mod multitude_arena {
    use multitude::Arena;
    use multitude_testing as common;

    const OVER_CHUNK: usize = 65_537;

    #[test]
    fn bytesbuf_reserve_above_chunk_boundary() {
        use bytesbuf::mem::Memory;
        #[cfg(miri)]
        let arena = Arena::builder().max_normal_alloc(4096).build();
        #[cfg(not(miri))]
        let arena = Arena::new();
        let size = if cfg!(miri) { 4097 } else { OVER_CHUNK };
        let _buf = arena.reserve(size);
        // Returning proves the oversized shared path terminates.
    }
}
mod multitude_arena_collections {
    use core::alloc::Layout;
    use core::cmp::Ordering;
    use std::sync::Arc as Shared;
    use std::sync::atomic::{AtomicUsize, Ordering as AtomicOrdering};

    use allocator_api2::alloc::Allocator;
    use multitude::{Arena, Cow};
    use multitude_testing as common;
    #[test]
    fn bytesbuf_reservation_and_shared_lifetime() {
        use bytesbuf::mem::Memory;

        let tracker = common::SendTrackingAllocator::new();
        let arena = Arena::new_in(tracker.clone());
        let mut empty = arena.reserve(0);
        assert!(empty.consume_all().is_empty());
        assert_eq!(tracker.live_chunks(), 0);
        assert_eq!(tracker.live_bytes(), 0);
        let mut buffer = arena.reserve(7);
        buffer.put_slice(*b"payload");
        let value = buffer.consume_all();
        let clone = value.clone();
        drop(value);
        drop(arena);
        assert_eq!(clone, b"payload");
        drop(clone);
        drop(buffer);
        assert_eq!(tracker.live_chunks(), 0);
        assert_eq!(tracker.live_bytes(), 0);
    }
}
