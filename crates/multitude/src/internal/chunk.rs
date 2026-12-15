// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Reference-counted arena chunk.
//!
//! A chunk backs every allocation style: arena-lifetime references (the
//! [`Alloc`](crate::Alloc) handles, which run their destructor eagerly) and the
//! escape-capable smart pointers (`Box` / `Arc` / `Rc`, which also drop eagerly).
//! Each `Box` or shared `Arc`/`Rc` owner family holds one chunk reference.
//! Refcounts and cache-list links are atomic
//! so handles released from any thread can race the arena's own teardown, and
//! the chunk holds a `Weak` provider back-pointer plus a shared allocator handle
//! so a smart pointer that outlives the arena can free the chunk itself.

// Raw-memory methods are `unsafe fn` with item-level safety contracts; inner
// unsafe blocks would not add a boundary here.
#![expect(unsafe_op_in_unsafe_fn, reason = "see module doc: inner unsafe blocks in unsafe fn add noise here")]
#![expect(clippy::unnecessary_safety_comment, reason = "safety rationale documented at function level")]

use alloc::sync::{Arc, Weak};
use core::cell::UnsafeCell;
use core::mem;
use core::ptr::{self, NonNull};
#[cfg(any(test, feature = "stats"))]
use core::sync::atomic::AtomicU32;
use core::sync::atomic::{AtomicPtr, AtomicUsize, Ordering};

use allocator_api2::alloc::Allocator;

use crate::AllocError;
use crate::internal::chunk_alloc::{chunk_alloc_size, decode_capacity, encode_capacity, is_one_shot};
use crate::internal::chunk_provider::ChunkProvider;
use crate::internal::constants::{CHUNK_ALIGN, SizeClass, refcount_overflow_abort};
use crate::sync_fence::fence;

#[cfg(test)]
#[path = "chunk_lifecycle_tests.rs"]
mod chunk_lifecycle_tests;

/// Identifies the lifecycle route used to acquire a chunk.
///
/// A normal chunk derives its payload from a size class and may return to the
/// cache. A one-shot chunk carries an arbitrary payload size and must be freed.
#[derive(Clone, Copy)]
pub(in crate::internal) enum ChunkAcquisition {
    Normal(SizeClass),
    OneShot { payload_size: usize },
}

/// A bump-allocation chunk whose allocations can outlive the arena.
///
/// Reference counts and cache-list links are atomic so that handles released
/// from any thread can safely race with the arena's own teardown path. The
/// header is followed in memory by the decoded payload length from `capacity`;
/// see
/// [`payload_ptr`](Self::payload_ptr).
#[repr(C)]
pub(crate) struct Chunk<A: Allocator + Clone> {
    /// Keeps the backing allocator alive until this chunk is deallocated.
    allocator: Arc<A>,
    /// Weak cache-return handle; detachment from the arena does not retain it.
    provider: Weak<ChunkProvider<A>>,
    /// Packed payload byte count plus the one-shot acquisition flag.
    ///
    /// Use [`capacity`](Self::capacity) for the decoded payload length.
    capacity: usize,
    ref_count: AtomicUsize,
    /// Intrusive cache-freelist / retired-list link. Atomic because releases
    /// can push from any thread; null when not linked.
    next: AtomicPtr<u8>,
    /// Wasted tail recorded when a `ChunkMutator` retires this chunk; released
    /// by [`ChunkProvider::release`].
    ///
    /// The field's release/acquire ordering and the last-reference acquire
    /// fence both make the recorded value visible before release.
    #[cfg(any(test, feature = "stats"))]
    wasted_at_retire: AtomicU32,
    /// Bump-payload tail. `[UnsafeCell<u8>]` permits payload writes through
    /// chunk borrows and keeps fat-pointer provenance over the full
    /// allocation. Bump allocations grow up from the front.
    data: [UnsafeCell<u8>],
}

fn credited_refcount(previous: usize, additional: usize) -> Option<usize> {
    previous.checked_add(additional)
}

#[test]
fn refcount_credit_accepts_the_exact_maximum_and_rejects_overflow() {
    assert_eq!(credited_refcount(1, 0), Some(1));
    assert_eq!(credited_refcount(1, 7), Some(8));
    assert_eq!(credited_refcount(usize::MAX - 7, 7), Some(usize::MAX));
    assert_eq!(credited_refcount(usize::MAX - 7, 8), None);
}

