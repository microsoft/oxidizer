// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Non-atomic reference-counted chunk for [`LocalArena`](crate::LocalArena).

#![expect(
    unsafe_op_in_unsafe_fn,
    reason = "raw chunk operations document their safety contract at item level"
)]
#![allow(
    clippy::cast_ptr_alignment,
    clippy::undocumented_unsafe_blocks,
    reason = "raw chunk allocation and header projection document safety at their item boundaries"
)]

use alloc::rc::{Rc, Weak};
use core::cell::{Cell, UnsafeCell};
use core::mem;
use core::num::NonZero;
use core::ptr::{self, NonNull};

use allocator_api2::alloc::Allocator;

use super::chunk_alloc::{alloc_chunk_raw, chunk_alloc_size, chunk_layout};
use super::constants::{CHUNK_ALIGN, MAX_CHUNK_BYTES, refcount_overflow_abort};
use super::local_chunk_provider::LocalChunkProvider;
use crate::AllocError;

/// A bump chunk whose ownership and cache links stay on one thread.
#[repr(C)]
pub(crate) struct LocalChunk<A: Allocator + Clone> {
    allocator: Rc<A>,
    provider: Weak<LocalChunkProvider<A>>,
    capacity: usize,
    ref_count: Cell<usize>,
    next: Cell<*mut u8>,
    wasted_at_retire: Cell<u32>,
    data: [UnsafeCell<u8>],
}

impl<A: Allocator + Clone> LocalChunk<A> {
    /// Fixed header size; the payload begins immediately after it.
    #[inline]
    pub(crate) const fn header_size() -> usize {
        mem::offset_of!(Self, wasted_at_retire) + mem::size_of::<Cell<u32>>()
    }

    #[inline]
    const fn value_align() -> usize {
        let a = mem::align_of::<Rc<A>>();
        let b = mem::align_of::<usize>();
        if a >= b { a } else { b }
    }

    #[inline]
    const fn struct_align() -> usize {
        if CHUNK_ALIGN >= Self::value_align() {
            CHUNK_ALIGN
        } else {
            Self::value_align()
        }
    }

    /// Allocates and initializes a chunk with its mutator reference.
    pub(crate) fn allocate(
        allocator: Rc<A>,
        provider: Weak<LocalChunkProvider<A>>,
        payload_size: usize,
        cacheable: bool,
    ) -> Result<NonNull<Self>, AllocError> {
        let (raw, _) = alloc_chunk_raw(
            allocator.as_ref(),
            Self::header_size(),
            payload_size,
            Self::value_align(),
            Self::struct_align(),
        )?;
        let fat: *mut Self = ptr::slice_from_raw_parts_mut(raw, payload_size) as *mut Self;
        // SAFETY: allocation is fresh and aligned for every header field. The
        // unsized payload remains uninitialized for the bump allocator.
        unsafe {
            ptr::write(&raw mut (*fat).allocator, allocator);
            ptr::write(&raw mut (*fat).provider, provider);
            ptr::write(&raw mut (*fat).capacity, Self::encode_capacity(payload_size, cacheable));
            ptr::write(&raw mut (*fat).ref_count, Cell::new(1));
            ptr::write(&raw mut (*fat).next, Cell::new(ptr::null_mut()));
            ptr::write(&raw mut (*fat).wasted_at_retire, Cell::new(0));
            Ok(NonNull::new_unchecked(fat))
        }
    }

    /// Returns the rounded backing allocation footprint.
    #[inline]
    pub(crate) fn footprint(payload: usize) -> Result<usize, AllocError> {
        chunk_alloc_size(Self::header_size(), payload, Self::value_align())
    }

    /// Recovers the header while preserving the value pointer's provenance.
    #[inline]
    ///
    /// # Safety
    ///
    /// `value` must point into the first 64 KiB tile of a live `Self` chunk.
    pub(crate) unsafe fn header_from_value_ptr(value: NonNull<u8>) -> NonNull<u8> {
        value.map_addr(|addr: NonZero<usize>| {
            // SAFETY: masking a nonzero payload address down to its 64 KiB
            // base cannot produce zero for an allocated chunk.
            unsafe { NonZero::new_unchecked(addr.get() & !(CHUNK_ALIGN - 1)) }
        })
    }

