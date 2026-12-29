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

mod allocation_entry_point_alignment_caps {
    use multitude::{Arena, LocalArena};
    use zerocopy::FromZeros;

    // Production smart-pointer paths cap alignment at 32768 bytes. The 4096-byte
    // fixture remains below that cap while exercising an over-aligned value.
    #[derive(Clone, Copy, Debug, FromZeros)]
    #[repr(C, align(4096))]
    struct SmartPtrOverAligned(u8);

    // Production chunk-backed slices cap alignment at 65536 bytes. The 8192-byte
    // fixture remains below that cap while preserving the 1:2 alignment ratio.
    #[derive(Clone, Copy, Debug, FromZeros)]
    #[repr(C, align(8192))]
    struct ChunkOverAligned(u8);

    // Four elements makes each slice assertion verify a nontrivial length.
    const SLICE_LEN: usize = 4;

    #[test]
    fn arena_allocation_entry_points_accept_alignments_below_production_caps() {
        let arena = Arena::new();
        // `FromZeros` initializes each scalar value to the contractual literal zero.
        assert_eq!(arena.zerocopy().try_alloc_box::<SmartPtrOverAligned>().unwrap().0, 0);
        assert_eq!(arena.zerocopy().try_alloc_arc::<SmartPtrOverAligned>().unwrap().0, 0);
        assert_eq!(
            arena
                .zerocopy()
                .try_alloc_slice_box::<SmartPtrOverAligned>(SLICE_LEN)
                .unwrap()
                .len(),
            SLICE_LEN
        );
        assert_eq!(
            arena
                .zerocopy()
                .try_alloc_slice_arc::<SmartPtrOverAligned>(SLICE_LEN)
                .unwrap()
                .len(),
            SLICE_LEN
        );
        assert_eq!(arena.zerocopy().try_alloc::<SmartPtrOverAligned>().unwrap().0, 0);
        assert_eq!(
            arena.zerocopy().try_alloc_slice::<ChunkOverAligned>(SLICE_LEN).unwrap().len(),
            SLICE_LEN
        );

        let _ = arena.zerocopy().alloc_box::<SmartPtrOverAligned>();
        let _ = arena.zerocopy().alloc_arc::<SmartPtrOverAligned>();
        let _ = arena.zerocopy().alloc_slice_box::<SmartPtrOverAligned>(SLICE_LEN);
        let _ = arena.zerocopy().alloc_slice_arc::<SmartPtrOverAligned>(SLICE_LEN);
        let _ = arena.zerocopy().alloc::<SmartPtrOverAligned>();
        let _ = arena.zerocopy().alloc_slice::<ChunkOverAligned>(SLICE_LEN);
    }

    #[test]
    fn local_arena_allocation_entry_points_accept_alignments_below_production_caps() {
        let arena = LocalArena::new();
        assert_eq!(arena.zerocopy().try_alloc_box::<SmartPtrOverAligned>().unwrap().0, 0);
        assert_eq!(arena.zerocopy().try_alloc_rc::<SmartPtrOverAligned>().unwrap().0, 0);
        assert_eq!(
            arena
                .zerocopy()
                .try_alloc_slice_box::<SmartPtrOverAligned>(SLICE_LEN)
                .unwrap()
                .len(),
            SLICE_LEN
        );
        assert_eq!(
            arena.zerocopy().try_alloc_slice_rc::<SmartPtrOverAligned>(SLICE_LEN).unwrap().len(),
            SLICE_LEN
        );
        assert_eq!(arena.zerocopy().try_alloc::<SmartPtrOverAligned>().unwrap().0, 0);
        assert_eq!(
            arena.zerocopy().try_alloc_slice::<ChunkOverAligned>(SLICE_LEN).unwrap().len(),
            SLICE_LEN
        );

        let _ = arena.zerocopy().alloc_box::<SmartPtrOverAligned>();
        let _ = arena.zerocopy().alloc_rc::<SmartPtrOverAligned>();
        let _ = arena.zerocopy().alloc_slice_box::<SmartPtrOverAligned>(SLICE_LEN);
        let _ = arena.zerocopy().alloc_slice_rc::<SmartPtrOverAligned>(SLICE_LEN);
        let _ = arena.zerocopy().alloc::<SmartPtrOverAligned>();
        let _ = arena.zerocopy().alloc_slice::<ChunkOverAligned>(SLICE_LEN);
    }
}