impl<A: Allocator + Clone> Chunk<A> {
    /// Reads the wasted-tail count stashed at retire time.
    #[cfg(any(test, feature = "stats"))]
    pub(in crate::internal) fn wasted_at_retire(&self) -> u32 {
        // Acquire pairs with `set_wasted_at_retire`'s Release store. The
        // last-reference path also executes an Acquire fence before release.
        self.wasted_at_retire.load(Ordering::Acquire)
    }

    /// Stashes wasted-tail bytes for release-time stats subtraction.
    ///
    /// `Release` pairs with the release-time acquire load. The last-reference
    /// acquire fence on the refcount provides the primary teardown ordering.
    #[cfg(any(test, feature = "stats"))]
    fn set_wasted_at_retire(&self, n: u32) {
        self.wasted_at_retire.store(n, Ordering::Release);
    }

    // This is the exact fixed header size for either feature layout.
    pub(in crate::internal) const fn header_size() -> usize {
        // Under `stats`, `wasted_at_retire` is the last fixed-size field;
        // otherwise it's `next`. The `[UnsafeCell<u8>]` tail has align 1 and
        // sits flush against whichever it is.
        #[cfg(any(test, feature = "stats"))]
        {
            mem::offset_of!(Self, wasted_at_retire) + mem::size_of::<AtomicU32>()
        }
        #[cfg(not(any(test, feature = "stats")))]
        {
            mem::offset_of!(Self, next) + mem::size_of::<AtomicPtr<u8>>()
        }
    }

    const fn struct_align() -> usize {
        let base = Self::value_align();
        if base >= CHUNK_ALIGN { base } else { CHUNK_ALIGN }
    }

    /// The chunk type's own alignment, used to round allocation size. This is
    /// separate from [`Self::struct_align`], the base-address alignment.
    const fn value_align() -> usize {
        let a = mem::align_of::<Arc<A>>();
        let b = mem::align_of::<usize>();
        if a >= b { a } else { b }
    }

    /// Recovers a thin chunk-header pointer from an in-payload pointer.
    ///
    /// Uses [`NonNull::byte_sub`] to preserve provenance.
    ///
    /// # Safety
    ///
    /// `value` must point into the first 64 KiB tile of a live `Self` chunk.
    pub(crate) unsafe fn header_from_value_ptr(value: NonNull<u8>) -> NonNull<u8> {
        let offset_within_chunk = (value.as_ptr() as usize) & (CHUNK_ALIGN - 1);
        // SAFETY: the smart-pointer invariant guarantees `value` lies
        // within the first `CHUNK_ALIGN` bytes of its chunk, so
        // `byte_sub(offset_within_chunk)` lands exactly on the chunk
        // header and stays within the original allocation's
        // provenance.
        unsafe { value.byte_sub(offset_within_chunk) }
    }

