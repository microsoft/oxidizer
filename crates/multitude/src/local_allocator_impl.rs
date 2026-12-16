// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use core::alloc::Layout;
use core::ptr::{self, NonNull};

use allocator_api2::alloc::{AllocError, Allocator};

use crate::LocalArena;
use crate::internal::chunk_ref::ChunkRef;
use crate::internal::local_chunk::LocalChunk;
use crate::local_arena::alloc_value::acquire_chunk_ref;

/// `&LocalArena<A>` is the allocator handle.
///
/// Every nonempty returned block retains exactly one chunk reference. In-place
/// resize keeps that reference, replacement resize transfers responsibility
/// to the replacement, and matching deallocation releases it. Zero-sized
/// results use dangling pointers and retain no chunk reference.
///
/// # Safety
///
/// `deallocate` and resize operations require a live block from this arena and
/// a layout that fits that block. A returned block from a successful resize
/// is valid input to the next operation; the old block is valid only if the
/// resize did not consume it.
// SAFETY: nonempty blocks from allocation and resize retain one local chunk
// reference that deallocation can recover and release. Zero-sized blocks
// retain none and are rejected before header recovery.
unsafe impl<A: Allocator + Clone> Allocator for &LocalArena<A> {
    fn allocate(&self, layout: Layout) -> Result<NonNull<[u8]>, AllocError> {
        // Route through the chunk path so the returned pointer can
        // outlive the current mutator borrow via a per-allocation +1 refcount.
        // Reject alignments at/above the smart-pointer ceiling (as `alloc_box` /
        // `alloc_rc` do): the header-from-mask helper requires the value to lie
        // strictly inside the first `CHUNK_ALIGN` bytes of the chunk.
        if self.rejects_smart_ptr_align(layout.align()) {
            return Err(AllocError);
        }
        // Zero-byte allocations need a non-null, well-aligned pointer but no
        // chunk state (mirroring `std::alloc::Global`).
        if layout.size() == 0 {
            let dangling = layout.dangling_ptr();
            return Ok(NonNull::slice_from_raw_parts(dangling, 0));
        }
        debug_assert_ne!(
            layout.size(),
            0,
            "zero-sized layouts returned through the dangling-pointer path above"
        );
        // Refill / oversized hint includes one alignment slack so
        // `try_alloc(size, align)` always succeeds inside a chunk sized
        // for this allocation, regardless of the bump cursor's pre-alignment.
        let refill_hint = layout.size().saturating_add(layout.align());
        loop {
            if let Some((slot, chunk_ptr)) = self.current().try_alloc_with_chunk(layout.size(), layout.align()) {
                let chunk_ref = self.acquire_current_chunk_ref(chunk_ptr);
                let slot = slot.as_non_null();
                _ = chunk_ref.forget();
                return Ok(NonNull::slice_from_raw_parts(slot, layout.size()));
            }
            if self.is_oversized(refill_hint) {
                return self
                    .alloc_oversized_shared_with(refill_hint, |mutator, chunk_ptr| {
                        let (slot, _chunk) = mutator
                            .try_alloc_with_chunk(layout.size(), layout.align())
                            .expect("dedicated oversized chunk sized to fit allocation + alignment slack");
                        let chunk_ref = acquire_chunk_ref::<A>(chunk_ptr);
                        let slot = slot.as_non_null();
                        _ = chunk_ref.forget();
                        NonNull::slice_from_raw_parts(slot, layout.size())
                    })
                    .map_err(Into::into);
            }
            self.refill(refill_hint)?;
        }
    }

    unsafe fn deallocate(&self, ptr: NonNull<u8>, layout: Layout) {
        // Zero-byte allocations don't own any chunk refcount (see
        // `allocate`); nothing to release.
        if layout.size() == 0 {
            return;
        }
        // SAFETY: the caller guarantees this nonempty block is live, comes
        // from this arena, and fits `layout`. It therefore retained exactly one
        // `LocalChunk` reference through allocation or resize, which this
        // adopts and releases. Zero-sized blocks returned before header
        // recovery.
        let _ref: ChunkRef<A, LocalChunk<A>> = unsafe { ChunkRef::from_value_ptr(ptr) };
    }