mod zerocopy_alignment_views {
    use multitude::{Arena, LocalArena};
    use zerocopy::FromZeros;

    /// A zeroed type that reaches the regular allocation alignment cap.
    #[derive(Debug, FromZeros)]
    #[repr(C, align(65536))]
    struct OverAligned([u8; 0]);

    /// A zeroed type that reaches the smart-pointer alignment cap.
    #[derive(Debug, FromZeros)]
    #[repr(C, align(32768))]
    struct SmartOverAligned([u8; 0]);

    #[test]
    fn shared_view_applies_plain_and_detached_slice_alignment_caps() {
        let arena = Arena::new();
        let view = arena.zerocopy();

        // A zero length still checks the alignment cap without materializing an over-aligned stack value on Windows.
        assert!(view.try_alloc_slice::<SmartOverAligned>(0).unwrap().is_empty());
        assert!(view.alloc_slice::<SmartOverAligned>(0).is_empty());
        assert!(
            view.try_alloc_slice_box::<SmartOverAligned>(1)
                .unwrap_err()
                .is_alignment_too_large()
        );
        assert!(
            view.try_alloc_slice_arc::<SmartOverAligned>(1)
                .unwrap_err()
                .is_alignment_too_large()
        );
        assert!(view.try_alloc_arc::<SmartOverAligned>().unwrap_err().is_alignment_too_large());
        assert!(view.try_alloc_slice::<OverAligned>(1).unwrap_err().is_alignment_too_large());
        assert!(
            std::panic::catch_unwind(|| {
                let _ = view.alloc_arc::<SmartOverAligned>();
            })
            .is_err()
        );
    }