    /// Reconstructs the fat DST `*mut Self` from a thin header pointer
    /// by reading the chunk's `capacity` field.
    ///
    /// # Safety
    ///
    /// `header` must be the initialized base of a live allocation for exactly
    /// `Self`, with that allocation's original provenance. The capacity field
    /// is read at its fixed offset from this base.
    #[expect(
        clippy::cast_ptr_alignment,
        reason = "chunk header is over-aligned; capacity offset is a multiple of usize alignment"
    )]
    pub(crate) unsafe fn header_to_fat(header: *mut u8) -> *mut Self {
        let cap_field_offset = mem::offset_of!(Self, capacity);
        let cap = decode_capacity(ptr::read(header.add(cap_field_offset).cast::<usize>()));
        ptr::slice_from_raw_parts_mut(header, cap) as *mut Self
    }

    // A chunk allocation must remain within pointer-offset limits.
    #[expect(
        clippy::cast_ptr_alignment,
        reason = "alloc_chunk_raw returns storage aligned to struct_align(), which is at least Chunk's value alignment"
    )]
    pub(in crate::internal) fn allocate(provider: &ChunkProvider<A>, acquisition: ChunkAcquisition) -> Result<NonNull<Self>, AllocError> {
        let (payload_size, one_shot) = match acquisition {
            ChunkAcquisition::Normal(class) => (
                class
                    .bytes()
                    .checked_sub(Self::header_size())
                    .expect("size classes exceed the fixed chunk header"),
                false,
            ),
            ChunkAcquisition::OneShot { payload_size } => (payload_size, true),
        };
        let (raw_u8_ptr, _layout) = crate::internal::chunk_alloc::alloc_chunk_raw(
            provider.allocator_handle().as_ref(),
            Self::header_size(),
            payload_size,
            Self::value_align(),
            Self::struct_align(),
        )?;
        let fat: *mut Self = ptr::slice_from_raw_parts_mut(raw_u8_ptr, payload_size) as *mut Self;
        // SAFETY: `fat` points at freshly-allocated storage aligned for the
        // header. Each header field is initialized through a projected raw
        // pointer; the slice tail stays uninitialized for the bump allocator.
        unsafe {
            ptr::write(&raw mut (*fat).allocator, Arc::clone(provider.allocator_handle()));
            ptr::write(&raw mut (*fat).provider, provider.weak_handle());
            ptr::write(&raw mut (*fat).capacity, encode_capacity(payload_size, one_shot));
            ptr::write(&raw mut (*fat).ref_count, AtomicUsize::new(1));
            ptr::write(&raw mut (*fat).next, AtomicPtr::new(ptr::null_mut()));
            #[cfg(any(test, feature = "stats"))]
            ptr::write(&raw mut (*fat).wasted_at_retire, AtomicU32::new(0));
            Ok(NonNull::new_unchecked(fat))
        }
    }

    /// Rounded backing-allocation size (`Layout::size()`) of a chunk whose
    /// payload holds `payload` bytes. The single source of truth for chunk
    /// byte accounting: every reserve / release / cache path routes through
    /// here so the rounded footprint stays balanced.
    pub(in crate::internal) fn footprint(payload: usize) -> Result<usize, AllocError> {
        chunk_alloc_size(Self::header_size(), payload, Self::value_align())
    }

    pub(in crate::internal) unsafe fn payload_ptr(chunk: NonNull<Self>) -> NonNull<u8> {
        // SAFETY: project through the DST tail so the pointer keeps payload
        // provenance; `data_slice_ptr` is non-null and points at the first
        // payload byte.
        let data_slice_ptr: *mut [UnsafeCell<u8>] = &raw mut (*chunk.as_ptr()).data;
        NonNull::new_unchecked(data_slice_ptr.cast::<u8>())
    }

    /// # Safety
    ///
    /// Caller must hold the unique remaining reference (refcount observed
    /// zero with an acquire fence covering all prior releases).
    pub(in crate::internal) unsafe fn destroy(chunk: NonNull<Self>) {
        let header = Self::header_size();
        let header_ref = &*chunk.as_ptr();
        let capacity = header_ref.capacity();
        let allocator: Arc<A> = ptr::read(&raw const (*chunk.as_ptr()).allocator);
        ptr::drop_in_place(&raw mut (*chunk.as_ptr()).provider);
        let layout = crate::internal::chunk_alloc::chunk_layout(header, capacity, Self::value_align(), Self::struct_align())
            .expect("matches allocate(); header+capacity stayed within isize::MAX");
        let raw_ptr = chunk.as_ptr().cast::<u8>();
        allocator.deallocate(NonNull::new_unchecked(raw_ptr), layout);
        drop(allocator);
    }

    /// Pointer to the intrusive cache-freelist link storing a thin header
    /// pointer.
    ///
    /// # Safety
    ///
    /// Chunk must be allocated (header live); ordering of accesses
    /// through the returned pointer is the caller's responsibility.
    pub(in crate::internal) unsafe fn cache_link(chunk: NonNull<Self>) -> *const AtomicPtr<u8> {
        &raw const (*chunk.as_ptr()).next
    }

    /// Reads the intrusive `next` link using the owning-thread retired-list
    /// convention. Cache-freelist code accesses the same field through
    /// [`Self::cache_link`] with ordering that pairs with concurrent pushes;
    /// it must not use this relaxed helper.
    ///
    /// # Safety
    ///
    /// Chunk must be live; the caller must hold exclusive access to the
    /// intrusive link for the duration of the call (the owning-thread retired
    /// list still confines access to one thread).
    pub(crate) unsafe fn next(chunk: NonNull<Self>) -> *mut u8 {
        chunk.as_ref().next.load(Ordering::Relaxed)
    }

    /// Writes the intrusive `next` link. See [`Self::next`].
    ///
    /// # Safety
    ///
    /// Same as [`Self::next`].
    pub(crate) unsafe fn set_next(chunk: NonNull<Self>, next: *mut u8) {
        chunk.as_ref().next.store(next, Ordering::Relaxed);
    }

    /// Re-initializes a chunk popped from the cache: refcount → 1. The caller
    /// becomes the +1 holder.
    ///
    /// # Safety
    ///
    /// `chunk` must be a freshly popped, refcount-zero, uniquely-owned
    /// chunk; the cache link is invalidated by this call.
    pub(in crate::internal) unsafe fn reinit_for_acquire(chunk: NonNull<Self>) {
        // SAFETY: caller owns the unique reference; the store is safe to
        // issue unconditionally.
        let r = &*chunk.as_ptr();
        r.ref_count.store(1, Ordering::Relaxed);
    }

    /// Overwrites the refcount. Test-only seam so unit tests can drive
    /// refcount-dependent paths (e.g. the overflow guard) without poking
    /// the field directly.
    #[cfg(test)]
    fn set_ref_count_for_test(&self, count: usize) {
        self.ref_count.store(count, Ordering::Relaxed);
    }

    /// Releases one strong ref and routes zero-ref chunks through
    /// [`teardown_and_release`](Self::teardown_and_release).
    ///
    /// # Safety
    ///
    /// Caller must hold exactly one strong reference to `chunk` that
    /// is being released by this call; after the call returns the
    /// caller must not dereference `chunk` again.
    pub(in crate::internal) unsafe fn release_one_ref(chunk: NonNull<Self>) {
        // SAFETY: caller holds a +1 we are releasing. `dec_ref`
        // observes the previous refcount; if it returns true the
        // caller holds the unique remaining reference and we route
        // through `teardown_and_release`.
        if Self::dec_ref(chunk) {
            Self::teardown_and_release(chunk);
        }
    }

    /// Atomically reserves `n` additional strong references. Aborts on
    /// overflow.
    ///
    /// Used by arena surplus pre-credit; unused refs are returned through
    /// [`Self::refund_refs`] when the chunk is retired.
    pub(crate) fn pre_credit_refs(&self, n: usize) {
        #[cfg_attr(coverage_nightly, coverage(off))]
        #[inline(never)]
        #[cold]
        fn overflow() -> ! {
            refcount_overflow_abort()
        }
        if n == 0 {
            return;
        }
        let prev = self.ref_count.fetch_add(n, Ordering::Relaxed);
        #[cfg(test)]
        crate::sync_fence::trace::record(Ordering::Relaxed);
        if credited_refcount(prev, n).is_none() {
            overflow();
        }
    }

    /// Atomically returns `n` pre-credited but unused refs with `Release`
    /// ordering, matching [`Chunk::dec_ref`](super::Chunk::dec_ref).
    ///
    /// # Safety
    ///
    /// Caller must own exactly `n` previously-credited (unhanded-out)
    /// strong references on this chunk. After this call those `n`
    /// references no longer exist.
    pub(crate) unsafe fn refund_refs(&self, n: usize) {
        if n == 0 {
            return;
        }
        let prev = self.ref_count.fetch_sub(n, Ordering::Release);
        #[cfg(test)]
        crate::sync_fence::trace::record(Ordering::Release);
        debug_assert!(prev >= n, "refund_refs underflow: prev={prev} n={n}");
    }

    /// Atomically returns `n` unused pre-credited refs and releases one
    /// additional strong ref. Returns `true` if the combined release reached
    /// zero.
    ///
    /// # Safety
    ///
    /// Caller must own exactly `n` previously-credited refs plus one strong
    /// reference on this chunk. After this call those references no longer
    /// exist.
    pub(crate) unsafe fn refund_refs_and_release_one(chunk: NonNull<Self>, n: usize) -> bool {
        #[cfg_attr(coverage_nightly, coverage(off))]
        #[inline(never)]
        #[cold]
        fn overflow() -> ! {
            refcount_overflow_abort()
        }
        let Some(released) = n.checked_add(1) else {
            overflow();
        };
        let prev = (*chunk.as_ptr()).ref_count.fetch_sub(released, Ordering::Release);
        debug_assert!(prev >= released, "combined ref release underflow: prev={prev} released={released}");
        if prev == released {
            fence(Ordering::Acquire);
            true
        } else {
            false
        }
    }

    /// Returns the chunk's payload capacity in bytes (i.e. `data.len()`).
    // Returning an incorrect capacity can make allocation retries infinite.
    pub(in crate::internal) fn capacity(&self) -> usize {
        decode_capacity(self.capacity)
    }

    /// Reports whether this chunk must bypass the normal cache on release.
    pub(in crate::internal) fn is_one_shot(&self) -> bool {
        is_one_shot(self.capacity)
    }

    /// Increments the chunk's strong reference count by one (smart-pointer
    /// `clone` of a family handle). Aborts the process on overflow.
    pub(crate) fn inc_ref(&self) {
        #[cfg_attr(coverage_nightly, coverage(off))]
        #[inline(never)]
        #[cold]
        fn overflow() -> ! {
            refcount_overflow_abort()
        }
        let prev = self.ref_count.fetch_add(1, Ordering::Relaxed);
        if prev == usize::MAX {
            overflow();
        }
    }

    /// Decrements the chunk's strong reference count by one. Returns `true`
    /// if the count reached zero, signaling the caller must tear the chunk
    /// down.
    ///
    /// # Safety
    ///
    /// Caller must own the strong reference being released and must not
    /// access `chunk` afterward unless this returns `true`.
    pub(crate) unsafe fn dec_ref(chunk: NonNull<Self>) -> bool {
        // Borrow only the atomic: another releaser can destroy the header
        // before this call returns after a non-final decrement.
        let prev = (*chunk.as_ptr()).ref_count.fetch_sub(1, Ordering::Release);
        if prev == 1 {
            fence(Ordering::Acquire);
            true
        } else {
            false
        }
    }

    /// Routes `chunk` (refcount zero) back to the provider cache, or
    /// deallocates it if the provider is gone.
    ///
    /// # Safety
    ///
    /// Caller must hold the unique remaining reference to `chunk`.
    #[cold]
    #[inline(never)]
    pub(crate) unsafe fn teardown_and_release(chunk: NonNull<Self>) {
        // SAFETY: caller owns the unique remaining reference.
        let chunk_ref = &*chunk.as_ptr();
        // Chunks can outlive their provider, so release through `Weak`.
        if let Some(provider) = chunk_ref.provider.upgrade() {
            provider.release(chunk);
        } else {
            Self::destroy(chunk);
        }
    }

    /// Records wasted tail on retire and updates the provider counter; the
    /// provider subtracts it when the chunk is later cached or destroyed.
    ///
    /// # Safety
    ///
    /// `chunk` must reference a live chunk the caller holds a reference to.
    #[cfg(any(test, feature = "stats"))]
    pub(in crate::internal) unsafe fn record_retire(chunk: NonNull<Self>, wasted: u32) {
        let chunk_ref = &*chunk.as_ptr();
        chunk_ref.set_wasted_at_retire(wasted);
        // If the provider is gone, no stats counter remains to update.
        if let Some(provider) = chunk_ref.provider.upgrade() {
            provider.record_wasted_tail(u64::from(wasted));
        }
    }
}

