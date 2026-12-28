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
    fn hashbrown_constructors_accept_capacity_and_store_local_entries() {
        let arena = LocalArena::new();
        let mut map = arena.alloc_hash_map_with_capacity::<u32, u32>(16);
        map.insert(1, 10);
        assert_eq!(map.get(&1), Some(&10));
        let mut empty_map = arena.alloc_hash_map::<u32, u32>();
        empty_map.insert(2, 20);
        assert_eq!(empty_map.get(&2), Some(&20));

        let mut set = arena.alloc_set_with_capacity::<u32>(16);
        set.insert(3);
        assert!(set.contains(&3));
        let mut empty_set = arena.alloc_set::<u32>();
        empty_set.insert(4);
        assert!(empty_set.contains(&4));
    }
}
mod local_handles_views_coverage {
    use std::borrow::{Borrow, BorrowMut};
    use std::cmp::Ordering;
    use std::collections::hash_map::DefaultHasher;
    use std::hash::{Hash, Hasher};
    use std::pin::Pin;

    use allocator_api2::alloc::{AllocError, Allocator};
    use multitude::{LocalArena, LocalBox, LocalCow, LocalRc};
    #[test]
    fn local_hash_collections_preserve_requested_capacity() {
        let arena = LocalArena::new();
        assert!(arena.alloc_hash_map_with_capacity::<u32, u32>(32).capacity() >= 32);
        assert!(arena.alloc_set_with_capacity::<u32>(48).capacity() >= 48);
    }
}