    /// Reconstructs the fat chunk pointer.
    ///
    /// # Safety
    ///
    /// `header` must carry provenance for a live `LocalChunk`.
    #[inline]
    #[expect(clippy::cast_ptr_alignment, reason = "the 64 KiB chunk base is aligned for the capacity field")]
    pub(crate) unsafe fn header_to_fat(header: *mut u8) -> *mut Self {
        let capacity_offset = mem::offset_of!(Self, capacity);
        let capacity = Self::decode_capacity(ptr::read(header.add(capacity_offset).cast::<usize>()));
        ptr::slice_from_raw_parts_mut(header, capacity) as *mut Self
    }

    /// Returns the payload start.
    ///
    /// # Safety
    ///
    /// `chunk` must be live.
    #[inline]
    pub(crate) unsafe fn payload_ptr(chunk: NonNull<Self>) -> NonNull<u8> {
        let data: *mut [UnsafeCell<u8>] = &raw mut (*chunk.as_ptr()).data;
        // SAFETY: a slice tail is represented by a non-null pointer, including
        // for an empty payload.
        unsafe { NonNull::new_unchecked(data.cast::<u8>()) }
    }

    #[inline]
    pub(crate) fn capacity(&self) -> usize {
        Self::decode_capacity(self.capacity)
    }

    /// Returns whether this chunk entered through a normal cacheable class.
    #[inline]
    pub(crate) fn is_cacheable(&self) -> bool {
        self.capacity & Self::one_shot_flag() == 0
    }

    /// Marks oversized capacity values without expanding the chunk header.
    const fn one_shot_flag() -> usize {
        1_usize << (usize::BITS - 1)
    }

    /// Stores the acquisition class in the unused high capacity bit.
    const fn encode_capacity(payload: usize, cacheable: bool) -> usize {
        debug_assert!(payload < Self::one_shot_flag());
        payload | if cacheable { 0 } else { Self::one_shot_flag() }
    }

    /// Returns the payload capacity without its acquisition-class marker.
    const fn decode_capacity(capacity: usize) -> usize {
        capacity & !Self::one_shot_flag()
    }

    /// Adds one chunk reference, aborting rather than wrapping on overflow.
    #[inline]
    pub(crate) fn inc_ref(&self) {
        #[cfg_attr(coverage_nightly, coverage(off))]
        #[inline(never)]
        #[cold]
        fn overflow() -> ! {
            refcount_overflow_abort()
        }
        let Some(next) = self.ref_count.get().checked_add(1) else {
            overflow();
        };
        self.ref_count.set(next);
    }

    /// Releases one reference and reports whether it reached zero.
    ///
    /// # Safety
    ///
    /// The caller must own the reference being released.
    #[inline]
    pub(crate) unsafe fn dec_ref(chunk: NonNull<Self>) -> bool {
        // SAFETY: the caller keeps the chunk live while releasing its owned
        // reference.
        let value = unsafe { chunk.as_ref() }.ref_count.get();
        debug_assert!(value != 0, "a released local chunk reference must be live");
        let next = value - 1;
        // SAFETY: the same live header is used for the local counter update.
        unsafe { chunk.as_ref() }.ref_count.set(next);
        next == 0
    }

    /// Reinitializes a cached zero-reference chunk for an acquire.
    ///
    /// # Safety
    ///
    /// `chunk` must have been popped exclusively from the provider cache.
    #[inline]
    pub(crate) unsafe fn reinit_for_acquire(chunk: NonNull<Self>) {
        // SAFETY: the caller owns the cached chunk exclusively.
        unsafe { chunk.as_ref() }.ref_count.set(1);
    }

    /// Returns whether the mutator's reference is the sole reference.
    #[inline]
    pub(crate) fn is_sole_owner(&self) -> bool {
        self.ref_count.get() == 1
    }

    /// Reads the non-atomic intrusive link.
    ///
    /// # Safety
    ///
    /// The caller must hold exclusive access to the live chunk.
    #[inline]
    pub(crate) unsafe fn next(chunk: NonNull<Self>) -> *mut u8 {
        // SAFETY: forwarded from the caller.
        unsafe { chunk.as_ref() }.next.get()
    }

    /// Writes the non-atomic intrusive link.
    ///
    /// # Safety
    ///
    /// The caller must hold exclusive access to the live chunk.
    #[inline]
    pub(crate) unsafe fn set_next(chunk: NonNull<Self>, next: *mut u8) {
        // SAFETY: forwarded from the caller.
        unsafe { chunk.as_ref() }.next.set(next);
    }