impl<A: Allocator + Clone> super::chunk_ops::ChunkOps<A> for Chunk<A> {
    #[inline]
    unsafe fn header_from_value_ptr(value: NonNull<u8>) -> NonNull<u8> {
        // SAFETY: forwarded from the caller.
        unsafe { Self::header_from_value_ptr(value) }
    }

    #[inline]
    unsafe fn header_to_fat(header: *mut u8) -> *mut Self {
        // SAFETY: forwarded from the caller.
        unsafe { Self::header_to_fat(header) }
    }

    #[inline]
    unsafe fn payload_ptr(chunk: NonNull<Self>) -> NonNull<u8> {
        // SAFETY: forwarded from the caller.
        unsafe { Self::payload_ptr(chunk) }
    }

    #[inline]
    unsafe fn capacity(chunk: NonNull<Self>) -> usize {
        // SAFETY: trait callers keep `chunk` live for the duration of the call.
        unsafe { chunk.as_ref() }.capacity()
    }

    #[inline]
    unsafe fn dec_ref(chunk: NonNull<Self>) -> bool {
        // SAFETY: forwarded from the caller.
        unsafe { Self::dec_ref(chunk) }
    }

    #[inline]
    unsafe fn teardown_and_release(chunk: NonNull<Self>) {
        // SAFETY: forwarded from the caller.
        unsafe { Self::teardown_and_release(chunk) };
    }

