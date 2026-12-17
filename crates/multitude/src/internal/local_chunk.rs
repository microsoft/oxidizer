// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Non-atomic reference-counted chunk for [`LocalArena`](crate::LocalArena).

#![expect(
    unsafe_op_in_unsafe_fn,
    reason = "raw chunk operations document their safety contract at item level"
)]
#![expect(
    clippy::undocumented_unsafe_blocks,
    reason = "item contracts require live, uniquely owned, or exclusively linked local chunks for each raw access"
)]

use alloc::rc::{Rc, Weak};
use core::cell::{Cell, UnsafeCell};
use core::mem;
use core::num::NonZero;
use core::ptr::{self, NonNull};

use allocator_api2::alloc::Allocator;

use crate::AllocError;
use crate::internal::chunk::ChunkAcquisition;
use crate::internal::chunk_alloc::{alloc_chunk_raw, chunk_alloc_size, chunk_layout, decode_capacity, encode_capacity, is_one_shot};
use crate::internal::chunk_ops::{ChunkLink, ChunkOps};
use crate::internal::constants::{CHUNK_ALIGN, MAX_CHUNK_BYTES, refcount_overflow_abort};
use crate::internal::local_chunk_provider::LocalChunkProvider;
use crate::internal::thin_dst::LocalStrong;

/// A bump chunk whose ownership and intrusive links stay on one thread.
#[repr(C)]
pub(crate) struct LocalChunk<A: Allocator + Clone> {
    /// Keeps the backing allocator alive until this chunk is deallocated.
    allocator: Rc<A>,
    /// Weak cache-return handle that does not keep the provider alive.
    provider: Weak<LocalChunkProvider<A>>,
    /// Packed payload byte count plus the one-shot acquisition flag.
    ///
    /// Use [`capacity`](Self::capacity) for the decoded payload length.
    capacity: usize,
    ref_count: Cell<usize>,
    next: Cell<*mut u8>,
    #[cfg(any(test, feature = "stats"))]
    wasted_at_retire: Cell<u32>,
    data: [UnsafeCell<u8>],
}

impl<A: Allocator + Clone> LocalChunk<A> {
    /// Fixed header size; the payload begins immediately after it.
    pub(crate) const fn header_size() -> usize {
        #[cfg(any(test, feature = "stats"))]
        {
            mem::offset_of!(Self, wasted_at_retire) + mem::size_of::<Cell<u32>>()
        }
        #[cfg(not(any(test, feature = "stats")))]
        {
            mem::offset_of!(Self, next) + mem::size_of::<Cell<*mut u8>>()
        }
    }

    const fn value_align() -> usize {
        let a = mem::align_of::<Rc<A>>();
        let b = mem::align_of::<usize>();
        if a >= b { a } else { b }
    }

    const fn struct_align() -> usize {
        let base = Self::value_align();
        if base >= CHUNK_ALIGN { base } else { CHUNK_ALIGN }
    }