    unsafe fn grow(&self, ptr: NonNull<u8>, old_layout: Layout, new_layout: Layout) -> Result<NonNull<[u8]>, AllocError> {
        // A pointer aligned for the old layout also satisfies a weaker
        // alignment. A nonempty old block is required because a dangling
        // zero-sized pointer does not identify a retained chunk.
        // #[gamma::skip(cond.always_false, logical.and_remove_left, logical.and_remove_right, logical.and_to_or, relational.ne_to_eq, relational.le_to_lt, literal.int_increment, expr.decrement, reason = "All these mutations disable the fast path or make it miss; the grow contract permits the allocation-copy fallback for a valid result.")]
        if old_layout.size() != 0
            && new_layout.align() <= old_layout.align()
            && self.try_grow_local_in_place(ptr.as_ptr() as usize, old_layout.size(), new_layout.size())
        {
            return Ok(NonNull::slice_from_raw_parts(ptr, new_layout.size()));
        }

        // Otherwise allocate-copy-deallocate. The new allocation acquires its
        // own +1 chunk refcount; the old refcount is released by `deallocate`
        // below.
        let new = self.allocate(new_layout)?;
        // #[gamma::skip(cond.always_true, reason = "The added zero-sized u8 copy has valid aligned nonnull pointers and copies no bytes")]
        if old_layout.size() != 0 {
            // SAFETY: the live old block is valid for the copied length under
            // the caller's fitting `old_layout`. The fresh block is writable
            // for that length and disjoint from the old block. The raw copy
            // preserves potentially uninitialized bytes; an initialized-byte
            // view would be invalid here.
            unsafe {
                ptr::copy_nonoverlapping(ptr.as_ptr(), new.cast::<u8>().as_ptr(), old_layout.size());
            }
        }
        // SAFETY: caller upholds `deallocate`'s contract for `ptr`.
        unsafe { self.deallocate(ptr, old_layout) };
        Ok(new)
    }

    unsafe fn grow_zeroed(&self, ptr: NonNull<u8>, old_layout: Layout, new_layout: Layout) -> Result<NonNull<[u8]>, AllocError> {
        // #[gamma::skip(logical.and_remove_left, logical.and_remove_right, logical.and_to_or, literal.int_increment, reason = "These mutations disable in-place growth or make the fast-path candidate miss; reallocating and copying is equivalent under the allocator contract.")]
        if old_layout.size() != 0
            && new_layout.align() <= old_layout.align()
            && self.try_grow_local_in_place(ptr.as_ptr() as usize, old_layout.size(), new_layout.size())
        {
            // SAFETY: successful in-place growth extended this allocation
            // through `new_layout.size()`; only the newly exposed tail is
            // written.
            unsafe {
                ptr.as_ptr()
                    .add(old_layout.size())
                    .write_bytes(0, new_layout.size() - old_layout.size());
            }
            return Ok(NonNull::slice_from_raw_parts(ptr, new_layout.size()));
        }

        let new = self.allocate_zeroed(new_layout)?;
        // SAFETY: the live old block is valid for the copied length under the
        // caller's fitting `old_layout`. The fresh zeroed block is writable
        // for that length and disjoint. The raw copy preserves the old bytes'
        // initialization state and initializes no bytes in the prefix as a
        // replacement for that copy.
        unsafe {
            ptr::copy_nonoverlapping(ptr.as_ptr(), new.cast::<u8>().as_ptr(), old_layout.size());
            self.deallocate(ptr, old_layout);
        }
        Ok(new)
    }

    unsafe fn shrink(&self, ptr: NonNull<u8>, old_layout: Layout, new_layout: Layout) -> Result<NonNull<[u8]>, AllocError> {
        // Keeping a larger bump block is legal: `new_layout` fits it, and
        // deallocation does not require the original size. Avoiding a fresh
        // allocation also avoids abandoning both the old and copied blocks.
        // #[gamma::skip(cond.always_false, logical.and_remove_left, logical.and_remove_right, logical.and_to_or, relational.ne_to_eq, relational.le_to_lt, literal.int_increment, reason = "These mutations choose the allocation-copy path instead of reuse; both satisfy the shrink contract and preserve the retained prefix.")]
        if new_layout.size() != 0 && new_layout.align() <= old_layout.align() {
            return Ok(NonNull::slice_from_raw_parts(ptr, new_layout.size()));
        }

        let new = self.allocate(new_layout)?;
        // #[gamma::skip(cond.always_true, reason = "The added zero-sized u8 copy has valid aligned nonnull pointers and copies no bytes")]
        // #[gamma::skip(literal.int_increment, reason = "Changing the zero test to one only enables an equivalent zero-byte copy for zero-sized destinations")]
        if new_layout.size() != 0 {
            // SAFETY: the shrink contract guarantees the old block covers
            // `new_layout.size()` bytes; the allocations do not overlap.
            unsafe {
                ptr::copy_nonoverlapping(ptr.as_ptr(), new.cast::<u8>().as_ptr(), new_layout.size());
            }
        }
        // SAFETY: caller upholds `deallocate`'s contract for `ptr`.
        unsafe { self.deallocate(ptr, old_layout) };
        Ok(new)
    }
}

