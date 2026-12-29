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
    fn unsized_owners_cover_direct_dst_pinning_coercion_and_failures() {
        use core::fmt::Display;

        use multitude::{LocalBox, LocalRc};

        #[multitude::dst::pointee]
        trait Label: Display {}

        impl<T: Display> Label for T {}

        let arena = LocalArena::builder().max_normal_alloc(4096).build();
        let sized_layout = Layout::new::<u32>();
        // SAFETY: Each layout and initializer constructs a valid sized `u32`.
        let (boxed, shared) = unsafe {
            (
                arena.alloc_dst_box::<u32>(sized_layout, (), |pointer| pointer.write(11)),
                arena.alloc_dst_rc::<u32>(sized_layout, (), |pointer| pointer.write(13)),
            )
        };
        assert_eq!(*boxed, 11);
        assert_eq!(*shared, 13);

        let boxed: LocalBox<dyn Label> = LocalBox::unsize(arena.alloc_box(31_u32), multitude::coerce!(dyn Label));
        let shared: LocalRc<dyn Label> = LocalRc::unsize(arena.alloc_rc(37_u32), multitude::coerce!(dyn Label));
        assert_eq!(boxed.to_string(), "31");
        assert_eq!(shared.to_string(), "37");

        let source = [4_u32, 5, 6];
        let layout = Layout::array::<u32>(source.len()).unwrap();
        let boxed: LocalBox<[u32]> = unsafe {
            arena.alloc_dst_box(layout, source.len(), |pointer: *mut [u32]| {
                core::ptr::copy_nonoverlapping(source.as_ptr(), pointer.cast(), source.len());
            })
        };
        assert_eq!(&*boxed, &source);

        let shared: LocalRc<[u32]> = unsafe {
            arena.try_alloc_dst_rc(layout, source.len(), |pointer: *mut [u32]| {
                core::ptr::copy_nonoverlapping(source.as_ptr(), pointer.cast(), source.len());
            })
        }
        .unwrap();
        assert_eq!(&*shared, &source);

        let pinned_rc = unsafe {
            arena.try_alloc_dst_rc_pin(layout, source.len(), |pointer: *mut [u32]| {
                core::ptr::copy_nonoverlapping(source.as_ptr(), pointer.cast(), source.len());
            })
        }
        .unwrap();
        let pinned_box = unsafe {
            arena.try_alloc_dst_box_pin(layout, source.len(), |pointer: *mut [u32]| {
                core::ptr::copy_nonoverlapping(source.as_ptr(), pointer.cast(), source.len());
            })
        }
        .unwrap();
        assert_eq!(&*pinned_rc, &source);
        assert_eq!(&*pinned_box, &source);

        let large_len = 8192;
        let large_layout = Layout::array::<u8>(large_len).unwrap();
        let large_box: LocalBox<[u8]> = unsafe {
            arena.alloc_dst_box(large_layout, large_len, |pointer: *mut [u8]| {
                pointer.cast::<u8>().write_bytes(6, large_len);
            })
        };
        let large_rc: LocalRc<[u8]> = unsafe {
            arena.alloc_dst_rc(large_layout, large_len, |pointer: *mut [u8]| {
                pointer.cast::<u8>().write_bytes(8, large_len);
            })
        };
        assert_eq!(large_box[large_len - 1], 6);
        assert_eq!(large_rc[large_len - 1], 8);

        #[repr(align(32768))]
        struct Rejected;

        let rejected_layout = Layout::new::<Rejected>();
        assert!(
            unsafe {
                arena.try_alloc_dst_box(rejected_layout, (), |_: *mut Rejected| {
                    panic!("rejected layout must not initialize");
                })
            }
            .is_err()
        );
        assert!(
            unsafe {
                arena.try_alloc_dst_rc(rejected_layout, (), |_: *mut Rejected| {
                    panic!("rejected layout must not initialize");
                })
            }
            .is_err()
        );

        let failing = LocalArena::new_in(FailingAllocator::new(0));
        assert!(
            unsafe {
                failing.try_alloc_dst_box(layout, source.len(), |pointer: *mut [u32]| {
                    core::ptr::copy_nonoverlapping(source.as_ptr(), pointer.cast(), source.len());
                })
            }
            .is_err()
        );
        assert!(
            unsafe {
                failing.try_alloc_dst_rc(layout, source.len(), |pointer: *mut [u32]| {
                    core::ptr::copy_nonoverlapping(source.as_ptr(), pointer.cast(), source.len());
                })
            }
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
    #[test]
    fn local_rc_unsizes_pinned_trait_objects_without_moving_the_value() {
        #[multitude::dst::pointee]
        trait DisplayValue: std::fmt::Display {}
        impl<T: std::fmt::Display> DisplayValue for T {}

        let arena = LocalArena::new();
        let value = arena.alloc_rc_pin(41_u32);
        let address = core::ptr::from_ref(&*value).addr();
        let value = LocalRc::unsize_pin(value, multitude::coerce!(dyn DisplayValue));
        assert_eq!(format!("{}", &*value), "41");
        assert_eq!(core::ptr::from_ref(&*value).addr(), address);
    }
    #[test]
    fn local_dst_allocations_preserve_high_alignment_and_metadata() {
        use std::alloc::Layout;

        #[repr(align(8192))]
        struct AlignedZst;

        let arena = LocalArena::new();
        let _box_cursor_shift = arena.alloc_box(0_u8);
        // SAFETY: the ZST initializer requires no writes, and the layout and unit
        // metadata exactly describe `AlignedZst`.
        let boxed = unsafe {
            arena
                .try_alloc_dst_box::<AlignedZst>(Layout::new::<AlignedZst>(), (), |_| {})
                .unwrap()
        };
        assert!(
            core::ptr::from_ref(&*boxed)
                .addr()
                .is_multiple_of(core::mem::align_of::<AlignedZst>())
        );
        let _rc_cursor_shift = arena.alloc_box(0_u8);
        // SAFETY: the ZST initializer requires no writes, and the layout and unit
        // metadata exactly describe `AlignedZst`.
        let shared = unsafe {
            arena
                .try_alloc_dst_rc::<AlignedZst>(Layout::new::<AlignedZst>(), (), |_| {})
                .unwrap()
        };
        assert!(
            core::ptr::from_ref(&*shared)
                .addr()
                .is_multiple_of(core::mem::align_of::<AlignedZst>())
        );

        let source = [10_u16, 20, 30];
        let layout = Layout::array::<u16>(source.len()).unwrap();
        // SAFETY: `layout`, length metadata, and the copy initialize the complete
        // `[u16]` payload.
        let values = unsafe {
            arena.try_alloc_dst_box::<[u16]>(layout, source.len(), |dst| {
                core::ptr::copy_nonoverlapping(source.as_ptr(), dst.cast::<u16>(), source.len());
            })
        }
        .unwrap();
        assert_eq!(&*values, &source);

        {
            #[derive(Debug)]
            #[repr(align(32768))]
            struct RejectedZst([u8; 0]);

            // SAFETY: the allocation is rejected before the initializer runs.
            let rejected =
                unsafe { arena.try_alloc_dst_box::<RejectedZst>(Layout::new::<RejectedZst>(), (), |_| panic!("initializer ran")) };
            _ = rejected.unwrap_err();
        }
    }
}
mod multitude_arena {
    use std::thread;

    use multitude::Arena;
    use multitude_testing as common;

    const CHUNK_BYTES: usize = 65_536;

    #[test]
    fn alloc_dst_arc_slice_above_chunk_boundary() {
        use std::sync::Arc as StdArc;
        use std::sync::atomic::{AtomicUsize, Ordering as StdOrd};

        // 64-byte payload + StdArc so each `Counted` is 72 bytes; only
        // ~1024 elements are needed to cross the 64 KiB chunk boundary,
        // dramatically fewer than the per-byte alternative.
        #[derive(Clone)]
        struct Counted {
            _pad: [u8; 64],
            c: StdArc<AtomicUsize>,
        }

        impl Drop for Counted {
            fn drop(&mut self) {
                self.c.fetch_add(1, StdOrd::Relaxed);
            }
        }

        let counter = StdArc::new(AtomicUsize::new(0));
        // Choose `len` so `len * size_of::<Counted>` crosses the 64 KiB
        // chunk boundary.
        let n = CHUNK_BYTES / core::mem::size_of::<Counted>() + 8;
        {
            let arena = Arena::new();
            let layout = core::alloc::Layout::array::<Counted>(n).unwrap();
            assert!(layout.size() > CHUNK_BYTES, "test must drive the oversized DST shared path");
            // SAFETY: init fills every slot of the slice fat pointer.
            let arc: multitude::Arc<[Counted]> = unsafe {
                arena.alloc_dst_arc::<[Counted]>(layout, n, |p: *mut [Counted]| {
                    for i in 0..n {
                        let slot: *mut Counted = (p as *mut Counted).add(i);
                        core::ptr::write(
                            slot,
                            Counted {
                                _pad: [0; 64],
                                c: counter.clone(),
                            },
                        );
                    }
                })
            };
            assert_eq!(arc.len(), n);
            drop(arena);
            assert_eq!(counter.load(StdOrd::Relaxed), 0, "Counted::drop must wait for the last Arc to drop");
            drop(arc);
        }
        assert_eq!(counter.load(StdOrd::Relaxed), n);
    }
    #[test]
    fn alloc_dst_arc_slice_non_drop_above_chunk_boundary() {
        // Drives the oversized shared DST path: byte size must exceed
        // CHUNK_BYTES (64 KiB). 33 000 u16s = 66 KiB, just over the
        // boundary — large enough to exercise the path without paying
        // the per-element init cost u16::MAX times under Miri.
        const LEN: usize = 33_000;
        let arena = Arena::new();
        let layout = core::alloc::Layout::array::<u16>(LEN).unwrap();
        assert!(layout.size() > CHUNK_BYTES, "test must drive the oversized DST shared path");
        // SAFETY: init fills every element via a single bulk write
        // followed by 3 spot writes to verify the boundary semantics.
        let arc: multitude::Arc<[u16]> = unsafe {
            arena.alloc_dst_arc::<[u16]>(layout, LEN, |p: *mut [u16]| {
                let raw = p as *mut u16;
                core::ptr::write_bytes(raw, 0, LEN);
                raw.write(0xCAFE);
                raw.add(LEN / 2).write(0xBABE);
                raw.add(LEN - 1).write(0xBEEF);
            })
        };
        assert_eq!(arc.len(), LEN);
        assert_eq!(arc[0], 0xCAFE);
        assert_eq!(arc[LEN / 2], 0xBABE);
        assert_eq!(arc[LEN - 1], 0xBEEF);
    }
    #[expect(dead_code, reason = "moved helper preserves the original DST fixture")]
    struct OneByteDrop(u8);
    impl Drop for OneByteDrop {
        fn drop(&mut self) {}
    }
    use multitude::Arc;
    #[test]
    fn alloc_dst_arc_rejects_excessive_alignment() {
        let arena: Arena = Arena::new();
        let huge_align = 128 * 1024_usize;
        let layout = core::alloc::Layout::from_size_align(huge_align, huge_align).unwrap();
        let r = unsafe {
            arena.try_alloc_dst_arc::<[u8]>(layout, 0_usize, |_| {
                unreachable!("init must not be called when allocation fails");
            })
        };
        assert!(r.is_err());
    }
    #[test]
    fn alloc_dst_box_rejects_excessive_alignment() {
        let arena: Arena = Arena::new();
        let huge_align = 128 * 1024_usize;
        let layout = core::alloc::Layout::from_size_align(huge_align, huge_align).unwrap();
        let r = unsafe {
            arena.try_alloc_dst_box::<[u8]>(layout, 0_usize, |_| {
                unreachable!("init must not be called when allocation fails");
            })
        };
        assert!(r.is_err());
    }
    #[test]
    fn alloc_dst_arc_runs_drop_on_chunk_teardown() {
        use core::sync::atomic::{AtomicUsize, Ordering as Ord};

        static DROP_COUNT: AtomicUsize = AtomicUsize::new(0);
        DROP_COUNT.store(0, Ord::SeqCst);

        struct Tracked(#[expect(dead_code, reason = "field exists only for size")] u32);
        impl Drop for Tracked {
            fn drop(&mut self) {
                let _ = DROP_COUNT.fetch_add(1, Ord::SeqCst);
            }
        }

        let arena: Arena = Arena::new();
        {
            let layout = core::alloc::Layout::array::<Tracked>(1).unwrap();
            // SAFETY: layout matches [Tracked; 1]; init writes one Tracked.
            let arc: Arc<[Tracked]> = unsafe {
                arena.alloc_dst_arc::<[Tracked]>(layout, 1_usize, |fat: *mut [Tracked]| {
                    fat.cast::<Tracked>().write(Tracked(0xCAFE_F00D));
                })
            };
            assert_eq!(arc.len(), 1);
            let h = thread::spawn(move || arc.len());
            let val = h.join().unwrap();
            assert_eq!(val, 1);
        }
        drop(arena);
        assert_eq!(DROP_COUNT.load(Ord::SeqCst), 1, "drop must run exactly once");
    }
}

mod supplemental {
    #[test]
    fn box_slice_is_unpin() {
        fn assert_unpin<T: Unpin>() {}
        assert_unpin::<multitude::Box<[u8]>>();
    }

    mod collection_supplemental {
        use core::alloc::Layout;

        use multitude::Arena;

        #[test]
        fn dst_allocations_fit_a_warm_chunk_budget() {
            let arena = Arena::builder().byte_budget(512).with_capacity(512).build();
            let initialize_scalar = |ptr: *mut u64| unsafe { ptr.write(17) };
            let scalar = unsafe { arena.try_alloc_dst_rc::<u64>(Layout::new::<u64>(), (), initialize_scalar) }.unwrap();
            assert_eq!(*scalar, 17);

            let layout = Layout::array::<u64>(3).unwrap();
            let initialize = |ptr: *mut [u64]| unsafe {
                ptr.cast::<u64>().copy_from_nonoverlapping([17, 18, 19].as_ptr(), 3);
            };
            let slice = unsafe { arena.try_alloc_dst_box::<[u64]>(layout, 3, initialize) }.unwrap();
            assert_eq!(&*slice, &[17, 18, 19]);
        }
    }
}

mod multitude_arena_box {
    use core::mem::MaybeUninit;
    use core::sync::atomic::{AtomicUsize, Ordering as AtomicOrdering};

    use multitude::{Arena, Box};
    use multitude_testing::TrackingAllocator;

    struct DropCount<'a>(&'a AtomicUsize);

    impl Drop for DropCount<'_> {
        fn drop(&mut self) {
            let _ = self.0.fetch_add(1, AtomicOrdering::SeqCst);
        }
    }

    #[test]
    fn uninit_slice_box_dropped_without_init_does_not_run_drop() {
        let counter = AtomicUsize::new(0);
        let arena = Arena::new();
        {
            let _s = arena.alloc_uninit_slice_box::<DropCount<'_>>(8);
        }
        drop(arena);
        assert_eq!(counter.load(AtomicOrdering::SeqCst), 0);
    }
    #[test]
    fn uninit_slice_box_assume_init_runs_drop_per_element() {
        let counter = AtomicUsize::new(0);
        {
            let arena = Arena::new();
            let mut s = arena.alloc_uninit_slice_box::<DropCount<'_>>(4);
            for slot in s.iter_mut() {
                let _ = slot.write(DropCount(&counter));
            }
            // SAFETY: all 4 elements just initialized.
            let s: Box<[DropCount<'_>]> = unsafe { s.assume_init() };
            assert_eq!(counter.load(AtomicOrdering::SeqCst), 0);
            drop(s);
            assert_eq!(counter.load(AtomicOrdering::SeqCst), 4);
        }
    }
    #[test]
    fn zeroed_slice_box_produces_zero_bytes() {
        let arena = Arena::new();
        let s = arena.alloc_zeroed_slice_box::<u32>(5);
        // SAFETY: zeros are a valid bit pattern for u32.
        let s = unsafe { s.assume_init() };
        assert_eq!(&*s, &[0_u32; 5]);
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

    fn expect_error<T, E>(result: Result<T, E>) {
        assert!(result.is_err());
    }

    #[test]
    fn dst_metadata_layouts_and_lifetimes() {
        let tracker = common::SendTrackingAllocator::new();
        let lengths: &[usize] = if cfg!(miri) { &[0, 1, 3, 513] } else { &[0, 1, 3, 8192] };
        for &len in lengths {
            let arena = if cfg!(miri) {
                Arena::builder_in(tracker.clone()).max_normal_alloc(4096).build()
            } else {
                Arena::new_in(tracker.clone())
            };
            // Distinct sentinel values make sampled-position mixups observable.
            #[cfg(miri)]
            let sentinels = (len > 3).then(|| [(0, 17_u64), (len / 2, 29), (len - 1, 31)]);
            #[cfg(not(miri))]
            let source: Vec<u64> = (0..len).map(|index| u64::try_from(index + 17).unwrap()).collect();
            #[cfg(miri)]
            let source = {
                // The large Miri case bulk-initializes `source`, then samples the
                // first, middle, and last positions after arena drop to bound
                // interpreted comparison work while exercising the full copy.
                let mut source = std::vec![23_u64; len];
                if let Some(sentinels) = sentinels {
                    for (index, value) in sentinels {
                        source[index] = value;
                    }
                } else {
                    if len > 0 {
                        source[0] = 17;
                    }
                    if len > 1 {
                        source[len / 2] = 29;
                        source[len - 1] = 31;
                    }
                }
                source
            };
            let assert_values = |actual: &[u64]| {
                assert_eq!(actual.len(), len);
                #[cfg(miri)]
                if let Some(sentinels) = sentinels {
                    for (index, expected) in sentinels {
                        assert_eq!(actual[index], expected);
                    }
                    return;
                }
                assert_eq!(actual, source);
            };
            let layout = Layout::array::<u64>(len).unwrap();
            let initialize = |ptr: *mut [u64]| {
                // SAFETY: each caller below supplies the exact slice layout and metadata.
                unsafe { ptr.cast::<u64>().copy_from_nonoverlapping(source.as_ptr(), len) };
            };
            // SAFETY: layout, metadata, and initializer describe exactly source.
            let boxed = unsafe { arena.alloc_dst_box::<[u64]>(layout, len, initialize) };
            // SAFETY: layout, metadata, and initializer describe exactly source.
            let rc = unsafe { arena.alloc_dst_rc::<[u64]>(layout, len, initialize) };
            // SAFETY: layout, metadata, and initializer describe exactly source.
            let arc = unsafe { arena.alloc_dst_arc::<[u64]>(layout, len, initialize) };
            let initialize_scalar = |ptr: *mut u64| {
                // SAFETY: the caller supplies a fresh exclusive u64 reservation.
                unsafe { ptr.write(913) };
            };
            // SAFETY: u64 uses unit metadata; the initializer writes one valid u64.
            let scalar = unsafe { arena.alloc_dst_box::<u64>(Layout::new::<u64>(), (), initialize_scalar) };
            drop(arena);
            assert_eq!(*scalar, 913);
            assert_values(&boxed);
            assert_values(&rc);
            assert_values(&arc);
        }
        assert_eq!(tracker.live_chunks(), 0);
        assert_eq!(tracker.live_bytes(), 0);
        let failing = Arena::new_in(common::SendFailingAllocator::new(0));
        let layout = Layout::array::<u64>(3).unwrap();
        // SAFETY: all requests describe a [u64] of length three; no reservation succeeds.
        let boxed = unsafe { failing.try_alloc_dst_box::<[u64]>(layout, 3, |_| panic!("initializer ran on failure")) };
        // SAFETY: all requests describe a [u64] of length three; no reservation succeeds.
        let rc = unsafe { failing.try_alloc_dst_rc::<[u64]>(layout, 3, |_| panic!("initializer ran on failure")) };
        // SAFETY: all requests describe a [u64] of length three; no reservation succeeds.
        let arc = unsafe { failing.try_alloc_dst_arc::<[u64]>(layout, 3, |_| panic!("initializer ran on failure")) };
        expect_error(boxed);
        expect_error(rc);
        expect_error(arc);
    }
    fn empty_dst_owner(arena: &Arena, family: usize, address: &std::cell::Cell<usize>) -> std::boxed::Box<dyn core::fmt::Debug> {
        let sized = |pointer: *mut ()| address.set(pointer.addr());
        let slice = |pointer: *mut [u8]| address.set(pointer.cast::<u8>().addr());
        match family {
            // SAFETY: () is a zero-sized inhabited type and needs no storage initialization.
            0 => std::boxed::Box::new(unsafe { arena.alloc_dst_box::<()>(Layout::new::<()>(), (), sized) }),
            // SAFETY: () is a zero-sized inhabited type and needs no storage initialization.
            1 => std::boxed::Box::new(unsafe { arena.alloc_dst_rc::<()>(Layout::new::<()>(), (), sized) }),
            // SAFETY: () is a zero-sized inhabited type and needs no storage initialization.
            2 => std::boxed::Box::new(unsafe { arena.alloc_dst_arc::<()>(Layout::new::<()>(), (), sized) }),
            // SAFETY: the zero-length u8 slice has no elements to initialize.
            3 => std::boxed::Box::new(unsafe { arena.alloc_dst_box::<[u8]>(Layout::new::<()>(), 0, slice) }),
            // SAFETY: the zero-length u8 slice has no elements to initialize.
            4 => std::boxed::Box::new(unsafe { arena.alloc_dst_rc::<[u8]>(Layout::new::<()>(), 0, slice) }),
            // SAFETY: the zero-length u8 slice has no elements to initialize.
            _ => std::boxed::Box::new(unsafe { arena.alloc_dst_arc::<[u8]>(Layout::new::<()>(), 0, slice) }),
        }
    }
    #[test]
    fn dst_nonzero_alignment_is_checked_before_initialization() {
        for family in 0..3 {
            let arena = Arena::builder().with_capacity(512).build();
            let _first = arena.alloc(1_u8);
            let init = |pointer: *mut u128| {
                assert_eq!(pointer.addr() % core::mem::align_of::<u128>(), 0);
                // SAFETY: the preceding assertion establishes alignment and the callback owns a full u128 slot.
                unsafe { pointer.write(197) };
            };
            let allocation: std::boxed::Box<dyn core::fmt::Debug> = match family {
                // SAFETY: the layout matches u128 and init fully initializes the fresh reservation.
                0 => std::boxed::Box::new(unsafe { arena.alloc_dst_box::<u128>(Layout::new::<u128>(), (), init) }),
                // SAFETY: the layout matches u128 and init fully initializes the fresh reservation.
                1 => std::boxed::Box::new(unsafe { arena.alloc_dst_rc::<u128>(Layout::new::<u128>(), (), init) }),
                // SAFETY: the layout matches u128 and init fully initializes the fresh reservation.
                _ => std::boxed::Box::new(unsafe { arena.alloc_dst_arc::<u128>(Layout::new::<u128>(), (), init) }),
            };
            drop(allocation);
        }
    }
}
mod multitude_arena_rc {
    use core::cell::Cell;
    use core::pin::Pin;
    use std::rc::Rc as StdRc;

    use multitude::{Arena, Rc};
    #[test]
    fn rc_dst_coverage() {
        use core::alloc::Layout;

        let arena = Arena::new();
        // Each initializer uses this shared length, so layout, metadata, and
        // initialized storage always describe the same complete slice.
        let len = 3;
        let layout = Layout::array::<u32>(len).unwrap();
        // SAFETY: layout and metadata both describe len elements; the closure
        // initializes every element in that payload.
        let r: Rc<[u32]> = unsafe {
            arena.alloc_dst_rc::<[u32]>(layout, len, |p: *mut [u32]| {
                let base = p.cast::<u32>();
                for i in 0..len {
                    base.add(i).write(i as u32 + 1);
                }
            })
        };
        assert_eq!(&*r, &[1, 2, 3]);
        // SAFETY: layout and metadata both use len; the initializer writes the
        // complete payload.
        _ = unsafe { arena.try_alloc_dst_rc::<[u32]>(layout, len, |p| p.cast::<u32>().write_bytes(0, len)) }.unwrap();
        // SAFETY: layout and metadata both use len; the initializer writes the
        // complete payload.
        _ = unsafe { arena.alloc_dst_rc_pin::<[u32]>(layout, len, |p| p.cast::<u32>().write_bytes(0, len)) };
        // SAFETY: layout and metadata both use len; the initializer writes the
        // complete payload.
        _ = unsafe { arena.try_alloc_dst_rc_pin::<[u32]>(layout, len, |p| p.cast::<u32>().write_bytes(0, len)) }.unwrap();
    }
}

mod alignment_coverage {
    use core::alloc::Layout;

    use multitude::Arena;
    fn empty_dst_owner(arena: &Arena, family: usize, address: &std::cell::Cell<usize>) -> std::boxed::Box<dyn core::fmt::Debug> {
        let sized = |pointer: *mut ()| address.set(pointer.addr());
        let slice = |pointer: *mut [u8]| address.set(pointer.cast::<u8>().addr());
        match family {
            0 => std::boxed::Box::new(unsafe { arena.alloc_dst_box::<()>(Layout::new::<()>(), (), sized) }),
            1 => std::boxed::Box::new(unsafe { arena.alloc_dst_rc::<()>(Layout::new::<()>(), (), sized) }),
            2 => std::boxed::Box::new(unsafe { arena.alloc_dst_arc::<()>(Layout::new::<()>(), (), sized) }),
            3 => std::boxed::Box::new(unsafe { arena.alloc_dst_box::<[u8]>(Layout::new::<()>(), 0, slice) }),
            4 => std::boxed::Box::new(unsafe { arena.alloc_dst_rc::<[u8]>(Layout::new::<()>(), 0, slice) }),
            _ => std::boxed::Box::new(unsafe { arena.alloc_dst_arc::<[u8]>(Layout::new::<()>(), 0, slice) }),
        }
    }

    #[test]
    fn empty_dst_exact_interior_byte_alignment() {
        #[derive(Debug)]
        #[repr(align(2048))]
        struct AlignedNonzero {
            _storage: [u8; 2048],
        }

        let word = core::mem::size_of::<usize>();
        for family in 0..6 {
            let arena = Arena::builder().with_capacity(512).build();
            let first = arena.alloc(3_u8);
            let cursor = (&raw const *first).addr() + 1;
            let address = std::cell::Cell::new(0);
            let allocation = empty_dst_owner(&arena, family, &address);
            let expected = match family {
                0 => cursor,
                1 => cursor + 4,
                2 => cursor.div_ceil(4) * 4 + 4,
                3 => cursor + word,
                4 => cursor + 4 + word,
                _ => cursor.div_ceil(4) * 4 + 4 + word,
            };
            assert_eq!(address.get(), expected, "family {family}");
            let next = arena.alloc(5_u8);
            assert_eq!((&raw const *next).addr(), expected + 1);
            drop(allocation);
        }
    }
}