    #[inline]
    unsafe fn refund_refs_and_release_one(chunk: NonNull<Self>, refund: usize) -> bool {
        // SAFETY: forwarded from the caller.
        unsafe { Self::refund_refs_and_release_one(chunk, refund) }
    }

    #[inline]
    unsafe fn next(chunk: NonNull<Self>) -> *mut u8 {
        // SAFETY: forwarded from the caller.
        unsafe { Self::next(chunk) }
    }

    #[inline]
    unsafe fn set_next(chunk: NonNull<Self>, next: *mut u8) {
        // SAFETY: forwarded from the caller.
        unsafe { Self::set_next(chunk, next) };
    }

    #[cfg(any(test, feature = "stats"))]
    #[inline]
    unsafe fn record_retire(chunk: NonNull<Self>, wasted: u32) {
        // SAFETY: forwarded from the caller.
        unsafe { Self::record_retire(chunk, wasted) };
    }
}

/// Largest payload byte count a chunk can offer to a bump allocator after
/// accounting for the header.
#[must_use]
pub(crate) const fn max_bump_extent<A: Allocator + Clone>() -> usize {
    super::constants::MAX_CHUNK_BYTES - Chunk::<A>::header_size()
}

#[cfg(test)]
mod tests {
    use allocator_api2::alloc::Global;