    /// Allocates and initializes a chunk with its mutator reference.
    #[expect(
        clippy::cast_ptr_alignment,
        reason = "alloc_chunk_raw aligns the base for every field in the LocalChunk header"
    )]
    pub(in crate::internal) fn allocate(
        provider: &LocalChunkProvider<A>,
        acquisition: ChunkAcquisition,
    ) -> Result<NonNull<Self>, AllocError> {
        let (payload_size, one_shot) = match acquisition {
            ChunkAcquisition::Normal(class) => (
                class
                    .bytes()
                    .checked_sub(Self::header_size())
                    .expect("size classes exceed the fixed local chunk header"),
                false,
            ),
            ChunkAcquisition::OneShot { payload_size } => (payload_size, true),
        };
        // Rounding to `Self::value_align()` makes the adjacent header size
        // select the same backing layout.
        // #[gamma::skip(expr.decrement, reason = "The one-byte-smaller header still rounds to the same backing footprint and does not change the fixed payload length.")]
        let (raw, _) = alloc_chunk_raw(
            provider.allocator(),
            Self::header_size(),
            payload_size,
            Self::value_align(),
            Self::struct_align(),
        )?;
        let fat: *mut Self = ptr::slice_from_raw_parts_mut(raw, payload_size) as *mut Self;
        // SAFETY: allocation is fresh and aligned for every header field. The
        // unsized payload remains uninitialized for the bump allocator.
        unsafe {
            ptr::write(&raw mut (*fat).allocator, Rc::clone(provider.allocator_handle()));
            ptr::write(&raw mut (*fat).provider, provider.weak_handle());
            ptr::write(&raw mut (*fat).capacity, encode_capacity(payload_size, one_shot));
            ptr::write(&raw mut (*fat).ref_count, Cell::new(1));
            ptr::write(&raw mut (*fat).next, Cell::new(ptr::null_mut()));
            #[cfg(any(test, feature = "stats"))]
            ptr::write(&raw mut (*fat).wasted_at_retire, Cell::new(0));
            Ok(NonNull::new_unchecked(fat))
        }
    }

    /// Returns the rounded backing allocation footprint.
    pub(crate) fn footprint(payload: usize) -> Result<usize, AllocError> {
        // The footprint rounds to the field alignment, so the adjacent header
        // size cannot change any reachable normal or oversized layout.
        // #[gamma::skip(expr.decrement, reason = "The one-byte-smaller header has the same rounded value-aligned footprint for every reachable chunk layout.")]
        chunk_alloc_size(Self::header_size(), payload, Self::value_align())
    }

    /// Recovers the header while preserving the value pointer's provenance.
    ///
    /// # Safety
    ///
    /// `value` must point into the first `CHUNK_ALIGN` bytes of a live `Self`
    /// chunk whose allocation base is aligned to `CHUNK_ALIGN`.
    pub(crate) unsafe fn header_from_value_ptr(value: NonNull<u8>) -> NonNull<u8> {
        value.map_addr(|addr: NonZero<usize>| {
            // SAFETY: masking a nonzero address within the first CHUNK_ALIGN
            // bytes down to that boundary recovers the nonnull chunk base.
            unsafe { NonZero::new_unchecked(addr.get() & !(CHUNK_ALIGN - 1)) }
        })
    }

    /// Reconstructs the fat chunk pointer.
    ///
    /// # Safety
    ///
    /// `header` must identify the initialized allocation base of exactly
    /// `LocalChunk<A>`, with that allocation's original live provenance.
    /// The capacity field is read at its fixed offset from this base.
    #[expect(
        clippy::cast_ptr_alignment,
        reason = "the CHUNK_ALIGN allocation base aligns the capacity field at its fixed header offset"
    )]
    pub(crate) unsafe fn header_to_fat(header: *mut u8) -> *mut Self {
        let capacity_offset = mem::offset_of!(Self, capacity);
        let capacity = decode_capacity(ptr::read(header.add(capacity_offset).cast::<usize>()));
        ptr::slice_from_raw_parts_mut(header, capacity) as *mut Self
    }

    /// Returns the payload start.
    ///
    /// # Safety
    ///
    /// `chunk` must be live.
    pub(crate) unsafe fn payload_ptr(chunk: NonNull<Self>) -> NonNull<u8> {
        let data: *mut [UnsafeCell<u8>] = &raw mut (*chunk.as_ptr()).data;
        // SAFETY: a slice tail is represented by a non-null pointer, including
        // for an empty payload.
        unsafe { NonNull::new_unchecked(data.cast::<u8>()) }
    }

    /// Returns the decoded payload byte count.
    pub(crate) fn capacity(&self) -> usize {
        decode_capacity(self.capacity)
    }

    /// Reports whether the provider acquired this chunk through the one-shot route.
    pub(crate) fn is_one_shot(&self) -> bool {
        is_one_shot(self.capacity)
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
        let current = self.ref_count.get();
        if current == usize::MAX {
            overflow();
        }
        self.ref_count.set(current + 1);
    }

    /// Releases one reference and reports whether it reached zero.
    ///
    /// # Safety
    ///
    /// The caller must own the reference being released.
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
    pub(crate) unsafe fn reinit_for_acquire(chunk: NonNull<Self>) {
        // SAFETY: the caller owns the cached chunk exclusively.
        unsafe { chunk.as_ref() }.ref_count.set(1);
    }

    /// Returns whether the mutator's reference is the sole reference.
    pub(crate) fn is_sole_owner(&self) -> bool {
        self.ref_count.get() == 1
    }

    /// Reads the non-atomic intrusive link.
    ///
    /// # Safety
    ///
    /// The chunk must be live and the caller must have exclusive access to its
    /// intrusive link.
    pub(crate) unsafe fn next(chunk: NonNull<Self>) -> *mut u8 {
        // SAFETY: forwarded from the caller.
        unsafe { chunk.as_ref() }.next.get()
    }

    /// Writes the non-atomic intrusive link.
    ///
    /// # Safety
    ///
    /// The chunk must be live and the caller must have exclusive access to its
    /// intrusive link.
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
            // The rounded deallocation layout is unchanged by a one-byte
            // difference in the header input.
            // #[gamma::skip(expr.decrement, reason = "The one-byte-smaller header still computes the same aligned layout used by allocation.")]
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
    pub(crate) fn wasted_at_retire(&self) -> u32 {
        self.wasted_at_retire.get()
    }
}

