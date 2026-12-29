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
mod local_arena_coverage {
    use core::alloc::Layout;
    use core::cell::{Cell, RefCell};
    use core::mem::ManuallyDrop;
    use core::ops::Deref;
    use std::panic::{AssertUnwindSafe, catch_unwind};
    use std::rc::Rc;

    use allocator_api2::alloc::{Allocator, Global};
    use multitude::LocalArena;
    use multitude_testing::{FailingAllocator, TrackingAllocator};
    #[test]
    fn strong_prefixed_dst_refill_hint_honors_the_normal_allocation_cutoff() {
        let arena = LocalArena::builder().max_normal_alloc(4096).build();
        let len = 4084;
        let layout = Layout::array::<u8>(len).unwrap();

        let value = unsafe {
            arena
                .try_alloc_dst_rc::<[u8]>(layout, len, |pointer: *mut [u8]| {
                    pointer.cast::<u8>().write_bytes(23, len);
                })
                .unwrap()
        };

        assert_eq!(value[len - 1], 23);
        assert_eq!(arena.stats().normal_chunks_allocated, 0);
        assert_eq!(arena.stats().oversized_chunks_allocated, 1);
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
    fn empty_dst_cold_routing() {
        #[derive(Debug)]
        #[repr(align(2048))]
        struct AlignedNonzero {
            _storage: [u8; 2048],
        }

        for family in 0..3 {
            let arena = Arena::builder().max_normal_alloc(4096).build();
            let init = |pointer: *mut [AlignedNonzero]| {
                assert_eq!(pointer.cast::<u8>().addr() % 2048, 0);
            };
            let layout = Layout::from_size_align(0, 2048).unwrap();
            let allocation: std::boxed::Box<dyn core::fmt::Debug> = match family {
                // SAFETY: the layout/metadata describe an empty aligned slice, with no elements to initialize.
                0 => std::boxed::Box::new(unsafe { arena.alloc_dst_box::<[AlignedNonzero]>(layout, 0, init) }),
                // SAFETY: the layout/metadata describe an empty aligned slice, with no elements to initialize.
                1 => std::boxed::Box::new(unsafe { arena.alloc_dst_rc::<[AlignedNonzero]>(layout, 0, init) }),
                // SAFETY: the layout/metadata describe an empty aligned slice, with no elements to initialize.
                _ => std::boxed::Box::new(unsafe { arena.alloc_dst_arc::<[AlignedNonzero]>(layout, 0, init) }),
            };
            {
                assert_eq!(arena.stats().normal_chunks_allocated, 0);
                assert_eq!(arena.stats().oversized_chunks_allocated, 1);
            }
            drop(allocation);
        }
    }
}