    /// Destroys a unique zero-reference chunk.
    ///
    /// # Safety
    ///
    /// `chunk` must have no live references.
    pub(crate) unsafe fn destroy(chunk: NonNull<Self>) {
        let capacity = unsafe { chunk.as_ref() }.capacity();
        let allocator = unsafe { ptr::read(&raw const (*chunk.as_ptr()).allocator) };
        // SAFETY: each field belongs to the live, exclusively-owned header.
        unsafe {
            ptr::drop_in_place(&raw mut (*chunk.as_ptr()).provider);
            let layout = chunk_layout(Self::header_size(), capacity, Self::value_align(), Self::struct_align())
                .expect("the local chunk layout matched the allocation call");
            allocator.deallocate(NonNull::new_unchecked(chunk.as_ptr().cast::<u8>()), layout);
        }
        drop(allocator);
    }

    /// Recycles or destroys a zero-reference chunk.
    ///
    /// # Safety
    ///
    /// `chunk` must have no live references.
    #[cold]
    pub(crate) unsafe fn teardown_and_release(chunk: NonNull<Self>) {
        let provider = unsafe { chunk.as_ref() }.provider.upgrade();
        if let Some(provider) = provider {
            // SAFETY: the chunk is uniquely owned at refcount zero.
            unsafe { provider.release(chunk) };
        } else {
            // SAFETY: the chunk is uniquely owned at refcount zero.
            unsafe { Self::destroy(chunk) };
        }
    }

    /// Records the unused tail for stats.
    ///
    /// # Safety
    ///
    /// `chunk` must be live and owned by the caller.
    #[cfg(any(test, feature = "stats"))]
    pub(crate) unsafe fn record_retire(chunk: NonNull<Self>, wasted: u32) {
        let chunk = unsafe { chunk.as_ref() };
        chunk.wasted_at_retire.set(wasted);
        if let Some(provider) = chunk.provider.upgrade() {
            provider.record_wasted_tail(u64::from(wasted));
        }
    }

    /// Reads the recorded wasted tail.
    #[cfg(any(test, feature = "stats"))]
    #[inline]
    pub(crate) fn wasted_at_retire(&self) -> u32 {
        self.wasted_at_retire.get()
    }
}

impl<A: Allocator + Clone> super::chunk_ops::ChunkOps<A> for LocalChunk<A> {
    #[inline]
    unsafe fn header_from_value_ptr(value: NonNull<u8>) -> NonNull<u8> {
        // SAFETY: forwarded from the caller.
        unsafe { Self::header_from_value_ptr(value) }
    }

    #[inline]
    unsafe fn header_to_fat(header: *mut u8) -> *mut Self {
        unsafe { Self::header_to_fat(header) }
    }

    #[inline]
    unsafe fn payload_ptr(chunk: NonNull<Self>) -> NonNull<u8> {
        unsafe { Self::payload_ptr(chunk) }
    }

    #[inline]
    unsafe fn capacity(chunk: NonNull<Self>) -> usize {
        // SAFETY: trait callers keep `chunk` live for the duration of the call.
        unsafe { chunk.as_ref() }.capacity()
    }

    #[inline]
    unsafe fn dec_ref(chunk: NonNull<Self>) -> bool {
        unsafe { Self::dec_ref(chunk) }
    }

    #[inline]
    unsafe fn teardown_and_release(chunk: NonNull<Self>) {
        unsafe { Self::teardown_and_release(chunk) };
    }

    #[inline]
    unsafe fn refund_refs_and_release_one(chunk: NonNull<Self>, refund: usize) -> bool {
        debug_assert!(refund == 0, "local chunks do not pre-credit references");
        unsafe { Self::dec_ref(chunk) }
    }

    #[inline]
    unsafe fn next(chunk: NonNull<Self>) -> *mut u8 {
        unsafe { Self::next(chunk) }
    }

    #[inline]
    unsafe fn set_next(chunk: NonNull<Self>, next: *mut u8) {
        unsafe { Self::set_next(chunk, next) };
    }

    #[cfg(any(test, feature = "stats"))]
    #[inline]
    unsafe fn record_retire(chunk: NonNull<Self>, wasted: u32) {
        unsafe { Self::record_retire(chunk, wasted) };
    }
}

/// Maximum payload for a normal-size local chunk.
#[inline]
pub(crate) const fn max_bump_extent<A: Allocator + Clone>() -> usize {
    MAX_CHUNK_BYTES - LocalChunk::<A>::header_size()
}
