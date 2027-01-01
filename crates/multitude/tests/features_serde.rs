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

fn assert_unwind_safe<T: core::panic::UnwindSafe>() {}
fn assert_ref_unwind_safe<T: core::panic::RefUnwindSafe>() {}

mod local_handles_views_coverage {
    use std::borrow::{Borrow, BorrowMut};
    use std::cmp::Ordering;
    use std::collections::hash_map::DefaultHasher;
    use std::hash::{Hash, Hasher};
    use std::pin::Pin;

    use allocator_api2::alloc::{AllocError, Allocator};
    use multitude::{LocalArena, LocalBox, LocalCow, LocalRc};
    #[test]
    fn local_box_serializes_the_pointee() {
        let arena = LocalArena::new();
        let value = arena.alloc_box(17_u32);
        assert_eq!(serde_json::to_string(&value).unwrap(), "17");
    }
    #[test]
    fn local_rc_serializes_the_pointee() {
        let arena = LocalArena::new();
        let value = arena.alloc_rc(19_u32);
        assert_eq!(serde_json::to_string(&value).unwrap(), "19");
    }
    #[test]
    fn local_cow_serializes_borrowed_and_owned_values() {
        let arena = LocalArena::new();
        let borrowed: LocalCow<'_, str> = LocalCow::Borrowed("borrowed");
        let owned: LocalCow<'_, str> = LocalCow::Owned(arena.alloc_str_box("owned"));
        assert_eq!(serde_json::to_string(&borrowed).unwrap(), "\"borrowed\"");
        assert_eq!(serde_json::to_string(&owned).unwrap(), "\"owned\"");
    }
}
mod local_strings_coverage {
    use multitude::LocalArena;

    #[test]
    fn local_string_serializes_as_json_text() {
        let arena = LocalArena::new();
        let mut text = arena.alloc_string();
        text.push_str("serde 🦀");
        assert_eq!(serde_json::to_string(&text).unwrap(), r#""serde 🦀""#);
    }
}
mod local_vec_coverage {
    use core::borrow::{Borrow, BorrowMut};
    use core::cmp::Ordering;
    use core::ops::Bound;
    use core::ptr::NonNull;
    use std::borrow::Cow;
    use std::cell::Cell;
    use std::collections::hash_map::DefaultHasher;
    use std::hash::{Hash, Hasher};
    use std::panic::{AssertUnwindSafe, catch_unwind};
    use std::rc::Rc;

    use multitude::vec::{LocalCollectIn as _, LocalFromIteratorIn, LocalVec};
    use multitude::{LocalArena, LocalFromIn as _};
    use multitude_testing::FailingAllocator;
    #[test]
    fn serde_serialize_trait_uses_slice_representation() {
        let arena = LocalArena::new();
        let mut values = arena.alloc_vec::<u16>();
        values.extend([3, 5, 8]);

        assert_eq!(serde_json::to_string(&values).unwrap(), "[3,5,8]");
    }
}
mod multitude_arena_rc {
    use core::cell::Cell;
    use core::pin::Pin;
    use std::rc::Rc as StdRc;

    use multitude::{Arena, Rc};
    #[test]
    fn rc_str_serialize() {
        let arena = Arena::new();
        let s = arena.alloc_str_rc("json");
        assert_eq!(serde_json::to_string(&s).unwrap(), "\"json\"");
    }
}
mod send_sync {
    use core::alloc::Layout;
    use core::cell::Cell;
    use core::ptr::NonNull;
    use std::thread;

    use allocator_api2::alloc::{Allocator, Global};
    use multitude::strings::{LocalDrain, LocalString};
    use multitude::vec::{LocalDrain as LocalVecDrain, LocalIntoIter, LocalSplice, LocalVec};
    use multitude::{Alloc, Arc, Arena, Box, LocalArena, LocalBox, LocalCow, LocalRc, Rc};
    #[test]
    fn deserialize_in_seed_is_not_send_or_sync() {
        use allocator_api2::alloc::Global;
        use multitude::de::{DeserializeInSeed, LocalDeserializeInSeed};

        static_assertions::assert_not_impl_any!(DeserializeInSeed<'static, u64, Global>: Send);
        static_assertions::assert_not_impl_any!(DeserializeInSeed<'static, u64, Global>: Sync);

        static_assertions::assert_not_impl_any!(LocalDeserializeInSeed<'static, u64, Global>: Send);
        static_assertions::assert_not_impl_any!(LocalDeserializeInSeed<'static, u64, Global>: Sync);
    }
}
mod unwind_safe {
    use core::alloc::Layout;
    use core::cell::Cell;
    use core::panic::{RefUnwindSafe, UnwindSafe};
    use core::ptr::NonNull;
    use std::panic::catch_unwind;

    use allocator_api2::alloc::{Allocator, Global};
    use multitude::strings::{Drain, String};
    use multitude::vec::{Drain as VecDrain, IntoIter as VecIntoIter, Splice as VecSplice, Vec as ArenaVec};
    use multitude::{Alloc, Arc, Arena, ArenaBuilder, Box, Cow, LocalArena, LocalArenaBuilder, LocalBox, LocalCow, LocalRc, Rc};

    use crate::{assert_ref_unwind_safe, assert_unwind_safe};
    #[test]
    fn deserialize_seed_unwind_safety_is_independent_of_output() {
        use multitude::de::{DeserializeInSeed, LocalDeserializeInSeed};

        assert_unwind_safe::<DeserializeInSeed<'static, Cell<u8>, Global>>();
        assert_ref_unwind_safe::<DeserializeInSeed<'static, Cell<u8>, Global>>();
        assert_unwind_safe::<LocalDeserializeInSeed<'static, Cell<u8>, Global>>();
        assert_ref_unwind_safe::<LocalDeserializeInSeed<'static, Cell<u8>, Global>>();
    }
}