    use super::*;

    #[test]
    fn a_mutator_can_outlive_its_provider_and_release_the_backing_allocator() {
        use crate::internal::chunk_mutator::ChunkMutator;
        use crate::internal::chunk_provider::ChunkProviderConfig;
        use crate::internal::constants::SizeClass;

        let provider = ChunkProvider::new(Global, ChunkProviderConfig::default());
        let provider_lifetime = Arc::downgrade(&provider);
        let chunk = provider.acquire(16, SizeClass::ZERO).unwrap();
        // SAFETY: acquire returns a live chunk whose owned reference is held here.
        let allocator_lifetime = unsafe { Arc::downgrade(&(*chunk.as_ptr()).allocator) };
        // SAFETY: The mutator takes that reference without copying or releasing it.
        let mutator = unsafe { ChunkMutator::from_owned(chunk) };

        drop(provider);
        assert!(provider_lifetime.upgrade().is_none());
        assert!(allocator_lifetime.upgrade().is_some());
        assert!(mutator.try_alloc_bytes(8).is_some());

        drop(mutator);
        assert!(allocator_lifetime.upgrade().is_none());
    }

    /// `header_size` is `offset_of!(<last field>) + size_of::<<last field>>()`.
    /// Every fixed header field is pointer-sized and pointer-aligned, so the
    /// header packs without padding. It contains the allocator `Arc`, provider
    /// `Weak`, capacity, `ref_count`, and `next`. Under the `stats` feature an
    /// `AtomicU32` (`wasted_at_retire`) is appended. Computing the expectation
    /// from `size_of` keeps this assertion valid on non-64-bit targets rather
    /// than baking in 8-byte field widths.
    #[test]
    fn header_size_for_global_matches_layout() {
        let expected = mem::size_of::<Arc<Global>>()
            + mem::size_of::<Weak<ChunkProvider<Global>>>()
            + mem::size_of::<usize>()
            + mem::size_of::<AtomicUsize>()
            + mem::size_of::<AtomicPtr<u8>>();

        #[cfg(not(any(test, feature = "stats")))]
        assert_eq!(Chunk::<Global>::header_size(), expected);
        #[cfg(any(test, feature = "stats"))]
        assert_eq!(Chunk::<Global>::header_size(), expected + mem::size_of::<AtomicU32>());
    }