/// `allocator-api2` 0.2 compatibility for arena-backed collections such as
/// `hashbrown`.
// SAFETY: forwards under the same live-block and fitting-layout contract. The
// 0.4 implementation proves that every returned nonempty block retains one
// local chunk reference and zero-sized blocks retain none. Only the zero-payload
// `AllocError` type differs between versions.
unsafe impl<A: Allocator + Clone> allocator_api2_02::alloc::Allocator for &LocalArena<A> {
    #[inline]
    #[expect(clippy::map_err_ignore, reason = "AllocError carries no payload; only the variant is bridged")]
    fn allocate(&self, layout: Layout) -> Result<NonNull<[u8]>, allocator_api2_02::alloc::AllocError> {
        <&LocalArena<A> as Allocator>::allocate(self, layout).map_err(|_| allocator_api2_02::alloc::AllocError)
    }

    #[inline]
    unsafe fn deallocate(&self, ptr: NonNull<u8>, layout: Layout) {
        // SAFETY: forwarded to the 0.4 impl under the same contract.
        unsafe { <&LocalArena<A> as Allocator>::deallocate(self, ptr, layout) };
    }

    #[inline]
    #[expect(clippy::map_err_ignore, reason = "AllocError carries no payload; only the variant is bridged")]
    unsafe fn grow(
        &self,
        ptr: NonNull<u8>,
        old_layout: Layout,
        new_layout: Layout,
    ) -> Result<NonNull<[u8]>, allocator_api2_02::alloc::AllocError> {
        // SAFETY: forwarded to the 0.4 impl under the same contract.
        unsafe { <&LocalArena<A> as Allocator>::grow(self, ptr, old_layout, new_layout) }.map_err(|_| allocator_api2_02::alloc::AllocError)
    }

    #[inline]
    #[expect(clippy::map_err_ignore, reason = "AllocError carries no payload; only the variant is bridged")]
    unsafe fn grow_zeroed(
        &self,
        ptr: NonNull<u8>,
        old_layout: Layout,
        new_layout: Layout,
    ) -> Result<NonNull<[u8]>, allocator_api2_02::alloc::AllocError> {
        // SAFETY: forwarded to the 0.4 impl under the same contract.
        unsafe { <&LocalArena<A> as Allocator>::grow_zeroed(self, ptr, old_layout, new_layout) }
            .map_err(|_| allocator_api2_02::alloc::AllocError)
    }

    #[inline]
    #[expect(clippy::map_err_ignore, reason = "AllocError carries no payload; only the variant is bridged")]
    unsafe fn shrink(
        &self,
        ptr: NonNull<u8>,
        old_layout: Layout,
        new_layout: Layout,
    ) -> Result<NonNull<[u8]>, allocator_api2_02::alloc::AllocError> {
        // SAFETY: forwarded to the 0.4 impl under the same contract.
        unsafe { <&LocalArena<A> as Allocator>::shrink(self, ptr, old_layout, new_layout) }
            .map_err(|_| allocator_api2_02::alloc::AllocError)
    }
}

#[cfg(test)]
mod tests {
    use core::alloc::Layout;
    use core::cell::Cell;
    use std::rc::Rc;

    use allocator_api2::alloc::{AllocError, Allocator as CurrentAllocator, Global};
    use allocator_api2_02::alloc::Allocator as LegacyAllocator;

    use crate::LocalArena;

    #[derive(Clone)]
    struct TrackingAllocator {
        deallocations: Rc<Cell<usize>>,
    }