    #[test]
    fn local_view_applies_plain_and_detached_slice_alignment_caps() {
        let arena = LocalArena::new();
        let view = arena.zerocopy();

        // A zero length still checks the alignment cap without materializing an over-aligned stack value on Windows.
        assert!(view.try_alloc_slice::<SmartOverAligned>(0).unwrap().is_empty());
        assert!(view.alloc_slice::<SmartOverAligned>(0).is_empty());
        assert!(
            view.try_alloc_slice_box::<SmartOverAligned>(1)
                .unwrap_err()
                .is_alignment_too_large()
        );
        assert!(view.try_alloc_slice_rc::<SmartOverAligned>(1).unwrap_err().is_alignment_too_large());
        assert!(
            std::panic::catch_unwind(|| {
                let _ = view.alloc_rc::<SmartOverAligned>();
            })
            .is_err()
        );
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

    #[derive(Clone)]
    struct FailingAllocator;

    // SAFETY: Every request fails, so this allocator never returns storage
    // that a caller could pass to its deallocation method.
    unsafe impl Allocator for FailingAllocator {
        fn allocate(&self, _layout: std::alloc::Layout) -> Result<std::ptr::NonNull<[u8]>, AllocError> {
            Err(AllocError)
        }

        unsafe fn deallocate(&self, _ptr: std::ptr::NonNull<u8>, _layout: std::alloc::Layout) {
            unreachable!("a failed allocator never returns storage")
        }
    }

    mod local_zerocopy_views {
        use zerocopy::FromZeros;

        use super::{FailingAllocator, LocalArena};

        /// A zeroed type that exceeds the regular allocation alignment
        /// cap.
        #[derive(Debug, FromZeros)]
        #[repr(C, align(65536))]
        struct OverAligned([u8; 0]);

        /// A zeroed type that exceeds the smart-pointer alignment cap.
        #[derive(Debug, FromZeros)]
        #[repr(C, align(32768))]
        struct SmartOverAligned([u8; 0]);

        #[test]
        fn every_constructor_returns_zeroed_storage_and_debugs_the_view() {
            let arena = LocalArena::new();
            let view = arena.zerocopy();
            assert!(format!("{view:?}").contains("LocalZerocopyView"));

            assert_eq!(*view.alloc::<u32>(), 0);
            assert_eq!(*view.try_alloc::<u32>().unwrap(), 0);
            assert_eq!(&*view.alloc_slice::<u16>(3), &[0, 0, 0]);
            assert_eq!(&*view.try_alloc_slice::<u16>(3).unwrap(), &[0, 0, 0]);
            assert_eq!(*view.alloc_box::<u32>(), 0);
            assert_eq!(*view.try_alloc_box::<u32>().unwrap(), 0);
            assert_eq!(*view.alloc_rc::<u32>(), 0);
            assert_eq!(*view.try_alloc_rc::<u32>().unwrap(), 0);
            assert_eq!(&*view.alloc_slice_rc::<u16>(3), &[0, 0, 0]);
            assert_eq!(&*view.try_alloc_slice_rc::<u16>(3).unwrap(), &[0, 0, 0]);
            assert_eq!(&*view.alloc_slice_box::<u16>(3), &[0, 0, 0]);
            assert_eq!(&*view.try_alloc_slice_box::<u16>(3).unwrap(), &[0, 0, 0]);
        }

        #[test]
        fn fallible_constructors_report_allocator_alignment_and_size_failures() {
            let arena = LocalArena::new_in(FailingAllocator);
            let view = arena.zerocopy();
            _ = view.try_alloc::<u32>().unwrap_err();
            _ = view.try_alloc_slice::<u32>(1).unwrap_err();
            _ = view.try_alloc_box::<u32>().unwrap_err();
            _ = view.try_alloc_rc::<u32>().unwrap_err();
            _ = view.try_alloc_slice_rc::<u32>(1).unwrap_err();
            _ = view.try_alloc_slice_box::<u32>(1).unwrap_err();

            let arena = LocalArena::new();
            let view = arena.zerocopy();
            _ = view.try_alloc::<OverAligned>().unwrap_err();
            _ = view.try_alloc_slice::<OverAligned>(1).unwrap_err();
            _ = view.try_alloc_box::<SmartOverAligned>().unwrap_err();
            _ = view.try_alloc_rc::<SmartOverAligned>().unwrap_err();
            _ = view.try_alloc_slice_rc::<SmartOverAligned>(1).unwrap_err();
            _ = view.try_alloc_slice_box::<SmartOverAligned>(1).unwrap_err();
            _ = view.try_alloc_slice::<u16>(usize::MAX).unwrap_err();
            _ = view.try_alloc_slice_rc::<u16>(usize::MAX).unwrap_err();
            _ = view.try_alloc_slice_box::<u16>(usize::MAX).unwrap_err();
        }
    }
}
mod multitude_arena_rc {
    use core::cell::Cell;
    use core::pin::Pin;
    use std::rc::Rc as StdRc;

    use multitude::{Arena, Rc};
    #[test]
    fn rc_zerocopy_coverage() {
        let arena = Arena::new();
        let v = arena.zerocopy();
        assert_eq!(*v.alloc_rc::<u32>(), 0);
        assert_eq!(*v.try_alloc_rc::<u32>().unwrap(), 0);
        assert_eq!(&*v.alloc_slice_rc::<u32>(2), &[0, 0]);
        assert_eq!(&*v.try_alloc_slice_rc::<u32>(2).unwrap(), &[0, 0]);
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
    fn local_zerocopy_view_is_thread_confined() {
        use multitude::zerocopy::LocalZerocopyView;

        static_assertions::assert_not_impl_any!(LocalZerocopyView<'static>: Send);
        static_assertions::assert_not_impl_any!(LocalZerocopyView<'static>: Sync);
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
    fn zerocopy_view_is_unwind_safe() {
        use multitude::zerocopy::{LocalZerocopyView, ZerocopyView};

        assert_unwind_safe::<ZerocopyView<'static, Global>>();
        assert_ref_unwind_safe::<ZerocopyView<'static, Global>>();
        assert_unwind_safe::<LocalZerocopyView<'static, Global>>();
        assert_ref_unwind_safe::<LocalZerocopyView<'static, Global>>();
    }
}