    /// `struct_align` is the maximum of the allocator handle alignment,
    /// `align_of::<usize>()`, and `CHUNK_ALIGN`.
    #[test]
    fn struct_align_is_max_of_components() {
        let got = Chunk::<Global>::struct_align();
        // Chunks must be CHUNK_ALIGN-aligned so smart-pointer
        // chunk-header recovery via `byte_sub` lands on the header.
        assert!(got >= super::super::constants::CHUNK_ALIGN);
        assert!(got >= mem::align_of::<Arc<Global>>());
        assert!(got >= mem::align_of::<usize>());
        // Equality at the typical case: pointer and usize alignment are
        // both 8 on 64-bit, so CHUNK_ALIGN dominates.
        assert_eq!(got, super::super::constants::CHUNK_ALIGN);
    }

    /// `chunk_layout` rounds size to `value_align` and base alignment to
    /// `struct_align`, without inflating every class to `CHUNK_ALIGN`.
    #[test]
    fn chunk_layout_does_not_inflate_size_to_base_align() {
        use super::super::chunk_alloc::chunk_layout;
        use super::super::constants::{CHUNK_ALIGN, NUM_CHUNK_CLASSES, SizeClass};

        let header = Chunk::<Global>::header_size();
        let value_align = Chunk::<Global>::value_align();
        let base_align = Chunk::<Global>::struct_align();
        assert_eq!(base_align, CHUNK_ALIGN, "chunks need CHUNK_ALIGN base alignment");
        assert!(value_align <= base_align);

        for i in 0..NUM_CHUNK_CLASSES {
            let class = SizeClass::new(i);
            let total = class.bytes();
            let payload = total - header;
            let layout = chunk_layout(header, payload, value_align, base_align).expect("layout fits");
            // Size classes are powers-of-two multiples of 512, hence
            // already `value_align`-aligned, so the rounded size is exactly
            // the class bytes — crucially NOT inflated to `CHUNK_ALIGN`.
            assert_eq!(
                layout.size(),
                total,
                "class {i} size must equal class bytes, not be padded to base align"
            );
            assert_eq!(
                layout.align(),
                CHUNK_ALIGN,
                "base must stay CHUNK_ALIGN-aligned for header recovery"
            );
            if total < CHUNK_ALIGN {
                assert!(
                    layout.size() < CHUNK_ALIGN,
                    "class {i} ({total} B) must not be inflated to {CHUNK_ALIGN} B"
                );
            }
        }
    }

    /// Pins `value_align()` (a hand-computed layout constant) against the
    /// real alignment of a constructed chunk, so a future field with a
    /// larger alignment can't silently make the size-rounding too small
    /// (which would be UB). `align_of_val` is valid on the DST reference.
    #[test]
    fn value_align_matches_real_alignment() {
        // SAFETY: single-threaded test; refcount forced to 0 before destroy.
        unsafe {
            let provider = ChunkProvider::new(Global, crate::internal::chunk_provider::ChunkProviderConfig::default());
            let chunk = Chunk::<Global>::allocate(&provider, ChunkAcquisition::OneShot { payload_size: 64 }).expect("allocate chunk");
            let real = mem::align_of_val(chunk.as_ref());
            assert_eq!(
                Chunk::<Global>::value_align(),
                real,
                "value_align must equal align_of_val of the real chunk DST"
            );
            assert!(Chunk::<Global>::struct_align() >= real);
            chunk.as_ref().set_ref_count_for_test(0);
            Chunk::destroy(chunk);
        }
    }

    /// `max_bump_extent` is the maximum chunk size minus its header.
    #[test]
    fn max_bump_extent_is_max_minus_header() {
        let header = Chunk::<Global>::header_size();
        let extent = max_bump_extent::<Global>();
        assert_eq!(extent, super::super::constants::MAX_CHUNK_BYTES - header);
        assert!(extent < super::super::constants::MAX_CHUNK_BYTES);
    }