    // SAFETY: all allocation operations are forwarded to `Global`; the
    // thread-affine counter only observes successful deallocations.
    unsafe impl CurrentAllocator for TrackingAllocator {
        fn allocate(&self, layout: Layout) -> Result<core::ptr::NonNull<[u8]>, AllocError> {
            Global.allocate(layout)
        }

        unsafe fn deallocate(&self, ptr: core::ptr::NonNull<u8>, layout: Layout) {
            // SAFETY: `ptr` and `layout` are forwarded from the same allocator contract.
            unsafe { Global.deallocate(ptr, layout) };
            self.deallocations.set(self.deallocations.get() + 1);
        }
    }

    fn assert_single_allocator_chunk_reclaimed(use_legacy: bool) {
        let deallocations = Rc::new(Cell::new(0));
        let arena = LocalArena::new_in(TrackingAllocator {
            deallocations: Rc::clone(&deallocations),
        });
        let layout = Layout::from_size_align(64, 8).unwrap();
        let pointer = if use_legacy {
            LegacyAllocator::allocate(&&arena, layout).unwrap().cast::<u8>()
        } else {
            CurrentAllocator::allocate(&&arena, layout).unwrap().cast::<u8>()
        };
        let chunk = arena.current().chunk_ptr().expect("allocation installs a chunk");
        // SAFETY: the live current mutator owns this chunk, and the allocator
        // allocation has not yet released its second reference.
        assert!(!unsafe { chunk.as_ref() }.is_sole_owner());

        if use_legacy {
            // SAFETY: `pointer` came from the 0.2 allocator path.
            unsafe { LegacyAllocator::deallocate(&&arena, pointer, layout) };
        } else {
            // SAFETY: `pointer` came from the 0.4 allocator path.
            unsafe { CurrentAllocator::deallocate(&&arena, pointer, layout) };
        }
        // SAFETY: releasing the allocation leaves the current mutator's
        // reference live, and no operation between calls displaced the chunk.
        assert!(unsafe { chunk.as_ref() }.is_sole_owner());

        drop(arena);
        // The arena's mutator reference reaches zero, the provider recycles the
        // chunk, and provider drop returns it to the tracking allocator.
        assert_eq!(deallocations.get(), 1);
    }

    #[test]
    fn allocator_deallocation_reclaims_local_chunk_through_provider() {
        assert_single_allocator_chunk_reclaimed(false);
    }

    #[test]
    fn legacy_allocator_deallocation_reclaims_local_chunk_through_provider() {
        assert_single_allocator_chunk_reclaimed(true);
    }

    #[test]
    fn in_place_zeroed_growth_does_not_overwrite_initialized_spare_bytes() {
        let arena = LocalArena::new();
        let handle = &arena;
        let old_layout = Layout::from_size_align(8, 1).unwrap();
        let old = CurrentAllocator::allocate(&handle, old_layout).unwrap().cast::<u8>();
        // SAFETY: the exclusively owned allocation is writable for
        // `old_layout.size()` bytes.
        unsafe { old.as_ptr().write_bytes(0x71, old_layout.size()) };
        let spare = arena.current().try_alloc_bytes(24).unwrap().init_copy_from_slice(&[0xa7; 24]);
        let spare_pointer = spare.as_ptr();
        assert_eq!(spare_pointer.addr(), old.as_ptr().addr() + 8);
        assert!(arena.current().try_reclaim_tail(spare_pointer.addr() + 24, 24));
        let grown_layout = Layout::from_size_align(16, 1).unwrap();
        // SAFETY: old is live with old_layout, and grown_layout extends it with unchanged alignment.
        let grown = unsafe { CurrentAllocator::grow_zeroed(&handle, old, old_layout, grown_layout) }.unwrap();
        assert_eq!(grown.cast::<u8>(), old);
        // SAFETY: the grown slice covers the preserved `old_layout` prefix and
        // the extension that `grow_zeroed` initialized.
        let initialized = unsafe { core::slice::from_raw_parts(grown.cast::<u8>().as_ptr(), grown_layout.size()) };
        assert_eq!(initialized, [&[0x71; 8][..], &[0; 8]].concat());
        // SAFETY: this tail lies wholly in initialized, still-live backing
        // storage after the grown region.
        let untouched = unsafe { core::slice::from_raw_parts(spare_pointer.wrapping_add(8), 16) };
        assert_eq!(untouched, [0xa7; 16]);
        // SAFETY: the grown allocation remains live with its exact returned layout.
        unsafe { CurrentAllocator::deallocate(&handle, grown.cast(), grown_layout) };
    }