// SAFETY: header recovery uses the aligned local chunk base and preserves
// provenance; payload and link operations stay within the exact `LocalChunk`
// allocation. The `Cell` reference count is confined to the same thread, and a
// decrement that returns true is the sole final-owner transition.
unsafe impl<A: Allocator + Clone> ChunkOps<A> for LocalChunk<A> {
    type FreezablePrefix = LocalStrong;

    unsafe fn header_from_value_ptr(value: NonNull<u8>) -> NonNull<u8> {
        // SAFETY: forwarded from the caller.
        unsafe { Self::header_from_value_ptr(value) }
    }

    unsafe fn header_to_fat(header: *mut u8) -> *mut Self {
        unsafe { Self::header_to_fat(header) }
    }

    unsafe fn payload_ptr(chunk: NonNull<Self>) -> NonNull<u8> {
        unsafe { Self::payload_ptr(chunk) }
    }

    unsafe fn capacity(chunk: NonNull<Self>) -> usize {
        // SAFETY: trait callers keep `chunk` live for the duration of the call.
        unsafe { chunk.as_ref() }.capacity()
    }

    unsafe fn dec_ref(chunk: NonNull<Self>) -> bool {
        unsafe { Self::dec_ref(chunk) }
    }

    unsafe fn teardown_and_release(chunk: NonNull<Self>) {
        unsafe { Self::teardown_and_release(chunk) };
    }

    unsafe fn next(chunk: NonNull<Self>) -> ChunkLink<Self> {
        unsafe { ChunkLink::from_header(Self::next(chunk)) }
    }

    unsafe fn set_next(chunk: NonNull<Self>, next: ChunkLink<Self>) {
        unsafe { Self::set_next(chunk, next.as_ptr()) };
    }

    #[cfg(any(test, feature = "stats"))]
    unsafe fn record_retire(chunk: NonNull<Self>, wasted: u32) {
        unsafe { Self::record_retire(chunk, wasted) };
    }
}

/// Maximum payload for a normal-size local chunk.
pub(crate) const fn max_bump_extent<A: Allocator + Clone>() -> usize {
    MAX_CHUNK_BYTES - LocalChunk::<A>::header_size()
}

#[cfg(test)]
mod tests {
    use core::alloc::Layout;

    use allocator_api2::alloc::Global;

    use super::*;
    use crate::internal::chunk_provider::ChunkProviderConfig;
    use crate::internal::constants::SizeClass;

    /// Allocates from the global allocator after poisoning unused storage.
    #[derive(Clone)]
    struct PoisoningAllocator {
        last_allocated: Rc<Cell<(usize, usize)>>,
        last_deallocated: Rc<Cell<(usize, usize)>>,
    }

    // SAFETY: allocation and deallocation forward unchanged to Global. The
    // poison write stays inside every successful allocation.
    unsafe impl Allocator for PoisoningAllocator {
        fn allocate(&self, layout: Layout) -> Result<NonNull<[u8]>, allocator_api2::alloc::AllocError> {
            let allocation = Global.allocate(layout)?;
            self.last_allocated.set((layout.size(), layout.align()));
            // SAFETY: `allocation` spans the bytes described by `layout`.
            unsafe { allocation.as_ptr().cast::<u8>().write_bytes(0xa5, layout.size()) };
            Ok(allocation)
        }

        unsafe fn deallocate(&self, ptr: NonNull<u8>, layout: Layout) {
            self.last_deallocated.set((layout.size(), layout.align()));
            // SAFETY: forwarding the exact allocation and layout from `Global`.
            unsafe { Global.deallocate(ptr, layout) };
        }
    }