    // The test configuration turns the overflow abort into a panic.
    #[test]
    #[should_panic(expected = "refcount overflow")]
    fn inc_ref_overflow_triggers_abort_guard() {
        // SAFETY: the test owns the chunk and restores its count before
        // destruction.
        unsafe {
            let provider = ChunkProvider::new(Global, crate::internal::chunk_provider::ChunkProviderConfig::default());
            let chunk = Chunk::<Global>::allocate(&provider, ChunkAcquisition::OneShot { payload_size: 64 }).expect("allocate chunk");
            chunk.as_ref().set_ref_count_for_test(usize::MAX);
            let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                chunk.as_ref().inc_ref();
            }));
            chunk.as_ref().set_ref_count_for_test(0);
            Chunk::destroy(chunk);
            std::panic::resume_unwind(result.expect_err("inc_ref must panic"));
        }
    }

    // Zero credit/refund operations preserve the count; nonzero operations
    // round-trip to the initial count.
    #[test]
    fn pre_credit_and_refund_zero_are_noops() {
        // SAFETY: single-threaded test owning the only references; we
        // restore the refcount to 0 before destroying the chunk.
        unsafe {
            let provider = ChunkProvider::new(Global, crate::internal::chunk_provider::ChunkProviderConfig::default());
            let chunk = Chunk::<Global>::allocate(&provider, ChunkAcquisition::OneShot { payload_size: 64 }).expect("allocate chunk");
            let header = chunk.as_ref();
            let before = header.ref_count.load(Ordering::Relaxed);

            header.pre_credit_refs(0);
            header.refund_refs(0);
            assert_eq!(
                header.ref_count.load(Ordering::Relaxed),
                before,
                "zero credit/refund must not move the count"
            );

            header.pre_credit_refs(5);
            assert_eq!(header.ref_count.load(Ordering::Relaxed), before + 5);
            header.refund_refs(5);
            assert_eq!(
                header.ref_count.load(Ordering::Relaxed),
                before,
                "credit/refund round-trip must restore the count"
            );

            header.set_ref_count_for_test(0);
            Chunk::destroy(chunk);
        }
    }

    // The test configuration turns pre-credit overflow into a panic.
    #[test]
    fn precredit_accepts_the_exact_maximum_through_its_overflow_check() {
        let provider = ChunkProvider::new(Global, crate::internal::chunk_provider::ChunkProviderConfig::default());
        let chunk =
            Chunk::<Global>::allocate(&provider, ChunkAcquisition::OneShot { payload_size: 64 }).expect("a 64-byte test chunk must fit");
        // SAFETY: This test owns the fresh chunk's only reference.
        let header = unsafe { chunk.as_ref() };
        header.set_ref_count_for_test(usize::MAX - 7);
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            header.pre_credit_refs(7);
        }));
        let count = header.ref_count.load(Ordering::Relaxed);
        header.set_ref_count_for_test(0);
        // SAFETY: The counter is restored to zero and the chunk remains exclusively owned.
        unsafe { Chunk::destroy(chunk) };
        assert!(result.is_ok(), "an exact usize::MAX refcount is not an overflow");
        assert_eq!(count, usize::MAX);
    }

    #[test]
    #[should_panic(expected = "refcount overflow")]
    fn pre_credit_refs_overflow_triggers_abort_guard() {
        // SAFETY: the test owns the chunk and restores its count before
        // destruction.
        unsafe {
            let provider = ChunkProvider::new(Global, crate::internal::chunk_provider::ChunkProviderConfig::default());
            let chunk = Chunk::<Global>::allocate(&provider, ChunkAcquisition::OneShot { payload_size: 64 }).expect("allocate chunk");
            chunk.as_ref().set_ref_count_for_test(usize::MAX);
            let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                chunk.as_ref().pre_credit_refs(1);
            }));
            chunk.as_ref().set_ref_count_for_test(0);
            Chunk::destroy(chunk);
            std::panic::resume_unwind(result.expect_err("pre_credit_refs must panic"));
        }
    }

    // The test configuration turns combined-release overflow into a panic.
    #[test]
    #[should_panic(expected = "refcount overflow")]
    fn refund_refs_and_release_one_overflow_triggers_abort_guard() {
        // SAFETY: the overflow guard runs before touching the refcount; the
        // test restores the count before destroying its exclusively-owned chunk.
        unsafe {
            let provider = ChunkProvider::new(Global, crate::internal::chunk_provider::ChunkProviderConfig::default());
            let chunk = Chunk::<Global>::allocate(&provider, ChunkAcquisition::OneShot { payload_size: 64 }).expect("allocate chunk");
            let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                let _ = Chunk::refund_refs_and_release_one(chunk, usize::MAX);
            }));
            chunk.as_ref().set_ref_count_for_test(0);
            Chunk::destroy(chunk);
            std::panic::resume_unwind(result.expect_err("combined release must panic"));
        }
    }
}