    #[test]
    fn legacy_allocator_grow_preserves_allocation() {
        let arena = LocalArena::new();
        let handle: &LocalArena = &arena;
        let layout = Layout::from_size_align(64, 8).unwrap();
        let p = LegacyAllocator::allocate(&handle, layout).expect("legacy allocate");
        let new_layout = Layout::from_size_align(128, 8).unwrap();
        // SAFETY: `p` came from `allocate` with `layout`, and `new_layout` is larger.
        let p = unsafe { LegacyAllocator::grow(&handle, p.cast::<u8>(), layout, new_layout) }.expect("legacy grow");
        // SAFETY: `p` came from `grow` with `new_layout`.
        unsafe { LegacyAllocator::deallocate(&handle, p.cast::<u8>(), new_layout) };
    }

    #[test]
    fn legacy_allocator_zeroed_growth_preserves_bytes_through_shrink() {
        let arena = LocalArena::new();
        let handle: &LocalArena = &arena;
        let old_layout = Layout::from_size_align(8, 8).unwrap();
        let p = LegacyAllocator::allocate(&handle, old_layout).expect("legacy allocate for zeroed growth");
        // SAFETY: `p` addresses the eight bytes returned above.
        unsafe { p.cast::<u8>().as_ptr().write_bytes(0xA5, old_layout.size()) };
        let grown_layout = Layout::from_size_align(32, 16).unwrap();
        // SAFETY: `p` came from `allocate` with `old_layout`, and
        // `grown_layout` is larger and suitably aligned.
        let p = unsafe { LegacyAllocator::grow_zeroed(&handle, p.cast::<u8>(), old_layout, grown_layout) }.expect("legacy zeroed growth");
        // SAFETY: `p` addresses the 32 initialized bytes returned above.
        let bytes = unsafe { core::slice::from_raw_parts(p.cast::<u8>().as_ptr(), grown_layout.size()) };
        assert_eq!(&bytes[..old_layout.size()], &[0xA5; 8]);
        assert_eq!(&bytes[old_layout.size()..], &[0; 24]);

        let shrunk_layout = Layout::from_size_align(8, 8).unwrap();
        // SAFETY: `p` came from `grow_zeroed` with `grown_layout`, and
        // `shrunk_layout` fits within it.
        let p = unsafe { LegacyAllocator::shrink(&handle, p.cast::<u8>(), grown_layout, shrunk_layout) }.expect("legacy shrink");
        // SAFETY: `p` addresses the eight initialized bytes retained above.
        let bytes = unsafe { core::slice::from_raw_parts(p.cast::<u8>().as_ptr(), shrunk_layout.size()) };
        assert_eq!(bytes, &[0xA5; 8]);
        // SAFETY: `p` came from `shrink` with `shrunk_layout`.
        unsafe { LegacyAllocator::deallocate(&handle, p.cast::<u8>(), shrunk_layout) };
    }

    #[test]
    fn legacy_allocator_shrink_to_zero_size() {
        let arena = LocalArena::new();
        let handle: &LocalArena = &arena;
        let old_layout = Layout::from_size_align(8, 8).unwrap();
        let p = LegacyAllocator::allocate(&handle, old_layout).expect("legacy allocate for zero-sized shrink");
        let empty_layout = Layout::from_size_align(0, old_layout.align()).unwrap();
        // SAFETY: `p` came from `allocate` with `old_layout`, and an empty
        // allocation fits within it.
        let p = unsafe { LegacyAllocator::shrink(&handle, p.cast::<u8>(), old_layout, empty_layout) }.expect("legacy zero-sized shrink");
        assert_eq!(p.len(), 0);
        // SAFETY: `p` came from `shrink` with `empty_layout`.
        unsafe { LegacyAllocator::deallocate(&handle, p.cast::<u8>(), empty_layout) };
    }

    #[test]
    fn legacy_allocator_rejects_unsupported_alignment() {
        let arena = LocalArena::new();
        let handle: &LocalArena = &arena;
        let over_aligned = Layout::from_size_align(8, arena.smart_ptr_align_cap()).unwrap();
        LegacyAllocator::allocate(&handle, over_aligned).expect_err("over-aligned request must be rejected");
    }
}