    #[test]
    fn allocation_initializes_exact_chunk_layout_and_link() {
        let allocated = Rc::new(Cell::new((0, 0)));
        let deallocated = Rc::new(Cell::new((0, 0)));
        let allocator = PoisoningAllocator {
            last_allocated: Rc::clone(&allocated),
            last_deallocated: Rc::clone(&deallocated),
        };
        let provider = LocalChunkProvider::new(allocator, ChunkProviderConfig::default());
        let weak_count = Rc::weak_count(&provider);
        let chunk = provider.acquire(1, SizeClass::ZERO).unwrap();
        let capacity = SizeClass::ZERO.bytes() - LocalChunk::<PoisoningAllocator>::header_size();

        assert_eq!(allocated.get().0, SizeClass::ZERO.bytes());
        // SAFETY: the acquired chunk is live and belongs exclusively to this test.
        assert_eq!(unsafe { chunk.as_ref() }.capacity(), capacity);
        // SAFETY: the acquired chunk is live and its link was initialized.
        assert!(unsafe { LocalChunk::next(chunk) }.is_null());
        // SAFETY: the acquired chunk is live for the trait read.
        assert_eq!(
            unsafe { <LocalChunk<PoisoningAllocator> as ChunkOps<PoisoningAllocator>>::capacity(chunk) },
            capacity
        );
        assert_eq!(
            LocalChunk::<PoisoningAllocator>::footprint(capacity).unwrap(),
            SizeClass::ZERO.bytes()
        );
        assert_eq!(Rc::weak_count(&provider), weak_count + 1);

        // SAFETY: the test owns the only reference and transfers it to direct destruction.
        unsafe {
            assert!(LocalChunk::dec_ref(chunk));
            LocalChunk::destroy(chunk);
        }
        assert_eq!(Rc::weak_count(&provider), weak_count);
        assert_eq!(deallocated.get(), allocated.get());
    }

    #[test]
    fn record_retire_reports_and_releases_exact_waste() {
        let provider = LocalChunkProvider::new(Global, ChunkProviderConfig::default());
        let chunk = provider.acquire(1, SizeClass::ZERO).unwrap();

        // SAFETY: the test owns the live chunk reference.
        unsafe { LocalChunk::record_retire(chunk, 7) };
        assert_eq!(provider.wasted_tail_bytes(), 7);
        // SAFETY: the test releases its only reference before returning the
        // uniquely owned chunk to its provider.
        unsafe {
            assert!(LocalChunk::dec_ref(chunk));
            provider.release(chunk);
        }
        assert_eq!(provider.wasted_tail_bytes(), 0);
    }

    #[test]
    fn record_retire_preserves_waste_after_provider_drops() {
        let provider = LocalChunkProvider::new(Global, ChunkProviderConfig::default());
        let chunk = provider.acquire(16, SizeClass::ZERO).unwrap();

        drop(provider);
        // SAFETY: The test owns the acquired reference, and the chunk remains
        // live through its allocator handle after the provider drops.
        unsafe { LocalChunk::record_retire(chunk, 12) };
        // SAFETY: The recorded chunk remains live until the test releases it.
        assert_eq!(unsafe { chunk.as_ref() }.wasted_at_retire(), 12);
        // SAFETY: The acquired reference is released once, making the chunk
        // uniquely owned at refcount zero before teardown destroys it.
        unsafe {
            assert!(LocalChunk::dec_ref(chunk));
            LocalChunk::teardown_and_release(chunk);
        }
    }

    #[test]
    #[should_panic(expected = "multitude: refcount overflow (test)")]
    fn inc_ref_aborts_on_usize_max_overflow() {
        struct CleanupGuard(NonNull<LocalChunk<Global>>);
        impl Drop for CleanupGuard {
            fn drop(&mut self) {
                // SAFETY: the test exclusively owns this chunk for cleanup on unwind.
                unsafe {
                    self.0.as_ref().ref_count.set(1);
                    assert!(LocalChunk::dec_ref(self.0));
                    LocalChunk::destroy(self.0);
                }
            }
        }

        let provider = LocalChunkProvider::new(Global, ChunkProviderConfig::default());
        let chunk = provider.acquire(16, SizeClass::ZERO).unwrap();
        let _guard = CleanupGuard(chunk);
        // SAFETY: the test exclusively owns `chunk` and restores `ref_count` in `_guard`.
        unsafe {
            chunk.as_ref().ref_count.set(usize::MAX);
            chunk.as_ref().inc_ref();
        }
    }
}
